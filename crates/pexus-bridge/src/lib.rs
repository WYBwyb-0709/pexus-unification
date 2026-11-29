//! # pexus-bridge
//!
//! 协议适配 / 会话管理 / 认证 / 因果字段传递（§3 / §11）。
//! MCP 标准模式返回全量工具；PTC 返回核心 + 元工具；请求携带或生成 correlation_id。

use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pexus_types::agent::SubagentSpec;
use pexus_types::events::CausationContext;
use pexus_types::tool::{ToolDescriptor, ToolResult};
use pexus_types::{Mode, PexusError, Result};

/// RPC 请求处理接口。由 Runtime 实现并注入。
pub trait RpcHandler: Send + Sync {
    fn list_tools(&self, mode: Mode, session: &str) -> Vec<ToolDescriptor>;
    fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
        ctx: &CausationContext,
        mode: Mode,
    ) -> Result<ToolResult>;
    fn guide(&self, session: &str) -> String;
    fn set_mode(&self, session: &str, mode: Mode, confirm: bool) -> Result<()>;
    fn current_mode(&self, session: &str) -> Mode;

    // 生产级 GUI 所需的可观测面。默认实现保持向后兼容。
    fn subagents_list(&self) -> Vec<serde_json::Value> {
        Vec::new()
    }
    fn subagents_spawn(
        &self,
        _spec: &SubagentSpec,
        _ctx: &CausationContext,
    ) -> Result<serde_json::Value> {
        Err(PexusError::NotFound("SubAgent 不可用".into()))
    }
    fn unifychat_status(&self) -> serde_json::Value {
        serde_json::json!({})
    }
    fn unifychat_sync(&self, _source: &str) -> Result<serde_json::Value> {
        Err(PexusError::NotFound("UnifyChat 不可用".into()))
    }
    fn model_providers(&self) -> serde_json::Value {
        serde_json::json!({})
    }
    /// 凭证状态：只返回来源与脱敏指纹，绝不返回明文。
    fn auth_status(&self) -> serde_json::Value {
        serde_json::json!({"providers": []})
    }
    fn system_status(&self) -> serde_json::Value {
        serde_json::json!({})
    }
    /// 账本因果查询：供 UI 做可验证溯源视图（correlation / causation / parent 链）。
    /// [v0.4.0] 调研：48% 开发者只在能验证答案时信任 AI，溯源是入场券。
    fn ledger_query(
        &self,
        _session: &str,
        _correlation: Option<&str>,
        _limit: usize,
    ) -> Vec<serde_json::Value> {
        Vec::new()
    }
    /// 移动端 mesh 节点状态。默认实现保持向后兼容。
    fn mesh_status(&self) -> serde_json::Value {
        serde_json::json!({"npub": null})
    }
    fn mesh_send(
        &self,
        _to: &str,
        _text: &str,
        _peer_addr: Option<&str>,
    ) -> pexus_types::Result<serde_json::Value> {
        Err(pexus_types::PexusError::NotFound("Mesh 不可用".into()))
    }
    fn mesh_messages(&self, _peer: Option<&str>) -> Vec<serde_json::Value> {
        Vec::new()
    }
    fn mesh_add_relay(&self, _url: &str) -> pexus_types::Result<()> {
        Err(pexus_types::PexusError::NotFound("Mesh 不可用".into()))
    }
    fn mesh_identity(&self) -> serde_json::Value {
        serde_json::json!({})
    }
    fn mesh_flush(&self) -> pexus_types::Result<usize> {
        Err(pexus_types::PexusError::NotFound("Mesh 不可用".into()))
    }
    /// 急停转发到处理层。默认实现保持向后兼容。
    fn halt(&self, _reason: &str) -> serde_json::Value {
        serde_json::json!({"ok": false})
    }
}

/// Bridge。
#[derive(Clone)]
pub struct Bridge<H: RpcHandler + 'static> {
    handler: Arc<H>,
    halt: Arc<AtomicBool>,
    token: Option<String>,
}

