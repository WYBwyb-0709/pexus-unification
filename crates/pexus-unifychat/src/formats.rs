//! 真实导出格式适配器（§15）。
//!
//! 设计基线列出六类来源：DSH / WorkBuddy / CodeBuddy / Trae / OpenCode / Cloud。
//! 各来源的字段命名不同，本模块把它们规范化为 `ImportedConversation`，
//! 再交给 `UnifyChat` 做去重、脱敏与索引。
//!
//! 每个适配器都是数据驱动的字段映射，不使用正则依赖；支持单文件、JSON 数组、
//! JSONL 以及目录递归（常见导出包形态）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use pexus_types::external::{ChatSource, ImportedConversation, ImportedMessage};
use pexus_types::{new_id, PexusError, Result};
use serde_json::Value;

/// 单一导出格式的解析器。
pub trait FormatAdapter: Send + Sync {
    fn source(&self) -> ChatSource;
    fn name(&self) -> &'static str;
    /// 内容探测权重：命中返回 1..=100，未命中返回 0。
    fn detect_hint(&self, value: &Value, path: &Path) -> u8;
    fn normalize(&self, value: &Value) -> Vec<ImportedConversation>;
}

/// DSH 会话日志：`{role, content, time}` 逐行，或 `{sessions:[...]}` 导出包。
pub struct DshAdapter;
/// WorkBuddy 导出包：`{conversations:[{messages:[...]}]}`。
pub struct WorkbuddyAdapter;
/// CodeBuddy 导出包：与 WorkBuddy 类似，时间戳字段为 `createdAt`。
pub struct CodebuddyAdapter;
/// Trae 导出：`{id,title,messages:[{role,content,timestamp}]}` 或逐行消息。
pub struct TraeAdapter;
/// OpenCode 会话：`{role, parts:[{type:"text",text:...}], time:{created}}`。
pub struct OpencodeAdapter;
/// UnifyChat 云端导出：`{conversations:[...]}` 或统一 schema。
pub struct CloudAdapter;

impl FormatAdapter for DshAdapter {
    fn source(&self) -> ChatSource {
        ChatSource::Dsh
    }
    fn name(&self) -> &'static str {
        "dsh-session-log"
    }
    fn detect_hint(&self, v: &Value, path: &Path) -> u8 {
        let name = path.to_string_lossy().to_ascii_lowercase();
        let mut score = if name.contains("dsh") || name.contains("session") {
            30
        } else {
            0
        };
        if v.get("sessions").is_some() || v.get("events").is_some() {
            score += 40;
        }
        if v.get("role").is_some() && v.get("content").is_some() && v.get("time").is_some() {
            score += 30;
        }
        score
    }
    fn normalize(&self, v: &Value) -> Vec<ImportedConversation> {
        generic_normalize(v, ChatSource::Dsh, &["sessions", "conversations", "events"])
    }
}

impl FormatAdapter for WorkbuddyAdapter {
    fn source(&self) -> ChatSource {
        ChatSource::Workbuddy
    }
    fn name(&self) -> &'static str {
        "workbuddy-export"
    }
    fn detect_hint(&self, v: &Value, path: &Path) -> u8 {
        let name = path.to_string_lossy().to_ascii_lowercase();
        let mut score = if name.contains("workbuddy") { 40 } else { 0 };
        if v.get("conversations").is_some() || v.get("workspace").is_some() {
            score += 40;
        }
        if v.get("agent_id").is_some() || v.get("agentId").is_some() {
            score += 20;
        }
        score
    }
    fn normalize(&self, v: &Value) -> Vec<ImportedConversation> {
        generic_normalize(
            v,
            ChatSource::Workbuddy,
            &["conversations", "chats", "sessions"],
        )
    }
}

impl FormatAdapter for CodebuddyAdapter {
    fn source(&self) -> ChatSource {
        ChatSource::Codebuddy
    }
    fn name(&self) -> &'static str {
        "codebuddy-export"
    }
    fn detect_hint(&self, v: &Value, path: &Path) -> u8 {
        let name = path.to_string_lossy().to_ascii_lowercase();
        let mut score = if name.contains("codebuddy") { 60 } else { 0 };
        if v.get("createdAt").is_some() || deep_has_key(v, "createdAt") {
            score += 20;
        }
        if v.get("messages").is_some() || deep_has_key(v, "messages") {
            score += 10;
        }
        if v.get("conversationId").is_some()
            || v.get("sessionId").is_some()
            || deep_has_key(v, "conversationId")
        {
            score += 30;
        }
        score
    }
    fn normalize(&self, v: &Value) -> Vec<ImportedConversation> {
        generic_normalize(
            v,
            ChatSource::Codebuddy,
            &["conversations", "sessions", "messages"],
        )
    }
}

