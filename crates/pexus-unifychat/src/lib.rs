//! # pexus-unifychat
//!
//! 聊天记录导入与云端转本地（§15）。Edge 模块，对接 unifychat 仓库。
//! 导入数据不进入实时因果链，但作为历史节点被回放引用。

pub mod formats;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::Arc;

use parking_lot::RwLock;
use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::external::{
    ChatSource, ImportPreview, ImportedConversation, ImportedMessage, SyncWatermark,
};
use pexus_types::{new_id, PexusError, Result};

/// 敏感字段脱敏（密钥、token、邮箱、手机号、身份证、银行卡）。
///
/// [agnes-2.5-flash 审查] 三处加固：
/// 1. 扫描器全程使用 char 边界，中文/emoji 消息不再因 byte 切片 panic；
/// 2. 每类模式循环替换**所有**匹配，而非只脱敏第一条（多条手机号/邮箱曾原样泄露）；
/// 3. 手机号校验第二位 ∈ [3-9]，避免把 10/11/12 开头的订单号误脱敏。
pub fn redact_text(input: &str) -> (String, Vec<String>) {
    // [v0.5.0 Medium] 单遍线性扫描：一次遍历收集所有敏感区间（char 索引），
    // 取最长且不重叠的匹配，再顺序输出。彻底消除旧实现的 O(n²) 字符 Vec 重建，
    // 也没有「10_000 次上限后剩余明文原样泄露」问题——所有匹配必被覆盖。
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut spans: Vec<(usize, usize, &'static str, &'static str)> = Vec::new(); // (start, end, label, replacement)

    let mut i = 0;
    while i < n {
        let mut best: Option<(usize, &'static str, &'static str)> = None; // (len, label, replacement)
                                                                          // api_key[:=] value（最长，优先整段吃掉，避免内部 token 被二次处理）。
        if let Some((len, label)) = match_api_key(&chars, i) {
            best = Some((len, label, "[REDACTED_KEY]"));
        }
        // token 前缀。
        if let Some((len, label)) = match_token(&chars, i) {
            if best.map_or(true, |(b, _, _)| len > b) {
                best = Some((len, label, "[TOKEN]"));
            }
        }
        // 邮箱（含 @）。
        if let Some((len, label)) = match_email(&chars, i) {
            if best.map_or(true, |(b, _, _)| len > b) {
                best = Some((len, label, "[EMAIL]"));
            }
        }
        // 身份证 18 位（优先于银行卡 16-19 位）。
        if let Some((len, label)) = match_id_card(&chars, i) {
            if best.map_or(true, |(b, _, _)| len > b) {
                best = Some((len, label, "[ID]"));
            }
        }
        // 手机号 11 位（第二位 3-9，优先于银行卡）。
        if let Some((len, label)) = match_phone(&chars, i) {
            if best.map_or(true, |(b, _, _)| len > b) {
                best = Some((len, label, "[PHONE]"));
            }
        }
        // 银行卡 16-19 位。
        if let Some((len, label)) = match_bank_card(&chars, i) {
            if best.map_or(true, |(b, _, _)| len > b) {
                best = Some((len, label, "[BANK]"));
            }
        }
        match best {
            Some((len, label, replacement)) => {
                spans.push((i, i + len, label, replacement));
                i += len; // 跳过整段，内部不再产生重叠匹配
            }
            None => i += 1,
        }
    }

    if spans.is_empty() {
        return (input.to_string(), Vec::new());
    }
    let mut out = String::with_capacity(input.len());
    let mut found = Vec::new();
    let mut cursor = 0;
    for (start, end, label, replacement) in spans {
        for c in &chars[cursor..start] {
            out.push(*c);
        }
        out.push_str(replacement);
        if !found.iter().any(|f| f == label) {
            found.push(label.to_string());
        }
        cursor = end;
    }
    for c in &chars[cursor..] {
        out.push(*c);
    }
    (out, found)
}