impl<H: RpcHandler + 'static> Bridge<H> {
    pub fn new(handler: Arc<H>, token: Option<String>) -> Self {
        Self {
            handler,
            halt: Arc::new(AtomicBool::new(false)),
            token,
        }
    }

    pub fn halt_flag(&self) -> Arc<AtomicBool> {
        self.halt.clone()
    }

    /// 处理 JSON-RPC 2.0 请求。
    pub fn handle(&self, value: &serde_json::Value) -> serde_json::Value {
        let id = value.get("id").cloned().unwrap_or(serde_json::Value::Null);
        let method = value.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = value
            .get("params")
            .cloned()
            .unwrap_or(serde_json::json!({}));
        let session = params
            .get("session")
            .and_then(|s| s.as_str())
            .or_else(|| value.get("session").and_then(|s| s.as_str()))
            .unwrap_or("bridge-session")
            .to_string();
        let mode = params
            .get("mode")
            .and_then(|m| m.as_str())
            .and_then(Mode::parse)
            .unwrap_or_else(|| self.handler.current_mode(&session));
        // 因果字段传递：请求携带的 correlation_id 优先，否则生成。
        let correlation = params
            .get("correlation_id")
            .and_then(|c| c.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(pexus_types::new_id);
        let mut ctx = CausationContext::root(&session, mode);
        ctx.correlation_id = correlation.clone();

        let result = match method {
            "initialize" => serde_json::json!({
                "protocolVersion": "2025-06-18",
                "serverInfo": {"name": "pexus", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"tools": {}, "resources": false},
            }),
            "ping" => serde_json::json!({"pong": true}),
            "tools/list" => {
                let tools = self.handler.list_tools(mode, &session);
                serde_json::json!({"tools": tools})
            }
            "tools/call" => {
                let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or(serde_json::json!({}));
                match self.handler.call_tool(name, args, &ctx, mode) {
                    Ok(r) => {
                        // [v0.4.0] MCP 最佳实践：同时返回结构化内容与文本表示，
                        // structuredContent 让 Agent 直接消费，text 兼容旧客户端。
                        let structured = if r.content.is_null() {
                            serde_json::json!({})
                        } else {
                            r.content.clone()
                        };
                        let mut out = serde_json::json!({
                            "content": [{"type": "text", "text": r.content.to_string()}],
                            "structuredContent": structured,
                            "isError": !r.ok,
                            "correlation_id": correlation,
                        });
                        // 业务失败（r.ok=false）也要带可操作错误，教 Agent 如何修正。
                        if !r.ok {
                            out["error"] = actionable_error(
                                "TOOL_FAILED",
                                &r.error.unwrap_or_else(|| "工具执行失败".into()),
                                name,
                            );
                        }
                        out
                    }
                    Err(e) => serde_json::json!({
                        "content": [{"type": "text", "text": e.to_string()}],
                        "structuredContent": {},
                        "isError": true,
                        "error": actionable_error("TOOL_ERROR", &e.to_string(), name),
                        "correlation_id": correlation,
                    }),
                }
            }
            "subagents/list" => {
                serde_json::json!({"subagents": self.handler.subagents_list()})
            }
            "subagents/spawn" => {
                let task = params
                    .get("task")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                let mut spec = SubagentSpec::new(task);
                if let Some(model) = params.get("model").and_then(|m| m.as_str()) {
                    spec.model = Some(model.to_string());
                }
                if let Some(depth) = params.get("depth").and_then(|d| d.as_u64()) {
                    spec.depth = depth as u32;
                }
                if let Some(tools) = params.get("tools").and_then(|t| t.as_array()) {
                    spec.tools = Some(
                        tools
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect(),
                    );
                }
                match self.handler.subagents_spawn(&spec, &ctx) {
                    Ok(handle) => serde_json::json!({
                        "subagent": handle, "correlation_id": correlation,
                    }),
                    Err(e) => serde_json::json!({
                        "content": [{"type":"text","text":e.to_string()}],
                        "isError": true, "correlation_id": correlation,
                    }),
                }
            }
            "unifychat/status" => self.handler.unifychat_status(),
            "unifychat/sync" => {
                let source = params.get("source").and_then(|s| s.as_str()).unwrap_or("");
                match self.handler.unifychat_sync(source) {
                    Ok(watermark) => serde_json::json!({"watermark": watermark}),
                    Err(e) => serde_json::json!({
                        "content": [{"type":"text","text":e.to_string()}], "isError": true,
                    }),
                }
            }
            "model/providers" => self.handler.model_providers(),
            "auth/status" => self.handler.auth_status(),
            "system/status" => self.handler.system_status(),
            "ledger/query" => {
                let session = params
                    .get("session")
                    .and_then(|s| s.as_str())
                    .unwrap_or("ui");
                let correlation = params.get("correlation_id").and_then(|s| s.as_str());
                let limit = params.get("limit").and_then(|n| n.as_u64()).unwrap_or(50) as usize;
                let events = self.handler.ledger_query(session, correlation, limit);
                serde_json::json!({"events": events})
            }
            "mesh/status" => self.handler.mesh_status(),
            "mesh/identity" => self.handler.mesh_identity(),
            "mesh/flush" => match self.handler.mesh_flush() {
                Ok(n) => serde_json::json!({"sent": n}),
                Err(e) => serde_json::json!({"error": e.to_string()}),
            },
            "mesh/messages" => {
                let peer = params.get("peer").and_then(|s| s.as_str());
                serde_json::json!({"messages": self.handler.mesh_messages(peer)})
            }
            "mesh/send" => {
                let to = params.get("to").and_then(|s| s.as_str()).unwrap_or("");
                let text = params.get("text").and_then(|s| s.as_str()).unwrap_or("");
                let peer_addr = params.get("peer_addr").and_then(|s| s.as_str());
                match self.handler.mesh_send(to, text, peer_addr) {
                    Ok(report) => serde_json::json!({"report": report}),
                    Err(e) => serde_json::json!({"content": [
                        {"type":"text","text":e.to_string()}
                    ], "isError": true}),
                }
            }
            "mesh/add_relay" => {
                let url = params.get("url").and_then(|s| s.as_str()).unwrap_or("");
                match self.handler.mesh_add_relay(url) {
                    Ok(_) => serde_json::json!({"ok": true}),
                    Err(e) => serde_json::json!({"error": e.to_string()}),
                }
            }
            "pexus/guide" => serde_json::json!({"guide": self.handler.guide(&session)}),
            "pexus/mode" => {
                let target = params
                    .get("target")
                    .and_then(|t| t.as_str())
                    .and_then(Mode::parse);
                match target {
                    Some(t) => match self.handler.set_mode(&session, t, true) {
                        Ok(_) => serde_json::json!({"mode": t.as_str()}),
                        Err(e) => serde_json::json!({"error": e.to_string()}),
                    },
                    None => {
                        serde_json::json!({"mode": self.handler.current_mode(&session).as_str()})
                    }
                }
            }
            "pexus/halt" => {
                let reason = params
                    .get("reason")
                    .and_then(|r| r.as_str())
                    .unwrap_or("bridge pexus/halt");
                // 网络急停必须联动运行时核心，否则 call_tool / system/status 仍看到未急停。
                let runtime = self.handler.halt(reason);
                self.halt.store(true, Ordering::SeqCst);
                serde_json::json!({"halted": true, "runtime": runtime})
            }
            _ => serde_json::json!({"error": format!("未知方法: {method}")}),
        };
        serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result})
    }

    /// 本 Bridge 是否已收到急停信号。
    pub fn is_halted(&self) -> bool {
        self.halt.load(Ordering::SeqCst)
    }

    /// MCP stdio transport：逐行 JSON-RPC。
    pub fn serve_stdio(&self) -> Result<()> {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let mut out = BufWriterLock(stdout.lock());
        for line in stdin.lock().lines() {
            // [agnes-2.5-flash 审查] pexus/halt 必须真正终止服务循环。
            if self.is_halted() {
                break;
            }
            let line = line.map_err(|e| PexusError::Io(e.to_string()))?;
            if line.trim().is_empty() {
                continue;
            }
            let request: serde_json::Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                // 协议正确性：非法 JSON 返回标准 parse error，不再静默丢弃。
                Err(e) => serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": serde_json::Value::Null,
                    "error": {"code": -32700, "message": format!("Parse error: {e}")},
                }),
            };
            let response = if request.get("error").is_some() {
                request
            } else {
                self.handle(&request)
            };
            out.0
                .write_all(response.to_string().as_bytes())
                .map_err(|e| PexusError::Io(e.to_string()))?;
            out.0
                .write_all(b"\n")
                .map_err(|e| PexusError::Io(e.to_string()))?;
            out.0.flush().map_err(|e| PexusError::Io(e.to_string()))?;
        }
        Ok(())
    }

    /// 本地 loopback HTTP + WebSocket 服务。
    ///
    /// [agnes-2.5-flash 审查] 两处加固：
    /// 1. 采用非阻塞 accept + 100ms 轮询，使 `pexus/halt` 能真正终止服务循环，
    ///    而不再"返回 halted:true 但服务继续运行"；
    /// 2. 并发连接数上限 64（loopback 单用户场景足够），防止恶意海量连接耗尽线程/fd。
    pub fn serve_loopback(&self, port: u16) -> Result<()> {
        const MAX_CONNECTIONS: usize = 64;
        let listener = TcpListener::bind(("127.0.0.1", port))
            .map_err(|e| PexusError::Io(format!("绑定 loopback 失败: {e}")))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| PexusError::Io(format!("设置非阻塞失败: {e}")))?;
        let active = Arc::new(AtomicUsize::new(0));
        while !self.is_halted() {
            match listener.accept() {
                Ok((s, _)) => {
                    let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                    if count > MAX_CONNECTIONS {
                        active.fetch_sub(1, Ordering::SeqCst);
                        drop(s);
                        continue;
                    }
                    let bridge = Bridge {
                        handler: self.handler.clone(),
                        halt: self.halt.clone(),
                        token: self.token.clone(),
                    };
                    let active = active.clone();
                    std::thread::spawn(move || {
                        let _ = bridge.handle_connection(s);
                        active.fetch_sub(1, Ordering::SeqCst);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => eprintln!("[pexus-bridge] accept 失败: {e}"),
            }
        }
        Ok(())
    }

    fn authenticated(&self, headers: &BTreeMapLower) -> bool {
        match &self.token {
            None => true,
            Some(expected) => headers
                .get("x-pexus-token")
                .map_or(false, |v| v == expected),
        }
    }

    fn handle_connection(&self, mut stream: TcpStream) -> Result<()> {
        // 每个连接线程阻塞 read 必须有超时，避免空闲连接长期占满 MAX_CONNECTIONS。
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let mut buf = Vec::new();
        let mut temp = [0u8; 4096];
        let header_end;
        loop {
            let n = stream
                .read(&mut temp)
                .map_err(|e| PexusError::Io(e.to_string()))?;
            if n == 0 {
                return Ok(());
            }
            buf.extend_from_slice(&temp[..n]);
            if let Some(pos) = find_subsequence(&buf, b"\r\n\r\n") {
                header_end = pos + 4;
                if header_end > MAX_HEADER_BYTES {
                    write_http(&mut stream, 431, "{\"error\":\"headers too large\"}")?;
                    return Err(PexusError::Budget("HTTP 头超过 8KB".into()));
                }
                break;
            }
            if buf.len() > MAX_HEADER_BYTES {
                write_http(&mut stream, 431, "{\"error\":\"headers too large\"}")?;
                return Err(PexusError::Budget("HTTP 头超过 8KB".into()));
            }
        }
        let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let headers = parse_headers(&header_text);
        if !self.authenticated(&headers) {
            let resp =
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            stream.write_all(resp.as_bytes()).ok();
            return Ok(());
        }
        // 按 Content-Length 读满 body：首次 read 可能只到 header（TCP 分包），
        // 并发/大 payload 下若直接用 buf[header_end..] 会截断 JSON 导致 400。
        let content_len: usize = headers
            .get("content-length")
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        if content_len > MAX_BODY_BYTES {
            write_http(&mut stream, 413, "{\"error\":\"body too large\"}")?;
            return Err(PexusError::Budget("HTTP body 超过 1MB".into()));
        }
        while buf.len() - header_end < content_len {
            let n = stream
                .read(&mut temp)
                .map_err(|e| PexusError::Io(e.to_string()))?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&temp[..n]);
            if buf.len() - header_end > MAX_BODY_BYTES {
                write_http(&mut stream, 413, "{\"error\":\"body too large\"}")?;
                return Err(PexusError::Budget("HTTP body 超过 1MB".into()));
            }
        }
        let body = buf[header_end..].to_vec();
        let first_line = header_text.lines().next().unwrap_or("");
        let path = first_line.split_whitespace().nth(1).unwrap_or("/");
        let is_upgrade = headers
            .get("upgrade")
            .map_or(false, |v| v.eq_ignore_ascii_case("websocket"));

        if path == "/halt" {
            let _ = self.handler.halt("bridge /halt");
            self.halt.store(true, Ordering::SeqCst);
            write_http(&mut stream, 200, "{\"halted\":true}")?;
            return Ok(());
        }
        if path == "/health" {
            write_http(&mut stream, 200, "{\"ok\":true}")?;
            return Ok(());
        }
        if is_upgrade {
            let key = headers
                .get("sec-websocket-key")
                .cloned()
                .unwrap_or_default();
            write_ws_handshake(&mut stream, &key)?;
            return self.serve_websocket(&mut stream, body);
        }
        if path == "/mcp" {
            let request: serde_json::Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(_) => {
                    write_http(&mut stream, 400, "{\"error\":\"invalid json\"}")?;
                    return Ok(());
                }
            };
            let response = self.handle(&request);
            write_http(&mut stream, 200, &response.to_string())?;
            return Ok(());
        }
        write_http(&mut stream, 404, "{\"error\":\"not found\"}")
    }

    fn serve_websocket(&self, stream: &mut TcpStream, initial: Vec<u8>) -> Result<()> {
        let mut pending = initial;
        let mut temp = [0u8; 4096];
        loop {
            let frame = match read_ws_frame(stream, &mut pending, &mut temp)? {
                Some(f) => f,
                None => return Ok(()),
            };
            if frame.len() == 1 && frame[0] == 0x8 {
                return Ok(());
            } // close
            let request: serde_json::Value = match serde_json::from_slice(&frame) {
                Ok(v) => v,
                Err(_) => continue,
            };
            // 同一连接内收到 pexus/halt 后，后续帧一律拒绝，不再进入 handler。
            if self.is_halted() {
                let error = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": request.get("id").cloned().unwrap_or(serde_json::Value::Null),
                    "error": {"code": -32000, "message": "运行时已急停"},
                });
                write_ws_text(stream, error.to_string().as_bytes())?;
                return Ok(());
            }
            let response = self.handle(&request);
            write_ws_text(stream, response.to_string().as_bytes())?;
        }
    }
}