impl FormatAdapter for TraeAdapter {
    fn source(&self) -> ChatSource {
        ChatSource::Trae
    }
    fn name(&self) -> &'static str {
        "trae-export"
    }
    fn detect_hint(&self, v: &Value, path: &Path) -> u8 {
        let name = path.to_string_lossy().to_ascii_lowercase();
        let mut score = if name.contains("trae") { 40 } else { 0 };
        if v.get("messages").is_some() && v.get("title").is_some() {
            score += 40;
        }
        if v.get("source").and_then(|s| s.as_str()) == Some("trae") {
            score += 20;
        }
        score
    }
    fn normalize(&self, v: &Value) -> Vec<ImportedConversation> {
        generic_normalize(v, ChatSource::Trae, &["conversations", "chats", "messages"])
    }
}

impl FormatAdapter for OpencodeAdapter {
    fn source(&self) -> ChatSource {
        ChatSource::Opencode
    }
    fn name(&self) -> &'static str {
        "opencode-session"
    }
    fn detect_hint(&self, v: &Value, path: &Path) -> u8 {
        let name = path.to_string_lossy().to_ascii_lowercase();
        let mut score = if name.contains("opencode") || name.contains("session") {
            30
        } else {
            0
        };
        if v.get("parts").is_some() || v.get("time").is_some() {
            score += 40;
        }
        if v.get("role")
            .and_then(|r| r.as_str())
            .map_or(false, |r| matches!(r, "user" | "assistant" | "tool"))
        {
            score += 30;
        }
        score
    }
    fn normalize(&self, v: &Value) -> Vec<ImportedConversation> {
        generic_normalize(v, ChatSource::Opencode, &["sessions", "messages"])
    }
}

impl FormatAdapter for CloudAdapter {
    fn source(&self) -> ChatSource {
        ChatSource::Cloud
    }
    fn name(&self) -> &'static str {
        "unifychat-cloud"
    }
    fn detect_hint(&self, v: &Value, path: &Path) -> u8 {
        let name = path.to_string_lossy().to_ascii_lowercase();
        let mut score = if name.contains("unifychat") || name.contains("cloud") {
            30
        } else {
            0
        };
        if v.get("conversations").is_some() && v.get("schema_version").is_some() {
            score += 50;
        }
        if v.get("source").and_then(|s| s.as_str()).map_or(false, |s| {
            matches!(
                s,
                "cloud" | "dsh" | "workbuddy" | "codebuddy" | "trae" | "opencode"
            )
        }) {
            score += 20;
        }
        score
    }
    fn normalize(&self, v: &Value) -> Vec<ImportedConversation> {
        generic_normalize(v, ChatSource::Cloud, &["conversations", "data", "items"])
    }
}

fn deep_has_key(v: &Value, key: &str) -> bool {
    match v {
        Value::Object(map) => {
            map.contains_key(key) || map.values().any(|child| deep_has_key(child, key))
        }
        Value::Array(arr) => arr.iter().any(|child| deep_has_key(child, key)),
        _ => false,
    }
}

/// 全部内置适配器。
pub fn all_adapters() -> Vec<Box<dyn FormatAdapter>> {
    vec![
        Box::new(DshAdapter),
        Box::new(WorkbuddyAdapter),
        Box::new(CodebuddyAdapter),
        Box::new(TraeAdapter),
        Box::new(OpencodeAdapter),
        Box::new(CloudAdapter),
    ]
}

/// 按内容特征探测来源：读取前若干行 JSON，取加权分最高者。
pub fn detect_by_content(path: &Path) -> Result<Option<(ChatSource, String)>> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| PexusError::Io(format!("读取探测文件失败: {e}")))?;
    let mut samples: Vec<Value> = Vec::new();
    if let Ok(v) = serde_json::from_str::<Value>(&content) {
        match v {
            Value::Array(arr) => samples.extend(arr.into_iter().take(5)),
            single => samples.push(single),
        }
    } else {
        for line in content.lines().take(5) {
            if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                samples.push(v);
            }
        }
    }
    let mut best: Option<(u8, ChatSource, String)> = None;
    for adapter in all_adapters() {
        let mut score = 0u8;
        for v in &samples {
            score = score.max(adapter.detect_hint(v, path));
        }
        if score > 0 && best.as_ref().map_or(true, |(s, _, _)| score > *s) {
            best = Some((score, adapter.source(), adapter.name().to_string()));
        }
    }
    Ok(best.map(|(_, source, name)| (source, name)))
}

