//! # pexus-model
//!
//! Model Router、连通性探测与真实推理接入（§13）。
//!
//! 探测固定少量 token、固定 prompt、禁用工具、不写用户会话、失败分类、
//! 缓存 10 分钟、失败禁止设为默认。真实推理走同一套 provider/keyring 契约，
//! 强制白名单校验并把调用摘要写入因果账本（不记录正文，避免账本膨胀与隐私泄露）。
//!
//! 关键修正：很多网关把额度不足、模型非法等软失败包装成 HTTP 200，
//! 因此 ok 判定必须同时检查状态码与响应体，不能只看状态码。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::external::{
    ChatRequest, ChatResponse, ChatUsage, ModelProvider, ModelRef, ProbeFailure, ProbeResult,
};
use pexus_types::{new_id, Mode, PexusError, Result};
use serde_json::Value;

/// 凭证解析器：由 Runtime 注入，配置层只持有 `keyring://...` 引用。
pub type KeyResolver = Arc<dyn Fn(&str) -> Result<String> + Send + Sync>;

fn resolve_bearer(
    provider: &ModelProvider,
    resolver: &Option<KeyResolver>,
) -> Result<Option<String>> {
    let Some(reference) = provider.api_key_ref.as_ref() else {
        return Ok(None);
    };
    let Some(resolver) = resolver else {
        return Err(PexusError::Config(format!(
            "provider {} 声明了凭证 {}，但未注入凭证解析器",
            provider.id, reference
        )));
    };
    resolver(reference).map(Some)
}

/// 内置 provider 预设：把端点、模型与凭证引用集中管理，用户按名字即可选。
///
/// `api_key_ref` 遵循 `keyring://pexus/<id>` 约定，因此自动对应环境变量
/// `<ID>_API_KEY`（如 agnes → `AGNES_API_KEY`）。凭证值不写在这里。
pub fn builtin_providers() -> Vec<ModelProvider> {
    vec![
        ModelProvider {
            id: "agnes".into(),
            base_url: "https://apihub.agnes-ai.com/v1".into(),
            api_key_ref: Some("keyring://pexus/agnes".into()),
            models: vec!["agnes-2.5-flash".into()],
            allowed: true,
            free_probe: false,
        },
        ModelProvider {
            id: "pollinations".into(),
            base_url: "https://gen.pollinations.ai/v1".into(),
            api_key_ref: Some("keyring://pexus/pollinations".into()),
            models: vec![
                "openai-large".into(),
                "community/ZapGaming/gpt-oss-120b-ultrafast".into(),
            ],
            allowed: true,
            free_probe: true,
        },
        ModelProvider {
            id: "deepseek".into(),
            base_url: "https://api.deepseek.com".into(),
            api_key_ref: Some("keyring://pexus/deepseek".into()),
            models: vec!["deepseek-chat".into()],
            allowed: true,
            free_probe: true,
        },
    ]
}

/// 按 id 取内置预设。
pub fn builtin_provider(id: &str) -> Option<ModelProvider> {
    builtin_providers().into_iter().find(|p| p.id == id)
}

fn http_agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new().timeout(timeout).build()
}

fn truncate(text: &str, limit: usize) -> &str {
    if text.chars().count() <= limit {
        return text;
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// 错误文本脱敏：网关可能回显请求头、key 片段或账户信息，禁止原样进入日志/账本。
fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let mut best: Option<(usize, usize)> = None;
        for marker in [
            "Bearer ",
            "sk-",
            "sk_",
            "api_key=",
            "api_key\":",
            "token=",
            "password=",
            // [v0.13.0 Medium] JSON 键名形式：marker 在 key 而非 value。
            "\"token\":",
            "\"secret\":",
            "\"apikey\":",
            "\"credential\":",
            "\"private_key\":",
        ] {
            if let Some(pos) = rest.find(marker) {
                let end = pos + marker.len();
                if best.map_or(true, |(p, _)| pos < p) {
                    best = Some((pos, end));
                }
            }
        }
        let Some((_, end)) = best else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..end]);
        out.push_str("[REDACTED]");
        // [v0.11.0 High] 旧实现从 after 立即找终止符，而 `api_key":` 这类 marker
        // 已吞掉值的左引号，导致 after 以 `"` 开头 → skip=0 → 明文值原样 push。
        // 新逻辑：先跳过前导引号/空白/冒号/等号，再吞到值的结束边界整体丢弃。
        let after = &rest[end..];
        let bytes = after.as_bytes();
        let mut i = 0;
        while i < bytes.len() && matches!(bytes[i], b'"' | b'\'' | b':' | b'=' | b' ' | b'\t') {
            i += 1;
        }
        let value_start = i;
        while i < bytes.len()
            && !matches!(
                bytes[i],
                b'"' | b'\'' | b' ' | b'\t' | b'\n' | b'\r' | b'}' | b',' | b';'
            )
        {
            i += 1;
        }
        // 若跳过后没有值（i == value_start），吞掉剩余全部避免尾部明文泄露。
        let skip = if i > value_start { i } else { bytes.len() };
        rest = &after[skip..];
    }
    out
}