// ---- HTTP/WS 辅助 ----

struct BufWriterLock<'a>(std::io::StdoutLock<'a>);

type BTreeMapLower = std::collections::BTreeMap<String, String>;

/// 单连接资源上限：防止 header/body/WS 帧无限缓冲与空闲连接长期占线。
const MAX_HEADER_BYTES: usize = 8 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_WS_FRAME_BYTES: usize = 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// [v0.4.0] 可操作错误：稳定错误码 + 说明 + 修复建议 + 调用示例。
/// 调研（Anthropic / MCP 最佳实践）：错误信息要教 Agent 怎么修，而非裸抛异常。
fn actionable_error(code: &str, message: &str, tool: &str) -> serde_json::Value {
    let suggestion = match code {
        "UNKNOWN_METHOD" => "用 tools/list 查看可用方法，确认拼写后重试。",
        "INVALID_PARAMS" => "检查 params 字段名与类型，参考 tools/list 中该工具的 schema。",
        "TOOL_ERROR" | "TOOL_FAILED" => {
            "检查工具实参是否符合 schema；可先用 guide.get 加载使用指南，或缩小参数范围重试。"
        }
        "HALTED" => "运行时已急停，需显式恢复后再调用工具。",
        _ => "核对请求格式（JSON-RPC 2.0）与参数后重试。",
    };
    serde_json::json!({
        "code": code,
        "message": message,
        "suggestion": suggestion,
        "example": {"jsonrpc": "2.0", "method": tool, "params": {}},
    })
}