/// 解析路径：文件（JSON/JSONL）或目录（递归收集 .json/.jsonl/.ndjson）。
pub fn parse_path(path: &Path, source: ChatSource) -> Result<Vec<ImportedConversation>> {
    let files = if path.is_dir() {
        collect_files(path)?
    } else if path.is_file() {
        vec![path.to_path_buf()]
    } else {
        return Err(PexusError::NotFound(format!(
            "路径不存在: {}",
            path.display()
        )));
    };
    let adapter = all_adapters()
        .into_iter()
        .find(|a| a.source() == source)
        .ok_or_else(|| PexusError::Config("无对应来源适配器".into()))?;
    let mut out = Vec::new();
    for file in files {
        let content = std::fs::read_to_string(&file)
            .map_err(|e| PexusError::Io(format!("读取 {} 失败: {e}", file.display())))?;
        let values = json_values(&content)?;
        for v in values {
            out.extend(adapter.normalize(&v));
        }
    }
    Ok(out)
}

fn collect_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries = std::fs::read_dir(&current)
            .map_err(|e| PexusError::Io(format!("列出目录失败: {e}")))?;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if matches!(
                p.extension().and_then(|e| e.to_str()),
                Some("json" | "jsonl" | "ndjson" | "txt")
            ) {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

fn json_values(content: &str) -> Result<Vec<Value>> {
    if let Ok(v) = serde_json::from_str::<Value>(content) {
        return Ok(match v {
            Value::Array(arr) => arr,
            single => vec![single],
        });
    }
    Ok(content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect())
}

// ---------- 字段规范化 ----------

/// 通用规范化：兼容各来源的消息数组位置与字段命名。
fn generic_normalize(
    v: &Value,
    source: ChatSource,
    containers: &[&str],
) -> Vec<ImportedConversation> {
    // 顶层已经是会话数组
    if let Some(arr) = v.as_array() {
        return arr
            .iter()
            .flat_map(|item| generic_normalize(item, source, containers))
            .collect();
    }
    // 容器字段是会话数组（WorkBuddy/CodeBuddy/Cloud 导出包）
    for key in containers {
        if let Some(arr) = v.get(key).and_then(|x| x.as_array()) {
            if arr.first().map_or(false, |x| x.get("messages").is_some()) {
                return arr
                    .iter()
                    .filter_map(|item| conversation_from_value(item, source, containers))
                    .collect();
            }
        }
    }
    // 顶层已经是会话对象
    if let Some(conv) = conversation_from_value(v, source, containers) {
        return vec![conv];
    }
    // 顶层是消息流：按 conversation_id 分组
    if let Some(arr) = v.get("messages").and_then(|m| m.as_array()) {
        return group_messages(arr, v, source);
    }
    Vec::new()
}

fn conversation_from_value(
    v: &Value,
    source: ChatSource,
    containers: &[&str],
) -> Option<ImportedConversation> {
    let mut container = v;
    let mut found = false;
    for key in containers {
        if let Some(arr) = v.get(key).and_then(|x| x.as_array()) {
            // 会话数组：递归取第一个元素作为模板，其余由上层处理
            if arr.first().map_or(false, |x| x.get("messages").is_some()) {
                return None;
            }
            found = true;
            break;
        }
    }
    if !found {
        // 单会话对象需含 messages
        if v.get("messages").and_then(|m| m.as_array()).is_none() {
            return None;
        }
    }
    let _ = &mut container;
    let messages = messages_from(v);
    let source_id = first_str(
        v,
        &[
            "source_id",
            "id",
            "session_id",
            "conversationId",
            "sessionId",
        ],
    )
    .unwrap_or("")
    .to_string();
    let source_id = if source_id.is_empty() {
        new_id()
    } else {
        source_id
    };
    let created = timestamp(v, &["created_at", "createdAt", "time", "timestamp"]);
    let updated = timestamp(v, &["updated_at", "updatedAt", "time", "timestamp"]);
    let mut conv = ImportedConversation {
        id: new_id(),
        source,
        source_id,
        title: first_str(v, &["title", "name", "subject"]).map(str::to_string),
        created_at: created.unwrap_or(0),
        updated_at: updated.unwrap_or(0),
        messages,
        hash: String::new(),
        imported_at: 0,
        redacted: false,
    };
    conv.hash = conv.compute_hash();
    Some(conv)
}

fn group_messages(arr: &[Value], root: &Value, source: ChatSource) -> Vec<ImportedConversation> {
    let mut groups: BTreeMap<String, Vec<ImportedMessage>> = BTreeMap::new();
    for m in arr {
        let key = first_str(
            m,
            &[
                "conversation_id",
                "conversationId",
                "session_id",
                "sessionId",
            ],
        )
        .or_else(|| first_str(root, &["id", "source_id"]))
        .unwrap_or("default")
        .to_string();
        groups.entry(key).or_default().push(message_from(m));
    }
    groups
        .into_iter()
        .map(|(source_id, messages)| {
            let mut conv = ImportedConversation {
                id: new_id(),
                source,
                source_id,
                title: first_str(root, &["title", "name"]).map(str::to_string),
                created_at: timestamp(root, &["created_at", "createdAt", "time"]).unwrap_or(0),
                updated_at: timestamp(root, &["updated_at", "updatedAt", "time"]).unwrap_or(0),
                messages,
                hash: String::new(),
                imported_at: 0,
                redacted: false,
            };
            conv.hash = conv.compute_hash();
            conv
        })
        .collect()
}

fn messages_from(v: &Value) -> Vec<ImportedMessage> {
    v.get("messages")
        .or_else(|| v.get("history"))
        .or_else(|| v.get("records"))
        .or_else(|| v.get("events"))
        .and_then(|m| m.as_array())
        .map(|arr| arr.iter().map(message_from).collect())
        .unwrap_or_default()
}

fn message_from(v: &Value) -> ImportedMessage {
    let role = normalize_role(
        first_str(v, &["role", "type", "author", "from"])
            .or_else(|| {
                v.get("message")
                    .and_then(|m| m.get("role"))
                    .and_then(|r| r.as_str())
            })
            .unwrap_or("user"),
    );
    let content = extract_content(v);
    let timestamp = timestamp(v, &["timestamp", "created_at", "createdAt", "time", "ts"])
        .or_else(|| {
            v.get("time")
                .and_then(|t| t.get("created"))
                .and_then(|x| timestamp(x, &["", "timestamp"]))
        })
        .unwrap_or(0);
    let tool_calls = v
        .get("tool_calls")
        .or_else(|| v.get("toolCalls"))
        .and_then(|x| x.as_array())
        .cloned();
    let attachments = v.get("attachments").and_then(|a| a.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|a| {
                Some(pexus_types::external::Attachment {
                    name: first_str(a, &["name", "filename", "title"])?.to_string(),
                    ref_: first_str(a, &["ref", "url", "path", "uri"])
                        .unwrap_or("")
                        .to_string(),
                })
            })
            .collect()
    });
    ImportedMessage {
        role,
        content,
        timestamp,
        tool_calls,
        attachments,
    }
}