/// [v0.11.0 High] 递归脱敏 JSON 值：对所有字符串叶子应用 redact_text，
/// 覆盖 tool_calls.input 等此前明文落盘的嵌套字段。返回是否命中过敏感串。
fn redact_value(v: &mut serde_json::Value) -> bool {
    const SENSITIVE_KEYS: &[&str] = &[
        "api_key",
        "apikey",
        "api-key",
        "token",
        "access_token",
        "password",
        "secret",
        "authorization",
        "credential",
        "private_key",
    ];
    fn sensitive_key(k: &str) -> bool {
        let lower = k.to_ascii_lowercase();
        SENSITIVE_KEYS.iter().any(|s| lower.contains(s))
    }
    fn wipe(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::String(s) => *s = "[REDACTED_KEY]".into(),
            serde_json::Value::Object(map) => {
                for val in map.values_mut() {
                    wipe(val);
                }
            }
            serde_json::Value::Array(arr) => {
                for val in arr.iter_mut() {
                    wipe(val);
                }
            }
            other => *other = serde_json::Value::String("[REDACTED_KEY]".into()),
        }
    }
    let mut hit = false;
    match v {
        serde_json::Value::String(s) => {
            let (clean, fields) = redact_text(s);
            if !fields.is_empty() {
                *s = clean;
                hit = true;
            }
        }
        serde_json::Value::Object(map) => {
            // [v0.11.0] 敏感 key 名 → 整体抹除其 value（如 tool_calls.input.api_key），
            // 即便 value 自身不含可识别 marker 也不得明文落盘。
            for (k, val) in map.iter_mut() {
                if sensitive_key(k) {
                    wipe(val);
                    hit = true;
                } else {
                    hit |= redact_value(val);
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for val in arr.iter_mut() {
                hit |= redact_value(val);
            }
        }
        _ => {}
    }
    hit
}

/// [v0.11.0 High] 对整条导入会话脱敏：title / project_name / 每条消息的
/// content / tool_calls / attachments 全部覆盖（此前只脱敏 content）。
fn redact_conversation(c: &mut ImportedConversation) {
    let mut hit = false;
    if let Some(title) = c.title.as_deref() {
        let (clean, fields) = redact_text(title);
        if !fields.is_empty() {
            c.title = Some(clean);
            hit = true;
        }
    }
    if let Some(project) = c.project_name.as_deref() {
        let (clean, fields) = redact_text(project);
        if !fields.is_empty() {
            c.project_name = Some(clean);
            hit = true;
        }
    }
    for m in &mut c.messages {
        let (clean, fields) = redact_text(&m.content);
        if !fields.is_empty() {
            m.content = clean;
            hit = true;
        }
        if let Some(tcs) = m.tool_calls.as_mut() {
            for tc in tcs.iter_mut() {
                hit |= redact_value(tc);
            }
        }
        if let Some(atts) = m.attachments.as_mut() {
            for a in atts.iter_mut() {
                let (clean, fields) = redact_text(&a.name);
                if !fields.is_empty() {
                    a.name = clean;
                    hit = true;
                }
                let (clean, fields) = redact_text(&a.ref_);
                if !fields.is_empty() {
                    a.ref_ = clean;
                    hit = true;
                }
            }
        }
    }
    if hit {
        c.redacted = true;
    }
}

// ---- 单遍模式匹配器：在 chars 的 pos 处判定是否起始一类敏感串，返回 (char 长度, label) ----

fn digit(c: &char) -> bool {
    c.is_ascii_digit()
}

fn match_phone(c: &[char], p: usize) -> Option<(usize, &'static str)> {
    if p + 11 <= c.len()
        && c[p] == '1'
        && matches!(c[p + 1], '3'..='9')
        && c[p + 1..p + 11].iter().all(digit)
    {
        Some((11, "phone"))
    } else {
        None
    }
}

fn match_id_card(c: &[char], p: usize) -> Option<(usize, &'static str)> {
    if p + 18 <= c.len()
        && c[p..p + 17].iter().all(digit)
        && matches!(c[p + 17], '0'..='9' | 'X' | 'x')
    {
        Some((18, "id_card"))
    } else {
        None
    }
}

fn match_bank_card(c: &[char], p: usize) -> Option<(usize, &'static str)> {
    if !digit(&c[p]) {
        return None;
    }
    let mut len = 0;
    while p + len < c.len() && digit(&c[p + len]) && len < 19 {
        len += 1;
    }
    if (16..=19).contains(&len) {
        Some((len, "bank_card"))
    } else {
        None
    }
}

fn match_token(c: &[char], p: usize) -> Option<(usize, &'static str)> {
    // [v0.16.0 Low] 补齐统一密钥识别器覆盖的前缀：
    // 旧实现漏了 `xoxb-`/`xoxp-`（Slack）与 `AKIA`/`ASIA`（AWS），
    // 这些会随聊天记录明文持久化到 cache/unifychat.json。
    for prefix in [
        "github_pat_",
        "sk_",
        "sk-",
        "pk_",
        "ghp_",
        "gho_",
        "xoxb-",
        "xoxp-",
        "AIza",
    ] {
        let pc: Vec<char> = prefix.chars().collect();
        if p + pc.len() <= c.len() && c[p..p + pc.len()] == pc[..] {
            let mut len = pc.len();
            while p + len < c.len()
                && (c[p + len].is_ascii_alphanumeric() || c[p + len] == '_' || c[p + len] == '-')
            {
                len += 1;
            }
            if len - pc.len() >= 8 {
                return Some((len, "token"));
            }
        }
    }
    // AWS Access Key ID：固定前缀 AKIA/ASIA + 16 位大写字母数字。
    for prefix in ["AKIA", "ASIA"] {
        let pc: Vec<char> = prefix.chars().collect();
        if p + pc.len() <= c.len() && c[p..p + pc.len()] == pc[..] {
            let mut len = pc.len();
            while p + len < c.len() && c[p + len].is_ascii_alphanumeric() {
                len += 1;
            }
            if len - pc.len() >= 16 {
                return Some((len, "token"));
            }
        }
    }
    // [v0.16.0 Low] PEM 私钥块：整块脱敏（含 BEGIN/END 行与中间 base64）。
    // 头部形如 `-----BEGIN RSA PRIVATE KEY-----`（BEGIN 与 PRIVATE 之间是算法名），
    // 故按「-----BEGIN 」前缀 + 后续任意位置出现 PRIVATE KEY-----」判定。
    const PEM_BEGIN: &[char] = &['-', '-', '-', '-', '-', 'B', 'E', 'G', 'I', 'N', ' '];
    const PEM_END_MARK: &[char] = &[
        'P', 'R', 'I', 'V', 'A', 'T', 'E', ' ', 'K', 'E', 'Y', '-', '-', '-', '-', '-',
    ];
    if c.len() >= p + PEM_BEGIN.len() && c[p..p + PEM_BEGIN.len()] == PEM_BEGIN[..] {
        // 找到 END 行则吞到该行末尾；未闭合则吞到结尾（宁可多脱敏，不可漏密钥）。
        let mut len = 0usize;
        let mut found_end = false;
        // BEGIN 行本身也含 "PRIVATE KEY-----"，故 END 搜索必须从 BEGIN 行之后开始。
        let mut search_from = p + PEM_BEGIN.len();
        while search_from < c.len() && c[search_from] != '\n' {
            search_from += 1;
        }
        let mut i = search_from;
        while i + PEM_END_MARK.len() <= c.len() {
            if c[i..i + PEM_END_MARK.len()] == PEM_END_MARK[..] {
                // END 标记（"PRIVATE KEY-----"）本身就结束该行：
                // 不可再扫描到换行，否则会连带吞掉同一行后续的正常文本。
                len = (i + PEM_END_MARK.len()) - p;
                found_end = true;
                break;
            }
            i += 1;
        }
        if !found_end {
            len = c.len() - p;
        }
        if len > PEM_BEGIN.len() {
            return Some((len, "private_key"));
        }
    }
    None
}

fn match_api_key(c: &[char], p: usize) -> Option<(usize, &'static str)> {
    // [v0.11.0 Medium] marker 大小写不敏感（API_KEY=/Api-Key: 曾漏脱敏），
    // 并补充无下划线/连字符变体（apikey=, password=, authorization=）。
    const MARKERS: &[&str] = &[
        "api_key=",
        "api_key:",
        "api-key=",
        "api-key:",
        "apikey=",
        "apikey:",
        "password=",
        "password:",
        "authorization=",
        "authorization:",
        "token=",
        "token:",
        "access_token=",
    ];
    for marker in MARKERS {
        let mc: Vec<char> = marker.chars().collect();
        if p + mc.len() <= c.len()
            && c[p..p + mc.len()]
                .iter()
                .zip(mc.iter())
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            let mut q = p + mc.len();
            while q < c.len() && (c[q].is_whitespace() || c[q] == '"' || c[q] == '\'') {
                q += 1;
            }
            let value_start = q;
            while q < c.len() && !c[q].is_whitespace() && c[q] != '"' && c[q] != '\'' {
                q += 1;
            }
            if q > value_start {
                return Some((q - p, "api_key"));
            }
        }
    }
    None
}

