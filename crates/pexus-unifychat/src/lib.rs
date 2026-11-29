//! # pexus-unifychat
//!
//! 聊天记录导入与云端转本地（§15）。Edge 模块，对接 unifychat 仓库。
//! 导入数据不进入实时因果链，但作为历史节点被回放引用。

pub mod formats;

use std::collections::{BTreeMap, BTreeSet};
use std::io::BufRead;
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
    let mut out = input.to_string();
    let mut found = Vec::new();

    // 邮箱：循环替换所有匹配。
    if replace_all(&mut out, find_email, "[EMAIL]") {
        found.push("email".to_string());
    }
    // 手机号：1[3-9]\d{9}。
    if replace_all(&mut out, |s| find_phone(s), "[PHONE]") {
        found.push("phone".to_string());
    }
    // 身份证：\d{17}[\dXx]。
    if replace_all(&mut out, |s| find_id_card(s), "[ID]") {
        found.push("id_card".to_string());
    }
    // 银行卡：\d{16,19}。
    if replace_all(&mut out, |s| find_bank_card(s), "[BANK]") {
        found.push("bank_card".to_string());
    }
    // token：兼容 sk_/sk- 等前缀（Agnes 等网关用连字符）。
    if replace_all(&mut out, |s| find_token(s), "[TOKEN]") {
        found.push("token".to_string());
    }
    // api_key=... 键值对。
    // [v0.3.0 #L1] 替换串不得包含 find_api_key 的 marker（api_key= / api_key: 等），
    // 否则 replace_all 会反复命中自己刚写入的替换串，空转 10000 次且后续匹配全部泄露。
    if replace_all(&mut out, find_api_key, "[REDACTED_KEY]") {
        found.push("api_key".to_string());
    }
    (out, found)
}

type Finder = fn(&str) -> Option<(usize, usize)>;

/// 反复调用 finder 替换全部匹配，直到无匹配或达到安全上限（防恶意输入导致死循环）。
fn replace_all(out: &mut String, finder: Finder, replacement: &str) -> bool {
    let mut hit = false;
    for _ in 0..10_000 {
        match finder(out) {
            Some((start, end)) => {
                debug_assert!(out.is_char_boundary(start) && out.is_char_boundary(end));
                out.replace_range(start..end, replacement);
                hit = true;
            }
            None => break,
        }
    }
    hit
}

/// 手机号：1 开头，第二位 3-9，其余 9 位数字，共 11 位（char 边界安全）。
fn find_phone(s: &str) -> Option<(usize, usize)> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    for w in chars.windows(11) {
        if w[0].1 == '1'
            && matches!(w[1].1, '3'..='9')
            && w[2..].iter().all(|(_, c)| c.is_ascii_digit())
        {
            return Some((w[0].0, w[10].0 + w[10].1.len_utf8()));
        }
    }
    None
}

/// 身份证：17 位数字 + 末位数字/X/x，共 18 位。
fn find_id_card(s: &str) -> Option<(usize, usize)> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    for w in chars.windows(18) {
        if w[..17].iter().all(|(_, c)| c.is_ascii_digit())
            && matches!(w[17].1, '0'..='9' | 'X' | 'x')
        {
            return Some((w[0].0, w[17].0 + w[17].1.len_utf8()));
        }
    }
    None
}

/// 银行卡：连续 16-19 位数字（优先最长匹配）。
fn find_bank_card(s: &str) -> Option<(usize, usize)> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    for len in [19usize, 18, 17, 16] {
        for w in chars.windows(len) {
            if w.iter().all(|(_, c)| c.is_ascii_digit()) {
                return Some((w[0].0, w[len - 1].0 + w[len - 1].1.len_utf8()));
            }
        }
    }
    None
}

/// token：sk_/sk-/pk_/ghp_/gho_/github_pat_ 前缀 + 至少 8 位凭据字符。
fn find_token(s: &str) -> Option<(usize, usize)> {
    for prefix in ["sk_", "sk-", "pk_", "ghp_", "gho_", "github_pat_"] {
        if let Some(pos) = s.find(prefix) {
            let rest = &s[pos + prefix.len()..];
            let take = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .map(char::len_utf8)
                .sum::<usize>();
            if take >= 8 {
                return Some((pos, pos + prefix.len() + take));
            }
        }
    }
    None
}

/// api_key[:=] value 键值对。
fn find_api_key(s: &str) -> Option<(usize, usize)> {
    for marker in ["api_key=", "api_key:", "api-key=", "api-key:"] {
        if let Some(pos) = s.find(marker) {
            let start = pos;
            let after = pos + marker.len();
            let rest = &s[after..];
            let skip = rest
                .chars()
                .take_while(|c| c.is_whitespace())
                .map(char::len_utf8)
                .sum::<usize>();
            let value_start = after + skip;
            let take = s[value_start..]
                .chars()
                .take_while(|c| !c.is_whitespace())
                .map(char::len_utf8)
                .sum::<usize>();
            if take > 0 {
                return Some((start, value_start + take));
            }
        }
    }
    None
}

fn find_email(s: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'@' {
            let mut start = i;
            while start > 0
                && (bytes[start - 1].is_ascii_alphanumeric()
                    || b"._%+-".contains(&bytes[start - 1]))
            {
                start -= 1;
            }
            let mut end = i + 1;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || b".-".contains(&bytes[end]))
            {
                end += 1;
            }
            if end > i + 3 {
                return Some((start, end));
            }
        }
    }
    None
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
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &text)
            .map_err(|e| PexusError::Io(format!("写入 UnifyChat 存储失败: {e}")))?;
        std::fs::rename(&tmp, path)
            .map_err(|e| PexusError::Io(format!("提交 UnifyChat 存储失败: {e}")))?;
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
        let actual = Self::file_content_hash(path)?;
        if actual != expected_hash {
            return Err(PexusError::Policy(format!(
                "文件在预览后已被修改（预览哈希 {expected_hash}，当前 {actual}），请重新预览确认"
            )));
        }
        self.import(source, path, dry_run, confirmed)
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
                for m in &mut c.messages {
                    let (redacted, fields) = redact_text(&m.content);
                    m.content = redacted;
                    if !fields.is_empty() {
                        c.redacted = true;
                    }
                }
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
}