fn normalize_role(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "user" | "human" | "u" | "input" => "user",
        "assistant" | "ai" | "model" | "bot" | "a" => "assistant",
        "tool" | "function" | "tool_result" => "tool",
        "system" | "sys" => "system",
        _ => "user",
    }
    .to_string()
}

/// 从多种内容形态中抽取文本：字符串、内容块数组、OpenCode parts、对象 text 字段。
fn extract_content(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    if let Some(s) = v.get("content").and_then(|c| c.as_str()) {
        return s.to_string();
    }
    if let Some(s) = v.get("text").and_then(|c| c.as_str()) {
        return s.to_string();
    }
    for key in ["content", "parts", "blocks"] {
        if let Some(arr) = v.get(key).and_then(|a| a.as_array()) {
            let mut out = String::new();
            for block in arr {
                if let Some(s) = block.as_str() {
                    out.push_str(s);
                    continue;
                }
                let kind = first_str(block, &["type", "kind"]).unwrap_or("text");
                if matches!(kind, "text" | "input_text" | "output_text" | "tool_result") {
                    if let Some(s) = block
                        .get("text")
                        .or_else(|| block.get("content"))
                        .and_then(|x| x.as_str())
                    {
                        out.push_str(s);
                    }
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
    }
    if let Some(s) = v.get("message").and_then(|m| m.as_str()) {
        return s.to_string();
    }
    String::new()
}

fn first_str<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if key.is_empty() {
            if let Some(s) = v.as_str() {
                return Some(s);
            }
            continue;
        }
        if let Some(s) = v.get(*key).and_then(|x| x.as_str()) {
            return Some(s);
        }
    }
    None
}

fn timestamp(v: &Value, keys: &[&str]) -> Option<i64> {
    for key in keys {
        let value = if key.is_empty() { Some(v) } else { v.get(*key) };
        if let Some(value) = value {
            if let Some(n) = value.as_i64() {
                return Some(normalize_epoch(n));
            }
            if let Some(n) = value.as_u64() {
                return Some(normalize_epoch(n as i64));
            }
            if let Some(f) = value.as_f64() {
                return Some(normalize_epoch(f as i64));
            }
            if let Some(s) = value.as_str() {
                if let Ok(n) = s.parse::<i64>() {
                    return Some(normalize_epoch(n));
                }
                if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
                    return Some(dt.timestamp_millis());
                }
            }
        }
    }
    None
}