fn match_email(c: &[char], p: usize) -> Option<(usize, &'static str)> {
    // 从 local-part 起点 p 正向匹配到 @ 再匹配域名，保证 span 起点 == 当前扫描位置，
    // 避免旧实现从 @ 向左回溯导致 span 起点落在已扫描区、产生重叠区间越界。
    let is_local = |x: &char| x.is_ascii_alphanumeric() || "._%+-".contains(*x);
    if !is_local(&c[p]) {
        return None;
    }
    let mut q = p;
    while q < c.len() && is_local(&c[q]) {
        q += 1;
    }
    if q >= c.len() || c[q] != '@' || q == p {
        return None;
    }
    let at = q;
    q += 1;
    while q < c.len() && (c[q].is_ascii_alphanumeric() || c[q] == '.' || c[q] == '-') {
        q += 1;
    }
    let domain = &c[at + 1..q];
    // 域名需形如 x.y：含点、点不在末尾、总长至少 3。
    if domain.len() >= 3 && domain.contains(&'.') && *domain.last().unwrap() != '.' {
        Some((q - p, "email"))
    } else {
        None
    }
}

/// 来源识别（按文件名与内容特征）。
pub fn detect(path: &Path) -> Result<Option<ChatSource>> {
    if !path.exists() {
        return Err(PexusError::NotFound(format!(
            "路径不存在: {}",
            path.display()
        )));
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let candidates = [
        ("dsh", ChatSource::Dsh),
        ("workbuddy", ChatSource::Workbuddy),
        ("codebuddy", ChatSource::Codebuddy),
        ("trae", ChatSource::Trae),
        ("opencode", ChatSource::Opencode),
        ("unifychat", ChatSource::Cloud),
    ];
    for (needle, source) in candidates {
        if name.contains(needle) {
            return Ok(Some(source));
        }
    }
    // 内容探测：真实格式适配器加权识别。
    if path.is_file() {
        if let Ok(Some((source, _))) = formats::detect_by_content(path) {
            return Ok(Some(source));
        }
        if let Ok(file) = std::fs::File::open(path) {
            for line in std::io::BufReader::new(file).lines().take(5).flatten() {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                    if let Some(src) = v.get("source").and_then(|s| s.as_str()) {
                        if let Some(source) = ChatSource::parse(src) {
                            return Ok(Some(source));
                        }
                    }
                }
            }
        }
    }
    Ok(None)
}