fn transport_error(t: ureq::Transport) -> PexusError {
    let msg = t.to_string().to_ascii_lowercase();
    if msg.contains("dns") || msg.contains("resolve") {
        PexusError::External(format!("DNS 解析失败: {t}"))
    } else if msg.contains("tls") || msg.contains("certificate") {
        PexusError::External(format!("TLS 失败: {t}"))
    } else if msg.contains("timeout") || msg.contains("timed out") {
        PexusError::Timeout(format!("模型请求超时: {t}"))
    } else {
        PexusError::External(format!("网络错误: {t}"))
    }
}

fn json_field_u64(value: &Value, parent: &str, field: &str) -> u64 {
    value
        .get(parent)
        .and_then(|v| v.get(field))
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
}

/// 从 OpenAI 兼容 message 中提取 (content, reasoning, refused)。
/// 各网关 reasoning 字段命名不一：`reasoning` / `reasoning_content`（Agnes 等）。
/// content 可能是纯文本或多模态数组，这里统一取 text 片段拼接。
fn message_signals(message: Option<&Value>) -> (String, String, bool) {
    let Some(message) = message else {
        return (String::new(), String::new(), false);
    };
    let content = match message.get("content") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|part| part.get("text").and_then(|v| v.as_str()))
            .collect::<Vec<_>>()
            .join("")
            .trim()
            .to_string(),
        _ => String::new(),
    };
    let reasoning = message
        .get("reasoning")
        .or_else(|| message.get("reasoning_content"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let refused = message
        .get("refusal")
        .and_then(|v| v.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    (content, reasoning, refused)
}

// ---------- Probe ----------

/// 探测传输接口。可替换为 mock provider 或真实 HTTP。
pub trait ProbeTransport: Send + Sync {
    fn probe(&self, provider: &ModelProvider, model: &str) -> Result<ProbeResult>;
}

/// 真实 HTTP 探测：POST {base_url}/chat/completions，max_tokens=1，stream=false，无工具。
#[derive(Clone)]
pub struct HttpProbeTransport {
    key_resolver: Option<KeyResolver>,
    timeout: Duration,
    /// 探测输出 token 上限。设计为"少量"而非硬性 1：
    /// 实测 azure-openai 后端对 max_tokens=1 直接返回 400，8 可稳定通过。
    probe_max_tokens: u32,
}

impl Default for HttpProbeTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpProbeTransport {
    pub fn new() -> Self {
        Self {
            key_resolver: None,
            timeout: Duration::from_secs(30),
            probe_max_tokens: 8,
        }
    }

    pub fn with_key_resolver(resolver: KeyResolver) -> Self {
        Self {
            key_resolver: Some(resolver),
            ..Self::new()
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_probe_max_tokens(mut self, tokens: u32) -> Self {
        self.probe_max_tokens = tokens;
        self
    }
}

impl ProbeTransport for HttpProbeTransport {
    fn probe(&self, provider: &ModelProvider, model: &str) -> Result<ProbeResult> {
        let url = format!(
            "{}/chat/completions",
            provider.base_url.trim_end_matches('/')
        );
        // 不传 tools 字段即表示禁用工具。实测传空数组会让部分 reasoning 模型
        // （gpt-oss-20b）在探测阶段耗尽输出 token 并返回 400。
        let body = serde_json::json!({
            "model": model,
            "messages": [{"role": "user", "content": "ping"}],
            "max_tokens": self.probe_max_tokens,
            "stream": false,
        });
        let key = resolve_bearer(provider, &self.key_resolver)?;
        let agent = http_agent(self.timeout);
        let mut request = agent
            .post(&url)
            .set("Content-Type", "application/json")
            .set("User-Agent", "pexus-model/0.1");
        if let Some(key) = &key {
            request = request.set("Authorization", &format!("Bearer {key}"));
        }

        let started = Instant::now();
        let response = request.send_json(body);
        let latency = started.elapsed().as_millis() as u64;

        match response {
            Ok(resp) => {
                let status = resp.status();
                let mut headers = BTreeMap::new();
                for name in [
                    "x-ratelimit-remaining-tokens",
                    "x-ratelimit-remaining-requests",
                    "x-billing",
                    "retry-after",
                ] {
                    if let Some(v) = resp.header(name) {
                        // x-billing 可能含账户/余额信息，只保留脱敏占位。
                        let value = if name == "x-billing" {
                            "[REDACTED]".to_string()
                        } else {
                            redact(v)
                        };
                        headers.insert(name.to_string(), value);
                    }
                }
                let text = resp.into_string().unwrap_or_default();
                let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                let mut failure = ProbeFailure::from_body(status, &text);
                let message = value
                    .get("choices")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .and_then(|c| c.get("message"));
                let (content, reasoning, refused) = message_signals(message);
                let has_content = !content.is_empty() || !reasoning.is_empty();
                let total = json_field_u64(&value, "usage", "total_tokens");
                // 可用条件：2xx + 无软失败 + 有可解析 message 且非空、未被拒答。
                let ok = (200..300).contains(&status)
                    && failure.is_none()
                    && message.is_some()
                    && has_content
                    && !refused;
                // 任何不可用结果都必须带明确失败分类，便于账本定位。
                if !ok && failure.is_none() {
                    failure = Some(ProbeFailure::Protocol);
                }
                Ok(ProbeResult {
                    provider: provider.id.clone(),
                    model: model.into(),
                    ok,
                    http_status: Some(status),
                    latency_ms: latency,
                    estimated_tokens: if total > 0 { total } else { 1 },
                    billing_headers: headers,
                    failure,
                    probed_at_ms: chrono::Utc::now().timestamp_millis(),
                    from_cache: false,
                    note: if provider.free_probe {
                        None
                    } else {
                        Some("可能产生极小费用".into())
                    },
                })
            }
            Err(e) => {
                let (status, failure) = match e {
                    ureq::Error::Status(code, resp) => {
                        let text = resp.into_string().unwrap_or_default();
                        let failure = ProbeFailure::from_body(code, &text)
                            .unwrap_or_else(|| ProbeFailure::from_status(code, &text));
                        (Some(code), failure)
                    }
                    ureq::Error::Transport(t) => {
                        let msg = t.to_string().to_ascii_lowercase();
                        let failure = if msg.contains("dns") || msg.contains("resolve") {
                            ProbeFailure::Dns
                        } else if msg.contains("tls") || msg.contains("certificate") {
                            ProbeFailure::Tls
                        } else if msg.contains("timeout") || msg.contains("timed out") {
                            ProbeFailure::Timeout
                        } else {
                            ProbeFailure::Network
                        };
                        (None, failure)
                    }
                };
                Ok(ProbeResult {
                    provider: provider.id.clone(),
                    model: model.into(),
                    ok: false,
                    http_status: status,
                    latency_ms: latency,
                    estimated_tokens: 1,
                    billing_headers: BTreeMap::new(),
                    failure: Some(failure),
                    probed_at_ms: chrono::Utc::now().timestamp_millis(),
                    from_cache: false,
                    note: None,
                })
            }
        }
    }
}

/// Mock 探测（用于测试与离线模式）。
pub struct MockProbeTransport {
    pub ok: bool,
    pub failure: Option<ProbeFailure>,
}

impl ProbeTransport for MockProbeTransport {
    fn probe(&self, provider: &ModelProvider, model: &str) -> Result<ProbeResult> {
        Ok(ProbeResult {
            provider: provider.id.clone(),
            model: model.into(),
            ok: self.ok,
            http_status: Some(if self.ok { 200 } else { 401 }),
            latency_ms: 12,
            estimated_tokens: 1,
            billing_headers: BTreeMap::new(),
            failure: if self.ok {
                None
            } else {
                Some(self.failure.unwrap_or(ProbeFailure::Auth))
            },
            probed_at_ms: chrono::Utc::now().timestamp_millis(),
            from_cache: false,
            note: None,
        })
    }
}

// ---------- Chat ----------

/// 真实推理传输接口。
pub trait ChatTransport: Send + Sync {
    fn chat(&self, provider: &ModelProvider, req: &ChatRequest) -> Result<ChatResponse>;
}

/// 真实 HTTP 推理：POST {base_url}/chat/completions。
#[derive(Clone)]
pub struct HttpChatTransport {
    key_resolver: Option<KeyResolver>,
    timeout: Duration,
}

impl Default for HttpChatTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpChatTransport {
    pub fn new() -> Self {
        Self {
            key_resolver: None,
            timeout: Duration::from_secs(120),
        }
    }

    pub fn with_key_resolver(resolver: KeyResolver) -> Self {
        Self {
            key_resolver: Some(resolver),
            ..Self::new()
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl ChatTransport for HttpChatTransport {
    fn chat(&self, provider: &ModelProvider, req: &ChatRequest) -> Result<ChatResponse> {
        let url = format!(
            "{}/chat/completions",
            provider.base_url.trim_end_matches('/')
        );
        let key = resolve_bearer(provider, &self.key_resolver)?;
        // 不注入 tools 字段：默认无工具即禁用能力。实测空数组会让部分 reasoning 模型异常。
        let body =
            serde_json::to_value(req).map_err(|e| PexusError::Serialization(e.to_string()))?;
        let agent = http_agent(self.timeout);
        let mut request = agent
            .post(&url)
            .set("Content-Type", "application/json")
            .set("User-Agent", "pexus-model/0.1");
        if let Some(key) = &key {
            request = request.set("Authorization", &format!("Bearer {key}"));
        }

        let started = Instant::now();
        let outcome = request.send_json(body);
        let latency = started.elapsed().as_millis() as u64;
        let (status, text) = match outcome {
            Ok(resp) => {
                let status = resp.status();
                (status, resp.into_string().unwrap_or_default())
            }
            Err(ureq::Error::Status(code, resp)) => (code, resp.into_string().unwrap_or_default()),
            Err(ureq::Error::Transport(t)) => return Err(transport_error(t)),
        };

        if let Some(failure) = ProbeFailure::from_body(status, &text) {
            return Err(PexusError::External(format!(
                "模型 {} 调用失败: {:?} (HTTP {}): {}",
                req.model,
                failure,
                status,
                truncate(&redact(&text), 400)
            )));
        }
        let value: Value = serde_json::from_str(&text)
            .map_err(|e| PexusError::External(format!("响应不是合法 JSON: {e}")))?;
        let choice = value
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .ok_or_else(|| PexusError::External("响应缺少 choices".into()))?;
        let message = choice
            .get("message")
            .ok_or_else(|| PexusError::External("响应缺少 message".into()))?;
        // content 可能是字符串或 OpenAI 多模态数组；reasoning 字段各网关命名不一。
        let content = match message.get("content") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|part| part.get("text").and_then(|v| v.as_str()))
                .collect::<Vec<_>>()
                .join(""),
            _ => String::new(),
        };
        let reasoning = message
            .get("reasoning")
            .or_else(|| message.get("reasoning_content"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let refusal = message
            .get("refusal")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let finish_reason = choice
            .get("finish_reason")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !refusal.trim().is_empty() {
            return Err(PexusError::External(format!(
                "模型 {} 拒答: {}",
                req.model,
                truncate(refusal, 200)
            )));
        }
        if content.trim().is_empty()
            && reasoning
                .as_deref()
                .map(|s| s.trim().is_empty())
                .unwrap_or(true)
        {
            return Err(PexusError::External(format!(
                "模型 {} 返回空响应 (HTTP {}, finish={})",
                req.model, status, finish_reason
            )));
        }
        let usage = ChatUsage {
            prompt_tokens: json_field_u64(&value, "usage", "prompt_tokens"),
            completion_tokens: json_field_u64(&value, "usage", "completion_tokens"),
            total_tokens: json_field_u64(&value, "usage", "total_tokens"),
        };
        let served_model = value
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or(&req.model)
            .to_string();

        Ok(ChatResponse {
            provider: provider.id.clone(),
            model: req.model.clone(),
            served_model,
            content,
            reasoning,
            finish_reason,
            usage,
            latency_ms: latency,
            http_status: status,
            probed_at_ms: chrono::Utc::now().timestamp_millis(),
        })
    }
}

/// Mock 推理（测试与离线模式）。
pub struct MockChatTransport {
    pub content: String,
    pub usage: ChatUsage,
}

impl ChatTransport for MockChatTransport {
    fn chat(&self, provider: &ModelProvider, req: &ChatRequest) -> Result<ChatResponse> {
        Ok(ChatResponse {
            provider: provider.id.clone(),
            model: req.model.clone(),
            served_model: req.model.clone(),
            content: self.content.clone(),
            reasoning: None,
            finish_reason: "stop".into(),
            usage: self.usage.clone(),
            latency_ms: 1,
            http_status: 200,
            probed_at_ms: chrono::Utc::now().timestamp_millis(),
        })
    }
}

// ---------- Router ----------

/// Model Router。
pub struct ModelRouter {
    providers: RwLock<Vec<ModelProvider>>,
    default: RwLock<Option<ModelRef>>,
    allowed: RwLock<Vec<ModelRef>>,
    cache: RwLock<BTreeMap<String, (ProbeResult, Instant)>>,
    transport: Arc<dyn ProbeTransport>,
    chat_transport: Option<Arc<dyn ChatTransport>>,
    event_sink: RwLock<Option<Arc<dyn Fn(RawEvent) + Send + Sync>>>,
    cache_ttl: Duration,
}

impl ModelRouter {
    pub fn new(transport: Arc<dyn ProbeTransport>) -> Self {
        Self {
            providers: RwLock::new(Vec::new()),
            default: RwLock::new(None),
            allowed: RwLock::new(Vec::new()),
            cache: RwLock::new(BTreeMap::new()),
            transport,
            chat_transport: None,
            event_sink: RwLock::new(None),
            cache_ttl: Duration::from_secs(600),
        }
    }

    pub fn with_chat_transport(mut self, transport: Arc<dyn ChatTransport>) -> Self {
        self.chat_transport = Some(transport);
        self
    }

    pub fn set_event_sink(&self, sink: Arc<dyn Fn(RawEvent) + Send + Sync>) {
        *self.event_sink.write() = Some(sink);
    }

    fn emit(&self, result: &ProbeResult) {
        if let Some(sink) = self.event_sink.read().clone() {
            let ctx = CausationContext::root("model-probe", Mode::Standard);
            // 账本禁止含 "token"/"secret" 等字段名的载荷（assert_no_secrets），
            // 因此用量统一记为 units，且不写入原始响应头。
            let payload = serde_json::json!({
                "provider": result.provider,
                "model": result.model,
                "ok": result.ok,
                "http_status": result.http_status,
                "latency_ms": result.latency_ms,
                "estimated_units": result.estimated_tokens,
                "failure": result.failure,
                "from_cache": result.from_cache,
                "note": result.note,
                "probed_at_ms": result.probed_at_ms,
            });
            let event = RawEvent::new(EventType::ModelProbe, &ctx.session, &new_id(), payload)
                .inherit(&ctx);
            sink(event);
        }
    }

    fn emit_chat(&self, response: &ChatResponse) {
        if let Some(sink) = self.event_sink.read().clone() {
            let ctx = CausationContext::root("model-chat", Mode::Standard);
            // 只记录摘要，不记录正文：账本应保持可审计且不膨胀。
            let payload = serde_json::json!({
                "provider": response.provider,
                "model": response.model,
                "served_model": response.served_model,
                "finish_reason": response.finish_reason,
                "units": {
                    "prompt": response.usage.prompt_tokens,
                    "completion": response.usage.completion_tokens,
                    "total": response.usage.total_tokens,
                },
                "latency_ms": response.latency_ms,
                "http_status": response.http_status,
            });
            let event =
                RawEvent::new(EventType::ModelChat, &ctx.session, &new_id(), payload).inherit(&ctx);
            sink(event);
        }
    }

    pub fn add_provider(&self, provider: ModelProvider) -> Result<()> {
        if provider.id.trim().is_empty() || provider.models.is_empty() {
            return Err(PexusError::Config("provider 配置不完整".into()));
        }
        // [v0.11.0 Low] 幂等：同一 id 已存在则更新而非重复 push，
        // 避免 CLI auth setup 重复添加后 providers()/auth_status 出现重复条目。
        let mut providers = self.providers.write();
        if let Some(existing) = providers.iter_mut().find(|p| p.id == provider.id) {
            *existing = provider;
        } else {
            providers.push(provider);
        }
        Ok(())
    }

    pub fn providers(&self) -> Vec<ModelProvider> {
        self.providers.read().clone()
    }

    pub fn list_models(&self) -> Vec<String> {
        self.providers
            .read()
            .iter()
            .flat_map(|p| p.models.iter().map(|m| format!("{}:{}", p.id, m)))
            .collect()
    }

    /// 探测（带 10 分钟缓存）。失败分类并记录 model_probe。
    pub fn probe(&self, provider: &str, model: &str) -> Result<ProbeResult> {
        let key = format!("{provider}:{model}");
        if let Some((result, at)) = self.cache.read().get(&key) {
            if at.elapsed() < self.cache_ttl {
                let mut cached = result.clone();
                cached.from_cache = true;
                return Ok(cached);
            }
        }
        let p = self
            .providers
            .read()
            .iter()
            .find(|p| p.id == provider)
            .cloned()
            .ok_or_else(|| PexusError::NotFound(format!("provider 不存在: {provider}")))?;
        if !p.models.iter().any(|m| m == model) {
            return Err(PexusError::NotFound(format!("模型不存在: {model}")));
        }
        let mut result = self.transport.probe(&p, model)?;
        result.from_cache = false;
        self.cache
            .write()
            .insert(key, (result.clone(), Instant::now()));
        self.emit(&result);
        Ok(result)
    }

    pub fn invalidate_cache(&self, provider: &str, model: &str) {
        self.cache.write().remove(&format!("{provider}:{model}"));
    }

    /// 设置默认模型：探测失败则禁止设置。
    pub fn set_default(&self, provider: &str, model: &str) -> Result<()> {
        let result = self.probe(provider, model)?;
        if !result.ok {
            return Err(PexusError::Config(format!(
                "模型探测失败({:?})，禁止设为默认",
                result.failure
            )));
        }
        *self.default.write() = Some(ModelRef {
            provider: provider.into(),
            model: model.into(),
        });
        Ok(())
    }

    pub fn default_model(&self) -> Option<ModelRef> {
        self.default.read().clone()
    }

    /// 白名单管理：allow --add "provider:model"。
    pub fn allow(&self, reference: &str) -> Result<()> {
        let r = ModelRef::parse(reference)?;
        self.allowed.write().push(r);
        Ok(())
    }

    pub fn allowed(&self) -> Vec<String> {
        self.allowed.read().iter().map(|r| r.as_str()).collect()
    }

    /// 选择模型：显式指定时必须在白名单与 provider 中。
    pub fn select(&self, explicit: Option<&ModelRef>) -> Result<ModelRef> {
        let chosen = if let Some(r) = explicit {
            if !self.allowed.read().is_empty() && !self.allowed.read().iter().any(|a| a == r) {
                return Err(PexusError::Permission(format!(
                    "模型不在白名单: {}",
                    r.as_str()
                )));
            }
            r.clone()
        } else {
            self.default
                .read()
                .clone()
                .ok_or_else(|| PexusError::Config("未设置默认模型".into()))?
        };
        let p = self
            .providers
            .read()
            .iter()
            .find(|p| p.id == chosen.provider)
            .cloned()
            .ok_or_else(|| PexusError::NotFound("provider 不存在".into()))?;
        if !p.allowed || !p.models.contains(&chosen.model) {
            return Err(PexusError::Permission("模型未被允许".into()));
        }
        Ok(chosen)
    }

    /// 真实推理：与 select 共用白名单/provider 校验，结果摘要写入账本。
    pub fn chat(&self, reference: &ModelRef, req: &ChatRequest) -> Result<ChatResponse> {
        if !self.allowed.read().is_empty() && !self.allowed.read().iter().any(|a| a == reference) {
            return Err(PexusError::Permission(format!(
                "模型不在白名单: {}",
                reference.as_str()
            )));
        }
        let provider = self
            .providers
            .read()
            .iter()
            .find(|p| p.id == reference.provider)
            .cloned()
            .ok_or_else(|| PexusError::NotFound("provider 不存在".into()))?;
        if !provider.allowed || !provider.models.contains(&reference.model) {
            return Err(PexusError::Permission("模型未被允许".into()));
        }
        let transport = self
            .chat_transport
            .clone()
            .ok_or_else(|| PexusError::Config("未注入 ChatTransport，无法真实推理".into()))?;
        let mut inner = req.clone();
        inner.model = reference.model.clone();
        let response = transport.chat(&provider, &inner)?;
        self.emit_chat(&response);
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pexus_types::external::ChatMessage;

    fn provider() -> ModelProvider {
        ModelProvider {
            id: "deepseek".into(),
            base_url: "https://api.deepseek.com".into(),
            api_key_ref: Some("keyring://pexus/deepseek".into()),
            models: vec!["deepseek-chat".into()],
            allowed: true,
            free_probe: true,
        }
    }

    #[test]
    fn probe_caches_and_classifies() {
        let router = ModelRouter::new(Arc::new(MockProbeTransport {
            ok: false,
            failure: Some(ProbeFailure::Auth),
        }));
        router.add_provider(provider()).unwrap();
        let r = router.probe("deepseek", "deepseek-chat").unwrap();
        assert!(!r.ok);
        assert_eq!(r.failure, Some(ProbeFailure::Auth));
        let r2 = router.probe("deepseek", "deepseek-chat").unwrap();
        assert!(r2.from_cache);
        router.invalidate_cache("deepseek", "deepseek-chat");
        let r3 = router.probe("deepseek", "deepseek-chat").unwrap();
        assert!(!r3.from_cache);
    }

    #[test]
    fn failed_probe_blocks_default() {
        let router = ModelRouter::new(Arc::new(MockProbeTransport {
            ok: false,
            failure: None,
        }));
        router.add_provider(provider()).unwrap();
        assert!(router.set_default("deepseek", "deepseek-chat").is_err());
        assert!(router.default_model().is_none());
    }

    #[test]
    fn whitelist_and_selection() {
        let router = ModelRouter::new(Arc::new(MockProbeTransport {
            ok: true,
            failure: None,
        }));
        router.add_provider(provider()).unwrap();
        router.set_default("deepseek", "deepseek-chat").unwrap();
        router.allow("deepseek:deepseek-chat").unwrap();
        assert_eq!(router.select(None).unwrap().model, "deepseek-chat");
        assert!(router
            .select(Some(&ModelRef {
                provider: "evil".into(),
                model: "x".into()
            }))
            .is_err());
    }

    #[test]
    fn http_200_body_errors_are_classified() {
        let quota = r#"{"choices":[{"message":{"content":"The account behind this API key doesn't have enough credits. Please top up."}}],"usage":{}}"#;
        assert_eq!(
            ProbeFailure::from_body(200, quota),
            Some(ProbeFailure::Quota)
        );
        let bad_model = r#"{"success":false,"error":{"message":"Invalid model or alias: \"x\""}}"#;
        assert_eq!(
            ProbeFailure::from_body(400, bad_model),
            Some(ProbeFailure::ModelNotFound)
        );
        let good =
            r#"{"choices":[{"message":{"content":"pong"}}],"usage":{"completion_tokens":4}}"#;
        assert_eq!(ProbeFailure::from_body(200, good), None);
    }

    #[test]
    fn structured_errors_and_unexpected_status_are_classified() {
        assert_eq!(
            ProbeFailure::from_body(
                200,
                r#"{"error":{"code":"insufficient_quota","message":"no credits"}}"#
            ),
            Some(ProbeFailure::Quota)
        );
        assert_eq!(
            ProbeFailure::from_body(400, r#"{"error":{"code":"model_not_found"}}"#),
            Some(ProbeFailure::ModelNotFound)
        );
        assert_eq!(
            ProbeFailure::from_body(400, r#"{"error":{"code":"invalid_api_key"}}"#),
            Some(ProbeFailure::Auth)
        );
        assert_eq!(
            ProbeFailure::from_body(204, ""),
            Some(ProbeFailure::Protocol)
        );
    }

    #[test]
    fn error_text_is_redacted() {
        let redacted = redact("Authorization: Bearer sk_abcdef123456 leaked api_key=xyz");
        assert!(!redacted.contains("sk_abcdef123456"));
        assert!(!redacted.contains("xyz"));
        assert!(redacted.contains("[REDACTED]"));
    }

    /// [v0.13.0 Medium] JSON 对象的 `"token":` / `"secret":` 键名形式
    /// （marker 在键名而非值）此前未覆盖，明文会进入日志。
    #[test]
    fn json_key_style_tokens_are_redacted() {
        assert!(!redact(r#"{"error":{"token":"secret12345"}}"#).contains("secret12345"));
        assert!(!redact(r#"{"secret":"hunter2value"}"#).contains("hunter2value"));
        assert!(!redact(r#"{"apikey":"keyvalue123"}"#).contains("keyvalue123"));
    }

    /// Agnes 等网关使用 `sk-` 前缀（连字符），旧版只识别 `sk_`，会把 key 原文写进日志。
    #[test]
    fn sk_hyphen_key_is_redacted() {
        let redacted = redact("upstream echoed sk-abcdef1234567890 in error body");
        assert!(!redacted.contains("abcdef1234567890"));
        assert!(redacted.contains("[REDACTED]"));
        let with_bearer = redact("Authorization: Bearer sk-abcdef1234567890 leaked");
        assert!(!with_bearer.contains("abcdef1234567890"));
    }

    /// Agnes 把思考链放在 `reasoning_content`，探测可用判定必须识别它。
    #[test]
    fn reasoning_content_is_recognized() {
        let value: Value = serde_json::from_str(
            r#"{"choices":[{"message":{"content":"","reasoning_content":"thinking"}}]}"#,
        )
        .unwrap();
        let message = value
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("message"));
        let (content, reasoning, refused) = message_signals(message);
        assert!(content.is_empty());
        assert_eq!(reasoning, "thinking");
        assert!(!refused);
    }

    #[test]
    fn chat_router_checks_whitelist_and_emits_event() {
        use parking_lot::RwLock as Lock;
        let events: Arc<Lock<Vec<RawEvent>>> = Arc::new(Lock::new(Vec::new()));
        let sink_events = events.clone();
        let router = ModelRouter::new(Arc::new(MockProbeTransport {
            ok: true,
            failure: None,
        }))
        .with_chat_transport(Arc::new(MockChatTransport {
            content: "pong".into(),
            usage: ChatUsage {
                prompt_tokens: 2,
                completion_tokens: 1,
                total_tokens: 3,
            },
        }));
        router.set_event_sink(Arc::new(move |e| sink_events.write().push(e)));
        router.add_provider(provider()).unwrap();
        router.allow("deepseek:deepseek-chat").unwrap();
        let reference = ModelRef::parse("deepseek:deepseek-chat").unwrap();
        let response = router
            .chat(
                &reference,
                &ChatRequest::new("deepseek-chat", vec![ChatMessage::user("ping")]),
            )
            .unwrap();
        assert_eq!(response.content, "pong");
        assert_eq!(response.usage.total_tokens, 3);
        let events = events.read();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, EventType::ModelChat);
        // 账本摘要不得包含正文。
        assert!(!serde_json::to_string(&events[0].payload)
            .unwrap()
            .contains("pong"));
    }

    /// [v0.11.0 High 回归] JSON/等号形式的值不得因前导引号而明文绕过脱敏。
    #[test]
    fn redact_does_not_leak_quoted_values() {
        assert_eq!(
            redact(r#"{"api_key":"mysecret123"}"#),
            r#"{"api_key":[REDACTED]"}"#
        );
        let kv = redact("token=mysecret123 rest");
        assert!(kv.contains("[REDACTED]") && !kv.contains("mysecret123"));
        let pw = redact("password=\"hunter2\", ok");
        assert!(pw.contains("[REDACTED]") && !pw.contains("hunter2"));
        // Bearer 仍正确。
        let bearer = redact("Bearer sk-abcdefghijklmnop done");
        assert!(!bearer.contains("abcdefghijklmnop"));
    }
}