/// 秒级时间戳补齐为毫秒；已经是毫秒的保持不变。
fn normalize_epoch(n: i64) -> i64 {
    if n.abs() < 100_000_000_000 {
        n * 1000
    } else {
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn dsh_session_log() {
        let dir = std::env::temp_dir().join(format!("px-format-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("dsh_session.jsonl");
        write(
            &p,
            concat!(
                "{\"source\":\"dsh\",\"source_id\":\"d1\",\"messages\":[",
                "{\"role\":\"user\",\"content\":\"hi\",\"time\":1700000000},",
                "{\"role\":\"assistant\",\"content\":\"hello\",\"time\":1700000001}]}\n",
            ),
        );
        let (src, _) = detect_by_content(&p).unwrap().unwrap();
        assert_eq!(src, ChatSource::Dsh);
        let convs = parse_path(&p, ChatSource::Dsh).unwrap();
        assert_eq!(convs.len(), 1);
        assert_eq!(convs[0].messages[0].role, "user");
        assert_eq!(convs[0].messages[1].content, "hello");
        assert!(convs[0].messages[0].timestamp >= 1_700_000_000_000);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn opencode_parts_and_directory() {
        let dir = std::env::temp_dir().join(format!("px-format-{}", new_id()));
        let nested = dir.join("sessions");
        std::fs::create_dir_all(&nested).unwrap();
        write(
            &nested.join("session-1.json"),
            r#"{"id":"oc-1","title":"OC","messages":[{"role":"user","parts":[{"type":"text","text":"prompt"}]},{"role":"assistant","parts":[{"type":"text","text":"reply"}]}]}"#,
        );
        let convs = parse_path(&dir, ChatSource::Opencode).unwrap();
        assert_eq!(convs.len(), 1);
        assert_eq!(convs[0].messages.len(), 2);
        assert_eq!(convs[0].messages[0].content, "prompt");
        assert_eq!(convs[0].messages[1].role, "assistant");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn all_sources_normalize() {
        let dir = std::env::temp_dir().join(format!("px-format-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cases = [
            (
                "workbuddy_export.json",
                "workbuddy",
                r#"{"conversations":[{"id":"w1","messages":[{"role":"user","content":"a"}]}]}"#,
            ),
            (
                "codebuddy_export.json",
                "codebuddy",
                r#"{"conversations":[{"conversationId":"c1","messages":[{"role":"assistant","content":"b"}]}]}"#,
            ),
            (
                "trae_export.json",
                "trae",
                r#"{"id":"t1","title":"T","messages":[{"role":"user","content":"c"}]}"#,
            ),
            (
                "unifychat_cloud.json",
                "cloud",
                r#"{"schema_version":1,"conversations":[{"id":"u1","messages":[{"role":"user","content":"d"}]}]}"#,
            ),
        ];
        for (file, name, content) in cases {
            let p = dir.join(file);
            write(&p, content);
            let (src, _) = detect_by_content(&p).unwrap().unwrap();
            assert_eq!(src.as_str(), name, "detect failed for {file}");
            let convs = parse_path(&p, src).unwrap();
            assert!(!convs.is_empty(), "parse failed for {file}");
            assert!(!convs[0].messages.is_empty(), "no messages for {file}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn role_variants_and_attachments() {
        let v = serde_json::json!({
            "messages": [
                {"author":"human","text":"q"},
                {"author":"ai","text":"a"},
                {"role":"tool","content":[{"type":"tool_result","text":"done"}],
                 "attachments":[{"name":"f","url":"file:///x"}]}
            ]
        });
        let msgs = messages_from(&v);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[1].role, "assistant");
        assert_eq!(msgs[2].content, "done");
        assert_eq!(msgs[2].attachments.as_ref().unwrap()[0].name, "f");
    }
}