/// 解析入口：优先真实格式适配器，兼容旧调用名。
pub fn parse_file(path: &Path, source: ChatSource) -> Result<Vec<ImportedConversation>> {
    parse_path_compat(path, source)
}

/// 磁盘持久化快照。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct PersistedStore {
    conversations: BTreeMap<String, ImportedConversation>,
    watermarks: BTreeMap<String, SyncWatermark>,
}

/// UnifyChat 服务。
pub struct UnifyChat {
    conversations: RwLock<BTreeMap<String, ImportedConversation>>,
    watermarks: RwLock<BTreeMap<String, SyncWatermark>>,
    event_sink: RwLock<Option<Arc<dyn Fn(RawEvent) + Send + Sync>>>,
    /// 可选持久化路径：设置后 import/sync 会自动落盘，构造时自动加载。
    /// CLI 为一次性进程，无持久化会导致"导入后查不到"，故生产 Runtime 必须设置。
    store_path: Option<std::path::PathBuf>,
}

impl Default for UnifyChat {
    fn default() -> Self {
        Self::new()
    }
}

impl UnifyChat {
    pub fn new() -> Self {
        Self {
            conversations: RwLock::new(BTreeMap::new()),
            watermarks: RwLock::new(BTreeMap::new()),
            event_sink: RwLock::new(None),
            store_path: None,
        }
    }

    /// 以持久化路径构造：若文件存在则加载历史会话与水位线。
    pub fn with_persistence(path: &Path) -> Result<Self> {
        let mut svc = Self::new();
        svc.store_path = Some(path.to_path_buf());
        svc.load()?;
        Ok(svc)
    }

    /// 从磁盘加载（不存在则视为空，不报错）。
    fn load(&mut self) -> Result<()> {
        let Some(path) = &self.store_path else {
            return Ok(());
        };
        if !path.exists() {
            return Ok(());
        }
        let text = std::fs::read_to_string(path)
            .map_err(|e| PexusError::Io(format!("读取 UnifyChat 存储失败: {e}")))?;
        if text.trim().is_empty() {
            return Ok(());
        }
        let snapshot: PersistedStore = serde_json::from_str(&text)
            .map_err(|e| PexusError::Serialization(format!("UnifyChat 存储损坏: {e}")))?;
        *self.conversations.write() = snapshot.conversations;
        *self.watermarks.write() = snapshot.watermarks;
        Ok(())
    }