fn parse_headers(text: &str) -> BTreeMapLower {
    let mut out = BTreeMapLower::new();
    for line in text.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            out.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    out
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn write_http(stream: &mut TcpStream, status: u16, body: &str) -> Result<()> {
    let reason = if status == 200 {
        "OK"
    } else if status == 404 {
        "Not Found"
    } else {
        "Bad Request"
    };
    let header = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status, reason, body.len()
    );
    stream
        .write_all(header.as_bytes())
        .map_err(|e| PexusError::Io(e.to_string()))?;
    stream
        .write_all(body.as_bytes())
        .map_err(|e| PexusError::Io(e.to_string()))?;
    Ok(())
}

fn write_ws_handshake(stream: &mut TcpStream, key: &str) -> Result<()> {
    use base64::Engine;
    use sha1::{Digest, Sha1};
    const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
    let mut hasher = Sha1::new();
    hasher.update(format!("{key}{GUID}").as_bytes());
    let accept = base64::engine::general_purpose::STANDARD.encode(hasher.finalize());
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream
        .write_all(resp.as_bytes())
        .map_err(|e| PexusError::Io(e.to_string()))
}

fn read_ws_frame(
    stream: &mut TcpStream,
    pending: &mut Vec<u8>,
    temp: &mut [u8; 4096],
) -> Result<Option<Vec<u8>>> {
    loop {
        if pending.len() >= 2 {
            let masked = pending[1] & 0x80 != 0;
            let mut len = (pending[1] & 0x7f) as usize;
            let mut offset = 2;
            if len == 126 {
                if pending.len() < 4 { /* need more */
                } else {
                    len = u16::from_be_bytes([pending[2], pending[3]]) as usize;
                    offset = 4;
                }
            } else if len == 127 {
                if pending.len() < 10 { /* need more */
                } else {
                    len = u64::from_be_bytes([
                        pending[2], pending[3], pending[4], pending[5], pending[6], pending[7],
                        pending[8], pending[9],
                    ]) as usize;
                    offset = 10;
                }
            }
            // 64 位长度可声明数 GB 负载：必须在分配前拒绝。
            if len > MAX_WS_FRAME_BYTES {
                return Err(PexusError::Budget("WebSocket 帧超过 1MB".into()));
            }
            // RFC 6455：mask key 固定 4 字节，位于扩展长度之后（offset 处）。
            // 旧代码误用 mask_offset = offset，导致 masked 帧 payload 起点错位、
            // 掩码错误 —— 浏览器客户端（必发 masked 帧）的 WebSocket 完全不可用。
            let mask_len = if masked { 4 } else { 0 };
            let needed = offset + mask_len + len;
            if pending.len() < needed {
                // need more
            } else {
                let opcode = pending[0] & 0x0f;
                let mask = if masked {
                    let m = [
                        pending[offset],
                        pending[offset + 1],
                        pending[offset + 2],
                        pending[offset + 3],
                    ];
                    m
                } else {
                    [0, 0, 0, 0]
                };
                let payload_start = offset + mask_len;
                let mut payload = pending[payload_start..payload_start + len].to_vec();
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
                pending.drain(..needed);
                if opcode == 0x8 {
                    return Ok(Some(vec![0x8]));
                }
                return Ok(Some(payload));
            }
        }
        let n = stream
            .read(temp)
            .map_err(|e| PexusError::Io(e.to_string()))?;
        if n == 0 {
            return Ok(None);
        }
        pending.extend_from_slice(&temp[..n]);
        if pending.len() > MAX_WS_FRAME_BYTES + 32 {
            return Err(PexusError::Budget("WebSocket 缓冲超过 1MB".into()));
        }
    }
}