    /// 持久化当前会话与水位线（原子替换，避免半写文件）。
    fn save(&self) -> Result<()> {
        let Some(path) = &self.store_path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| PexusError::Io(format!("创建 UnifyChat 存储目录失败: {e}")))?;
        }
        let snapshot = PersistedStore {
            conversations: self.conversations.read().clone(),
            watermarks: self.watermarks.read().clone(),
        };
        let text = serde_json::to_string(&snapshot)
            .map_err(|e| PexusError::Serialization(e.to_string()))?;
        // [v0.5.0 Medium] 唯一临时文件 + create_new + 0600 + sync_all：
        // 固定 .json.tmp 在多进程/多实例并发 save 时 rename 互相覆盖，可致半写或丢失导入。
        // create_new 保证 tmp 独占；sync_all 保证 rename 前数据落盘。
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = path.with_extension(format!("json.tmp.{}", new_id()));
        {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|e| PexusError::Io(format!("创建 UnifyChat 临时存储失败: {e}")))?;
            f.write_all(text.as_bytes())
                .map_err(|e| PexusError::Io(format!("写入 UnifyChat 存储失败: {e}")))?;
            f.sync_all()
                .map_err(|e| PexusError::Io(format!("UnifyChat 存储 fsync 失败: {e}")))?;
        }
        std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            PexusError::Io(format!("提交 UnifyChat 存储失败: {e}"))
        })?;
        Ok(())
    }

    pub fn set_event_sink(&self, sink: Arc<dyn Fn(RawEvent) + Send + Sync>) {
        *self.event_sink.write() = Some(sink);
    }

    fn emit(&self, event_type: EventType, payload: serde_json::Value) {
        if let Some(sink) = self.event_sink.read().clone() {
            let ctx = CausationContext::default();
            sink(RawEvent::new(event_type, &ctx.session, &new_id(), payload).inherit(&ctx));
        }
    }

    /// 预览：数量、时间范围、敏感字段、已导入数。
    pub fn preview(&self, source: ChatSource, path: &Path) -> Result<ImportPreview> {
        let convs = parse_path_compat(path, source)?;
        Ok(self.preview_from(source, path, &convs))
    }

    /// 从已解析的会话构造预览，避免 import 重复解析文件（TOCTOU）。
    fn preview_from(
        &self,
        source: ChatSource,
        path: &Path,
        convs: &[ImportedConversation],
    ) -> ImportPreview {
        let mut sensitive = BTreeSet::new();
        let mut time_range = None;
        let mut message_count = 0;
        let already = convs
            .iter()
            .filter(|c| self.conversations.read().contains_key(&c.dedup_key()))
            .count();
        for c in convs {
            for m in &c.messages {
                message_count += 1;
                let (_, fields) = redact_text(&m.content);
                for f in fields {
                    sensitive.insert(f);
                }
                if time_range.is_none() {
                    time_range = Some((m.timestamp, m.timestamp));
                } else if let Some((ref mut lo, ref mut hi)) = time_range {
                    *lo = (*lo).min(m.timestamp);
                    *hi = (*hi).max(m.timestamp);
                }
            }
        }
        ImportPreview {
            source,
            path: path.display().to_string(),
            conversation_count: convs.len(),
            message_count,
            time_range,
            sensitive_fields: sensitive.into_iter().collect(),
            already_imported: already,
        }
    }

    /// 计算文件内容哈希（preview 时记录，import 时校验，消除 TOCTOU）。
    pub fn file_content_hash(path: &Path) -> Result<String> {
        use sha2::{Digest, Sha256};
        let bytes = std::fs::read(path)
            .map_err(|e| PexusError::Io(format!("读取 {} 失败: {e}", path.display())))?;
        Ok(hex::encode(Sha256::digest(&bytes)))
    }

    /// 带内容绑定的导入：文件哈希与 preview 时不一致则拒绝，防止确认后内容被替换。
    /// [v0.3.0 #M1] 保留原 `import` 供不受信任场景之外的调用，CLI 确认流程必须走本方法。
    pub fn import_verified(
        &self,
        source: ChatSource,
        path: &Path,
        dry_run: bool,
        confirmed: bool,
        expected_hash: &str,
    ) -> Result<ImportPreview> {
        use sha2::{Digest, Sha256};
        // [v0.5.0 High] 消除 TOCTOU：读取一次字节 → 算哈希 → 校验 →
        // 从「同一份字节」写入进程独占临时文件并解析。旧实现校验哈希后
        // import() 又重新读原路径，窗口期替换文件即可导入未确认内容。
        let bytes = std::fs::read(path)
            .map_err(|e| PexusError::Io(format!("读取 {} 失败: {e}", path.display())))?;
        let actual = hex::encode(Sha256::digest(&bytes));
        if actual != expected_hash {
            return Err(PexusError::Policy(format!(
                "文件在预览后已被修改（预览哈希 {expected_hash}，当前 {actual}），请重新预览确认"
            )));
        }
        if dry_run {
            // dry-run 也用同一份字节生成预览，保证看到的就是将导入的。
            let convs = parse_bytes(&bytes, source)?;
            return Ok(self.preview_from(source, path, &convs));
        }
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = std::env::temp_dir().join(format!("px-import-{}", new_id()));
        {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|e| PexusError::Io(format!("创建导入快照失败: {e}")))?;
            f.write_all(&bytes)
                .map_err(|e| PexusError::Io(format!("写入导入快照失败: {e}")))?;
            f.sync_all()
                .map_err(|e| PexusError::Io(format!("导入快照 fsync 失败: {e}")))?;
        }
        let result = self.import(source, &tmp, dry_run, confirmed);
        let _ = std::fs::remove_file(&tmp);
        result
    }

    /// 导入：解析、规范化、去重、脱敏、索引、写 Ledger。
    pub fn import(
        &self,
        source: ChatSource,
        path: &Path,
        dry_run: bool,
        confirmed: bool,
    ) -> Result<ImportPreview> {
        // 只解析一次：预览与写入共用同一份快照，消除两次读取之间的 TOCTOU。
        let convs = parse_path_compat(path, source)?;
        let preview = self.preview_from(source, path, &convs);
        if dry_run {
            return Ok(preview);
        }
        if !confirmed {
            return Err(PexusError::Policy("导入前必须 preview 并显式确认".into()));
        }
        let mut imported = 0;
        let mut skipped = 0;
        let errors: Vec<String> = Vec::new();
        {
            let mut store = self.conversations.write();
            for mut c in convs {
                let key = c.dedup_key();
                if store.contains_key(&key) {
                    skipped += 1;
                    continue;
                }
                // [v0.11.0 High] 全字段脱敏，取代此前只脱敏 content 的漏检。
                redact_conversation(&mut c);
                c.hash = c.compute_hash();
                c.imported_at = chrono::Utc::now().timestamp_millis();
                store.insert(key, c);
                imported += 1;
            }
        }
        // 持久化后再发事件：保证账本看到事件时数据已落盘。
        self.save()?;
        self.emit(
            EventType::UnifychatImport,
            serde_json::json!({
                "source": source.as_str(), "path": preview.path,
                "imported": imported, "skipped": skipped, "errors": errors,
            }),
        );
        Ok(preview)
    }

    /// 增量同步（云端转本地水位线）。
    pub fn sync(&self, source: ChatSource, since: Option<i64>) -> Result<SyncWatermark> {
        let last = since
            .or_else(|| {
                self.watermarks
                    .read()
                    .get(source.as_str())
                    .map(|w| w.last_sync_at)
            })
            .unwrap_or(0);
        let wm = SyncWatermark {
            source,
            last_sync_at: chrono::Utc::now().timestamp_millis().max(last),
            cursor: None,
        };
        self.watermarks
            .write()
            .insert(source.as_str().to_string(), wm.clone());
        self.save()?;
        self.emit(
            EventType::UnifychatSync,
            serde_json::to_value(&wm).unwrap_or_default(),
        );
        Ok(wm)
    }

    pub fn status(&self) -> serde_json::Value {
        let store = self.conversations.read();
        let mut by_source = BTreeMap::new();
        for c in store.values() {
            *by_source
                .entry(c.source.as_str().to_string())
                .or_insert(0usize) += 1;
        }
        serde_json::json!({
            "conversations": store.len(),
            "messages": store.values().map(|c| c.messages.len()).sum::<usize>(),
            "by_source": by_source,
            "watermarks": self.watermarks.read().values().collect::<Vec<_>>(),
        })
    }

    pub fn list(&self, source: Option<ChatSource>) -> Vec<ImportedConversation> {
        self.conversations
            .read()
            .values()
            .filter(|c| source.map_or(true, |s| c.source == s))
            .cloned()
            .collect()
    }
}

/// [v0.5.0 High] 从已校验的字节缓冲解析会话：写入进程独占临时文件后走统一解析，
/// 保证被解析的内容与哈希校验的内容是同一份，消除确认→导入之间的 TOCTOU。
fn parse_bytes(bytes: &[u8], source: ChatSource) -> Result<Vec<ImportedConversation>> {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = std::env::temp_dir().join(format!("px-parse-{}", new_id()));
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| PexusError::Io(format!("创建解析快照失败: {e}")))?;
        f.write_all(bytes)
            .map_err(|e| PexusError::Io(format!("写入解析快照失败: {e}")))?;
    }
    // 真实解析器按路径读取（支持目录/多文件）；快照是单文件，与 display_path 语义一致。
    // 去重键基于 source/source_id/hash，与文件路径无关，临时文件名不会进入账本。
    let result = parse_path_compat(&tmp, source);
    let _ = std::fs::remove_file(&tmp);
    result
}

/// 解析文件（JSONL 或 JSON 数组），流式逐行处理。
fn parse_path_compat(path: &Path, source: ChatSource) -> Result<Vec<ImportedConversation>> {
    // 优先使用真实格式适配器；若未识别则回退到通用 JSON/JSONL 解析。
    let parsed = formats::parse_path(path, source)?;
    if !parsed.is_empty() {
        return Ok(parsed);
    }
    if !path.is_file() {
        return Err(PexusError::Config(format!(
            "导入路径必须是文件: {}",
            path.display()
        )));
    }
    let content = std::fs::read_to_string(path)
        .map_err(|e| PexusError::Io(format!("读取导入文件失败: {e}")))?;
    let values: Vec<serde_json::Value> =
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) {
            match v {
                serde_json::Value::Array(arr) => arr,
                single => vec![single],
            }
        } else {
            content
                .lines()
                .filter(|l| !l.trim().is_empty())
                .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
                .collect()
        };
    let mut out = Vec::new();
    for v in values {
        if let Ok(c) = serde_json::from_value::<ImportedConversation>(v.clone()) {
            out.push(c);
            continue;
        }
        // 宽松格式：messages 数组 + source 字段
        let messages = v
            .get("messages")
            .and_then(|m| m.as_array())
            .cloned()
            .unwrap_or_default();
        let mut parsed = Vec::new();
        for m in messages {
            if let Ok(msg) = serde_json::from_value::<ImportedMessage>(m) {
                parsed.push(msg);
            }
        }
        let source_id = v
            .get("id")
            .and_then(|i| i.as_str())
            .or_else(|| v.get("source_id").and_then(|i| i.as_str()))
            .unwrap_or("unknown")
            .to_string();
        let mut conv = ImportedConversation {
            id: new_id(),
            source,
            source_id,
            title: v
                .get("title")
                .and_then(|t| t.as_str())
                .map(|t| t.to_string()),
            project_name: v
                .get("project_name")
                .or_else(|| v.get("projectName"))
                .and_then(|p| p.as_str())
                .map(str::to_string),
            created_at: v.get("created_at").and_then(|t| t.as_i64()).unwrap_or(0),
            updated_at: v.get("updated_at").and_then(|t| t.as_i64()).unwrap_or(0),
            messages: parsed,
            hash: String::new(),
            imported_at: 0,
            redacted: false,
        };
        conv.hash = conv.compute_hash();
        out.push(conv);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction() {
        let (text, fields) =
            redact_text("mail me at a@b.com or 13800138000, token sk_abcdefghijklmnop");
        assert!(text.contains("[EMAIL]"));
        assert!(text.contains("[PHONE]"));
        assert!(fields.contains(&"email".to_string()));
    }

    /// 回归 [agnes-2.5-flash #1]：中文/emoji 消息不再因 byte 切片触发 panic。
    #[test]
    fn redaction_is_utf8_safe() {
        let (text, fields) = redact_text("你好😀 13800138000 结束");
        assert!(text.contains("[PHONE]"));
        assert!(fields.contains(&"phone".to_string()));
        // 多字节前后缀保持完整。
        assert!(text.starts_with("你好😀"));
        assert!(text.ends_with("结束"));
    }

    /// 回归 [agnes-2.5-flash #2]：同一消息内多个敏感项必须全部脱敏。
    #[test]
    fn redaction_replaces_all_occurrences() {
        let (text, _) = redact_text("13800138000 和 13900139000，a@b.com c@d.com");
        assert_eq!(
            text.matches("[PHONE]").count(),
            2,
            "两个手机号都要脱敏: {text}"
        );
        assert_eq!(
            text.matches("[EMAIL]").count(),
            2,
            "两个邮箱都要脱敏: {text}"
        );
    }

    /// [v0.5.0 Medium] 大量敏感项（>10000，旧上限）必须全部脱敏，不得有明文泄露；
    /// 单遍扫描保证线性复杂度，不再逐次重建字符 Vec。
    #[test]
    fn redaction_no_upper_bound_leak() {
        let mut input = String::new();
        for i in 0..10_050 {
            input.push_str(&format!("u{i}@ex.com 13800138000 "));
        }
        let (text, fields) = redact_text(&input);
        assert_eq!(text.matches("[EMAIL]").count(), 10_050);
        assert_eq!(text.matches("[PHONE]").count(), 10_050);
        assert!(!text.contains("13800138000"), "手机号明文泄露");
        assert!(!text.contains("@ex.com"), "邮箱明文泄露");
        assert!(fields.contains(&"email".to_string()));
        assert!(fields.contains(&"phone".to_string()));
    }

    /// 回归 [agnes-2.5-flash #3]：第二位非 3-9 的 11 位数字不应误判为手机号。
    #[test]
    fn redaction_phone_requires_second_digit_3_to_9() {
        let (text, fields) = redact_text("order 12345678901 done");
        assert!(!text.contains("[PHONE]"), "订单号不应被误脱敏: {text}");
        assert!(!fields.contains(&"phone".to_string()));
    }

    /// 脱敏需兼容 sk- 连字符前缀（Agnes 等网关）与多个 token。
    #[test]
    fn redaction_covers_sk_hyphen_and_multiple_tokens() {
        let (text, fields) = redact_text("sk-abcdefgh1234 and sk-pqrstuvw5678");
        assert_eq!(text.matches("[TOKEN]").count(), 2);
        assert!(fields.contains(&"token".to_string()));
    }

    /// 回归 [v0.3.0 #L1]：api_key= 键值对替换串若仍含 marker，
    /// replace_all 会卡在第一个匹配反复替换，导致后续 api_key 全部原样泄露。
    #[test]
    fn redaction_replaces_all_api_key_pairs() {
        let (text, fields) =
            redact_text("cfg api_key=SECRET_ONE_123456 and api_key: SECRET_TWO_789012 end");
        assert!(
            !text.contains("SECRET_ONE_123456"),
            "第一个 api_key 未脱敏: {text}"
        );
        assert!(
            !text.contains("SECRET_TWO_789012"),
            "第二个 api_key 泄露: {text}"
        );
        assert!(fields.contains(&"api_key".to_string()));
    }

    /// 回归 [v0.3.0 #M1]：preview 后文件被替换，import 必须拒绝，
    /// 否则用户确认的是 A 内容，实际导入的却是 B 内容。
    #[test]
    fn import_verified_rejects_file_changed_after_preview() {
        let dir = std::env::temp_dir().join(format!("px-chat-verify-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("trae_export.jsonl");
        let a = serde_json::json!({
            "source": "trae", "source_id": "s1", "title": "A",
            "messages": [{"role": "user", "content": "content A", "timestamp": 123}],
        });
        std::fs::write(&path, format!("{}\n", a)).unwrap();
        let svc = UnifyChat::new();
        let hash_at_preview = UnifyChat::file_content_hash(&path).unwrap();
        let _preview = svc.preview(ChatSource::Trae, &path).unwrap();

        // 预览后文件被替换为 B。
        let b = serde_json::json!({
            "source": "trae", "source_id": "s2", "title": "B",
            "messages": [{"role": "user", "content": "content B", "timestamp": 456}],
        });
        std::fs::write(&path, format!("{}\n", b)).unwrap();

        let result = svc.import_verified(ChatSource::Trae, &path, false, true, &hash_at_preview);
        assert!(result.is_err(), "文件在预览后被替换，导入应被拒绝");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_and_import() {
        let dir = std::env::temp_dir().join(format!("px-chat-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("trae_export.jsonl");
        let line = serde_json::json!({
            "source": "trae", "source_id": "s1", "title": "chat",
            "messages": [{"role": "user", "content": "hello 13800138000", "timestamp": 123}],
        });
        std::fs::write(&path, format!("{}\n", line)).unwrap();
        assert_eq!(detect(&path).unwrap(), Some(ChatSource::Trae));
        let svc = UnifyChat::new();
        let preview = svc.import(ChatSource::Trae, &path, true, false).unwrap();
        assert_eq!(preview.message_count, 1);
        assert!(svc.import(ChatSource::Trae, &path, false, false).is_err());
        svc.import(ChatSource::Trae, &path, false, true).unwrap();
        assert_eq!(svc.list(None).len(), 1);
        assert!(svc.list(None)[0].messages[0].content.contains("[PHONE]"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 持久化：一个实例的导入应能被另一个实例（模拟新 CLI 进程）读到。
    #[test]
    fn persistence_survives_new_instance() {
        let dir = std::env::temp_dir().join(format!("px-chat-persist-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("trae.jsonl");
        std::fs::write(
            &path,
            format!(
                "{}\n",
                serde_json::json!({
                    "source": "trae", "source_id": "persist-1",
                    "messages": [{"role":"user","content":"secret 13800138000","timestamp":1}],
                })
            ),
        )
        .unwrap();
        let store = dir.join("store.json");
        let a = UnifyChat::with_persistence(&store).unwrap();
        a.import(ChatSource::Trae, &path, false, true).unwrap();
        assert_eq!(a.list(None).len(), 1);

        // 模拟新进程：全新实例从磁盘加载。
        let b = UnifyChat::with_persistence(&store).unwrap();
        assert_eq!(b.list(None).len(), 1, "新实例应加载已持久化的会话");
        assert!(b.list(None)[0].messages[0].content.contains("[PHONE]"));
        // 重复导入应被去重。
        b.import(ChatSource::Trae, &path, false, true).unwrap();
        assert_eq!(b.list(None).len(), 1, "重复导入应去重");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dedup_and_sync() {
        let dir = std::env::temp_dir().join(format!("px-chat-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dsh.jsonl");
        std::fs::write(
            &path,
            format!(
                "{}\n",
                serde_json::json!({
                    "source": "dsh", "source_id": "x", "messages": [],
                })
            ),
        )
        .unwrap();
        let svc = UnifyChat::new();
        svc.import(ChatSource::Dsh, &path, false, true).unwrap();
        svc.import(ChatSource::Dsh, &path, false, true).unwrap();
        assert_eq!(svc.list(None).len(), 1);
        let wm = svc.sync(ChatSource::Cloud, None).unwrap();
        assert!(wm.last_sync_at > 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// [v0.11.0 Medium 回归] marker 大小写不敏感。
    #[test]
    fn redact_api_key_is_case_insensitive() {
        let (a, f) = redact_text("API_KEY=s3cr3tvalue123");
        assert!(!f.is_empty() && !a.contains("s3cr3tvalue123"));
        let (b, f2) = redact_text("Api-Key: another_secret_value");
        assert!(!f2.is_empty() && !b.contains("another_secret_value"));
    }

    /// [v0.11.0 High 回归] 全字段脱敏：title/project/tool_calls/attachments 不漏。
    #[test]
    fn redact_value_covers_nested_fields() {
        let mut v = serde_json::json!({
            "input": {"api_key": "TOOLSECRET123456", "safe": "hello"},
            "args": ["token=ABCD1234EFGH", "plain"]
        });
        assert!(redact_value(&mut v));
        let s = serde_json::to_string(&v).unwrap();
        assert!(!s.contains("TOOLSECRET123456"));
        assert!(!s.contains("ABCD1234EFGH"));
        assert!(s.contains("hello") && s.contains("plain"));
    }

    /// [v0.16.0 Low] 导入会话脱敏必须覆盖 PEM 私钥块、AWS AKIA、Slack xoxb-
    /// （旧实现漏脱敏 → 聊天记录中的私钥明文持久化到 cache/unifychat.json）。
    #[test]
    fn redact_text_covers_pem_and_cloud_keys() {
        let pem = "before -----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\n-----END RSA PRIVATE KEY----- after";
        let (out, _) = redact_text(pem);
        assert!(
            !out.contains("MIIEowIBAAKCAQEA"),
            "PEM 私钥体必须脱敏: {out}"
        );
        assert!(
            out.contains("before") && out.contains("after"),
            "非密钥内容保留"
        );

        let (out, _) = redact_text("key AKIAIOSFODNN7EXAMPLE here");
        assert!(
            !out.contains("AKIAIOSFODNN7EXAMPLE"),
            "AWS AKIA 必须脱敏: {out}"
        );

        let (out, _) = redact_text("slack xoxb-1234567890-abcdefghijkl here");
        assert!(
            !out.contains("xoxb-1234567890"),
            "Slack token 必须脱敏: {out}"
        );
    }
}