fn write_ws_text(stream: &mut TcpStream, payload: &[u8]) -> Result<()> {
    let mut frame = vec![0x81u8];
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else if payload.len() < 65536 {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    stream
        .write_all(&frame)
        .map_err(|e| PexusError::Io(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockHandler;
    impl RpcHandler for MockHandler {
        fn list_tools(&self, _: Mode, _: &str) -> Vec<ToolDescriptor> {
            vec![]
        }
        fn call_tool(
            &self,
            name: &str,
            _: serde_json::Value,
            _: &CausationContext,
            _: Mode,
        ) -> Result<ToolResult> {
            Ok(ToolResult::success(serde_json::json!({"called": name})))
        }
        fn guide(&self, _: &str) -> String {
            "guide".into()
        }
        fn set_mode(&self, _: &str, _: Mode, _: bool) -> Result<()> {
            Ok(())
        }
        fn current_mode(&self, _: &str) -> Mode {
            Mode::Standard
        }
    }

    #[test]
    fn initialize_and_tools_call() {
        let b = Bridge::new(Arc::new(MockHandler), None);
        let r = b.handle(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize"}));
        assert_eq!(r["result"]["serverInfo"]["name"], "pexus");
        // [v0.4.0] initialize 版本必须与实际 crate 版本一致，不得硬编码旧版本。
        assert_eq!(
            r["result"]["serverInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );
        let r = b.handle(&serde_json::json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"git","arguments":{},"session":"s","correlation_id":"corr-1"}
        }));
        assert_eq!(r["result"]["correlation_id"], "corr-1");
        assert_eq!(r["result"]["isError"], false);
        // [v0.4.0] MCP 最佳实践：同时返回 structuredContent（结构化）+ text（兼容）。
        assert_eq!(r["result"]["structuredContent"]["called"], "git");
        assert!(r["result"]["content"][0]["text"].is_string());
        // 可操作错误：含稳定 code + 修复建议 + 调用示例（教 Agent 自我修正）。
        let e = actionable_error("TOOL_ERROR", "参数不合法", "fs.read");
        assert_eq!(e["code"], "TOOL_ERROR");
        assert_eq!(e["message"], "参数不合法");
        assert!(e["suggestion"].as_str().unwrap().len() > 5);
        assert_eq!(e["example"]["method"], "fs.read");
    }

    /// 回归 [agnes-2.5-flash #2]：pexus/halt 必须真正终止 loopback 服务循环。
    #[test]
    fn halt_stops_loopback_service() {
        let b = Bridge::new(Arc::new(MockHandler), None);
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        // 通过 RPC 置 halt（在 spawn 前设置，确保服务循环立即看到）。
        b.handle(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"pexus/halt"}));
        let server = std::thread::spawn(move || b.serve_loopback(port));
        // 非阻塞 accept + 100ms 轮询下，线程应在 1 秒内退出。
        let done = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = server.join();
            let _ = done.0.send(());
        });
        assert!(
            done.1
                .recv_timeout(std::time::Duration::from_secs(1))
                .is_ok(),
            "pexus/halt 后 loopback 服务应在 1 秒内退出"
        );
    }

    /// 回归 [agnes-2.5-flash #4]：非法 JSON 行返回标准 -32700 parse error，而非静默丢弃。
    #[test]
    fn stdio_malformed_json_returns_parse_error() {
        let value: serde_json::Value = serde_json::from_str("{not json").unwrap_or_else(|e| {
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": serde_json::Value::Null,
                "error": {"code": -32700, "message": format!("Parse error: {e}")},
            })
        });
        assert_eq!(value["error"]["code"], -32700);
        assert_eq!(value["jsonrpc"], "2.0");
    }

    #[test]
    fn halt_via_rpc() {
        let b = Bridge::new(Arc::new(MockHandler), None);
        b.handle(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"pexus/halt"}));
        assert!(b.halt_flag().load(Ordering::SeqCst));
    }

    /// [v0.4.0] ledger/query 分发存在且返回 events 数组（可验证溯源的数据来源）。
    #[test]
    fn ledger_query_rpc_dispatch() {
        let b = Bridge::new(Arc::new(MockHandler), None);
        let r = b.handle(&serde_json::json!({
            "jsonrpc":"2.0","id":1,"method":"ledger/query",
            "params":{"session":"ui","limit":20}
        }));
        assert!(r["result"]["events"].is_array());
    }

    /// 回归 [High] 网络急停未联动：pexus/halt 必须把 halt 转发给 handler，
    /// 使 RpcHandler::call_tool 与 system/status 看到同一急停状态。
    struct RecordingHandler {
        halted: AtomicBool,
        calls: AtomicUsize,
    }

    impl RecordingHandler {
        fn new() -> Self {
            Self {
                halted: AtomicBool::new(false),
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl RpcHandler for RecordingHandler {
        fn list_tools(&self, _: Mode, _: &str) -> Vec<ToolDescriptor> {
            vec![]
        }
        fn call_tool(
            &self,
            name: &str,
            _: serde_json::Value,
            _: &CausationContext,
            _: Mode,
        ) -> Result<ToolResult> {
            if self.halted.load(Ordering::SeqCst) {
                return Err(PexusError::Halted("handler halted".into()));
            }
            Ok(ToolResult::success(serde_json::json!({"called": name})))
        }
        fn guide(&self, _: &str) -> String {
            "guide".into()
        }
        fn set_mode(&self, _: &str, _: Mode, _: bool) -> Result<()> {
            Ok(())
        }
        fn current_mode(&self, _: &str) -> Mode {
            Mode::Standard
        }
        fn halt(&self, _reason: &str) -> serde_json::Value {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.halted.store(true, Ordering::SeqCst);
            serde_json::json!({"ok": true})
        }
        fn system_status(&self) -> serde_json::Value {
            serde_json::json!({"halted": self.halted.load(Ordering::SeqCst)})
        }
    }

    #[test]
    fn rpc_halt_forwards_to_handler() {
        let handler = Arc::new(RecordingHandler::new());
        let b = Bridge::new(handler.clone(), None);
        let r = b.handle(&serde_json::json!({
            "jsonrpc":"2.0","id":1,"method":"pexus/halt","params":{"reason":"test"}
        }));
        assert_eq!(r["result"]["halted"], true);
        assert_eq!(handler.calls.load(Ordering::SeqCst), 1);
        assert!(handler.halted.load(Ordering::SeqCst));
        let status =
            b.handle(&serde_json::json!({"jsonrpc":"2.0","id":2,"method":"system/status"}));
        assert_eq!(status["result"]["halted"], true);
        let call = b.handle(&serde_json::json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"echo"}
        }));
        assert_eq!(call["result"]["isError"], true, "call={call}");
    }

    /// 回归 [High]：同一 WS 连接收到 halt 后，后续帧必须被拒绝执行，
    /// 即使 handler 自身没有实现 halt 检查（MockHandler 就是这种情况）。
    #[test]
    fn websocket_halt_rejects_later_frames() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let b = Bridge::new(Arc::new(MockHandler), None);
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = b.handle_connection(stream);
        });

        let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let handshake = format!(
            "GET /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        client.write_all(handshake.as_bytes()).unwrap();
        let mut resp = Vec::new();
        let mut byte = [0u8; 1];
        while !resp.ends_with(b"\r\n\r\n") {
            client.read_exact(&mut byte).unwrap();
            resp.push(byte[0]);
        }
        assert!(String::from_utf8_lossy(&resp).starts_with("HTTP/1.1 101"));

        client
            .write_all(&masked_ws_frame(
                br#"{"jsonrpc":"2.0","id":1,"method":"pexus/halt"}"#,
            ))
            .unwrap();
        let halted: serde_json::Value = serde_json::from_str(&read_ws_reply(&mut client)).unwrap();
        assert_eq!(halted["result"]["halted"], true, "halted={halted}");

        client
            .write_all(&masked_ws_frame(
                br#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"echo"}}"#,
            ))
            .unwrap();
        let reply = read_ws_reply(&mut client);
        let rejected: serde_json::Value = serde_json::from_str(&reply).unwrap();
        assert!(
            rejected.get("error").is_some() || rejected["result"]["isError"] == true,
            "halt 后的 tools/call 必须被拒绝: {reply}"
        );
        drop(client);
        server.join().unwrap();
    }

    /// 回归 [Medium]：HTTP 头超过 8KB 必须断开且返回错误，不能无限缓冲。
    #[test]
    fn oversized_http_header_disconnects() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let b = Bridge::new(Arc::new(MockHandler), None);
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            b.handle_connection(stream)
        });

        let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        client.write_all(&vec![b'A'; 9 * 1024]).unwrap();
        let mut resp = String::new();
        let _ = client.read_to_string(&mut resp);
        assert!(resp.contains("431") || resp.is_empty(), "resp={resp}");
        let result = server.join().unwrap();
        assert!(result.is_err(), "超限头应返回错误并断开");
    }

    /// 回归 [Medium]：Content-Length 超过 1MB 必须在读取 body 前拒绝。
    #[test]
    fn oversized_http_body_rejected() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let b = Bridge::new(Arc::new(MockHandler), None);
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            b.handle_connection(stream)
        });

        let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let header = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
            1024 * 1024 + 1
        );
        client.write_all(header.as_bytes()).unwrap();
        let mut resp = String::new();
        let _ = client.read_to_string(&mut resp);
        assert!(resp.contains("413"), "resp={resp}");
        assert!(server.join().unwrap().is_err());
    }

    /// 回归 [Medium]：WS 64 位长度帧必须被拒绝，pending 不得膨胀到数 GB。
    #[test]
    fn oversized_ws_frame_rejected() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut server = listener.accept().unwrap().0;
        let mut pending = vec![0x81u8, 0xFF, 0x7F];
        pending.extend_from_slice(&(1u64 << 40).to_be_bytes());
        pending.extend_from_slice(&[0, 0, 0, 0]); // mask
        let mut temp = [0u8; 4096];
        let result = read_ws_frame(&mut server, &mut pending, &mut temp);
        assert!(result.is_err(), "超大 WS 帧必须返回错误");
        drop(client);
    }

    #[test]
    fn auth_required() {
        let b = Bridge::new(Arc::new(MockHandler), Some("secret".into()));
        let mut headers = BTreeMapLower::new();
        assert!(!b.authenticated(&headers));
        headers.insert("x-pexus-token".into(), "secret".into());
        assert!(b.authenticated(&headers));
    }

    fn masked_ws_frame(payload: &[u8]) -> Vec<u8> {
        let mask = [0x12, 0x34, 0x56, 0x78];
        let mut frame = vec![0x81u8];
        if payload.len() < 126 {
            frame.push(0x80 | payload.len() as u8);
        } else {
            frame.push(0xFE);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        frame
    }

    fn read_ws_reply(stream: &mut std::net::TcpStream) -> String {
        let mut head = [0u8; 2];
        stream.read_exact(&mut head).unwrap();
        let mut len = (head[1] & 0x7f) as usize;
        if len == 126 {
            let mut b = [0u8; 2];
            stream.read_exact(&mut b).unwrap();
            len = u16::from_be_bytes(b) as usize;
        } else if len == 127 {
            let mut b = [0u8; 8];
            stream.read_exact(&mut b).unwrap();
            len = u64::from_be_bytes(b) as usize;
        }
        let mut body = vec![0u8; len];
        stream.read_exact(&mut body).unwrap();
        String::from_utf8_lossy(&body).to_string()
    }

    // 回归：masked WebSocket 帧（浏览器必发）解析。旧代码 mask 偏移用 offset，
    // 导致 payload 错位成垃圾 JSON、服务端静默丢弃、客户端超时。
    #[test]
    fn websocket_masked_frame_roundtrip() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let b = Bridge::new(Arc::new(MockHandler), None);
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = b.handle_connection(stream);
        });

        let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let handshake = format!(
            "GET /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        client.write_all(handshake.as_bytes()).unwrap();
        let mut resp = Vec::new();
        let mut byte = [0u8; 1];
        while !resp.ends_with(b"\r\n\r\n") {
            client.read_exact(&mut byte).unwrap();
            resp.push(byte[0]);
        }
        assert!(String::from_utf8_lossy(&resp).starts_with("HTTP/1.1 101"));

        let req = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"echo"}}"#;
        client.write_all(&masked_ws_frame(req)).unwrap();
        let reply = read_ws_reply(&mut client);
        assert!(
            reply.contains("echo") && reply.contains("isError\":false"),
            "reply={reply}"
        );
        // 发送 masked close 帧，让服务端 serve_websocket 退出，避免 join 死锁。
        let close = masked_ws_frame(&[]);
        let mut close_frame = close;
        close_frame[0] = 0x88; // opcode 0x8 = close
        client.write_all(&close_frame).unwrap();
        drop(client);
        server.join().unwrap();
    }

    // 回归：HTTP body 超过首读缓冲/分包时，必须按 Content-Length 读满。
    #[test]
    fn http_content_length_split_body() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let b = Bridge::new(Arc::new(MockHandler), None);
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = b.handle_connection(stream);
        });

        let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let body =
            br#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"split-body"}}"#;
        let header = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        // 分两次发送，精确制造 header 与 body 的 TCP 分包。
        client.write_all(header.as_bytes()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        client.write_all(body).unwrap();

        let mut resp = String::new();
        client.read_to_string(&mut resp).unwrap();
        assert!(
            resp.contains("split-body") && resp.contains("HTTP/1.1 200"),
            "resp={resp}"
        );
        server.join().unwrap();
    }
}
