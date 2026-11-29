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
        // 公开 UnifyChat 的 DSH v4 事件流：type=session / user/message / assistant/message。
        if matches!(
            v.get("type").and_then(|t| t.as_str()),
            Some(
                "session"
                    | "session/title"
                    | "user/message"
                    | "assistant/message"
                    | "prompt"
                    | "response"
                    | "tool"
            )
        ) {
            score += 50;
        }
        if v.get("data").and_then(|d| d.get("content")).is_some() || v.get("cwd").is_some() {
            score += 20;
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
        // 公开 UnifyChat 的 CodeBuddy JSONL：summary 行 + 嵌套 message.content。
        if matches!(
            v.get("type").and_then(|t| t.as_str()),
            Some("summary" | "user" | "assistant")
        ) {
            score += 20;
        }
        if v.get("message").and_then(|m| m.get("content")).is_some() || v.get("timestamp").is_some()
        {
            score += 20;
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
        let mut file_out = Vec::new();
        for v in &values {
            file_out.extend(adapter.normalize(v));
        }
        // 真实 UnifyChat 数据多为逐行事件流（CodeBuddy JSONL / DSH v4），
        // 单条记录不足以构成会话；整文件聚合后才规范化。
        if file_out.is_empty() {
            file_out.extend(normalize_native_stream(&values, source, &file));
        }
        out.extend(file_out);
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
    // UnifyChat 真实数据中 content 本身常是内容块数组，而非带 content 字段的对象。
    if let Some(arr) = v.as_array() {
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
        return out;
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

// ---------- 公开 UnifyChat 的真实数据格式 ----------

/// 逐行事件流的整文件聚合：CodeBuddy/WorkBuddy JSONL 与 DSH v4 事件流都不是
/// 单条消息导出包，必须把同一个文件的所有事件合成一个会话。
fn normalize_native_stream(
    values: &[Value],
    source: ChatSource,
    path: &Path,
) -> Vec<ImportedConversation> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("native")
        .to_string();
    match source {
        ChatSource::Codebuddy | ChatSource::Workbuddy => codebuddy_stream(values, source, &stem),
        ChatSource::Dsh => dsh_stream(values, &stem),
        // OpenCode 旧版单文件 JSON 已由通用 parts 规范化覆盖。
        _ => Vec::new(),
    }
}

fn stream_conversation(
    source: ChatSource,
    source_id: &str,
    title: Option<String>,
    created: Option<i64>,
    updated: Option<i64>,
    messages: Vec<ImportedMessage>,
) -> Vec<ImportedConversation> {
    if messages.is_empty() {
        return Vec::new();
    }
    let first = messages.first().map(|m| m.timestamp);
    let last = messages.last().map(|m| m.timestamp);
    let mut conv = ImportedConversation {
        id: new_id(),
        source,
        source_id: source_id.to_string(),
        title,
        created_at: created.or(first).unwrap_or(0),
        updated_at: updated.or(last).unwrap_or(0),
        messages,
        hash: String::new(),
        imported_at: 0,
        redacted: false,
    };
    conv.hash = conv.compute_hash();
    vec![conv]
}

fn stream_message(role: &str, content: &Value, timestamp: Option<i64>) -> Option<ImportedMessage> {
    let text = extract_content(content);
    if text.trim().is_empty() {
        return None;
    }
    Some(ImportedMessage {
        role: normalize_role(role),
        content: text,
        timestamp: timestamp.unwrap_or(0),
        tool_calls: None,
        attachments: None,
    })
}

fn fallback_title(messages: &[ImportedMessage]) -> Option<String> {
    messages
        .iter()
        .find(|m| m.role == "user")
        .map(|m| title_from_text(&m.content, 60))
        .filter(|s| !s.is_empty())
}

fn title_from_text(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    if chars.len() > max {
        format!("{}…", chars[..max].iter().collect::<String>())
    } else {
        flat
    }
}

/// CodeBuddy / WorkBuddy：`~/.codebuddy/projects/<encoded>/<id>.jsonl`。
/// summary 行给标题；消息行的正文在 `message.content`，时间戳在行级 `timestamp`。
fn codebuddy_stream(values: &[Value], source: ChatSource, stem: &str) -> Vec<ImportedConversation> {
    let mut title = None;
    let mut created = None;
    let mut updated = None;
    let mut messages = Vec::new();
    for v in values {
        let typ = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if typ == "summary" {
            if title.is_none() {
                title = v
                    .get("summary")
                    .and_then(|s| s.as_str())
                    .map(str::to_string);
            }
            continue;
        }
        let m = v.get("message").filter(|m| m.is_object()).unwrap_or(v);
        let role = m
            .get("role")
            .and_then(|r| r.as_str())
            .or_else(|| v.get("type").and_then(|t| t.as_str()))
            .unwrap_or("user");
        let Some(content) = m
            .get("content")
            .or_else(|| m.get("text"))
            .or_else(|| v.get("text"))
        else {
            continue;
        };
        let ts = timestamp(v, &["timestamp", "createdAt", "time", "ts"])
            .or_else(|| timestamp(m, &["timestamp", "createdAt", "time", "ts"]));
        if created.is_none() {
            created = ts;
        }
        if ts.is_some() {
            updated = ts;
        }
        if let Some(msg) = stream_message(role, content, ts) {
            messages.push(msg);
        }
    }
    let title = title.or_else(|| fallback_title(&messages));
    stream_conversation(source, stem, title, created, updated, messages)
}

/// DSH v4：`session` / `session/title` / `user|assistant/message` 事件流，
/// 兼容旧版扁平 `prompt` / `response` / `tool` 行。
fn dsh_stream(values: &[Value], stem: &str) -> Vec<ImportedConversation> {
    let mut title = None;
    let mut created = None;
    let mut updated = None;
    let mut messages = Vec::new();
    for v in values {
        let typ = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match typ {
            "session" => {
                created = timestamp(v, &["createdAt", "created", "time"]);
            }
            "session/title" => {
                if title.is_none() {
                    title = v
                        .get("data")
                        .and_then(|d| d.get("title"))
                        .and_then(|t| t.as_str())
                        .map(str::to_string);
                }
            }
            "user/message" | "assistant/message" => {
                let d = v.get("data").unwrap_or(v);
                // runtime context 快照不是真实对话（与公开 UnifyChat 行为一致）。
                if typ == "user/message"
                    && d.get("source")
                        .and_then(|s| s.get("kind"))
                        .and_then(|k| k.as_str())
                        .unwrap_or("user")
                        != "user"
                {
                    continue;
                }
                let role =
                    d.get("role")
                        .and_then(|r| r.as_str())
                        .unwrap_or(if typ == "user/message" {
                            "user"
                        } else {
                            "assistant"
                        });
                let Some(content) = d.get("content").or_else(|| d.get("text")) else {
                    continue;
                };
                let ts = timestamp(v, &["time", "timestamp"]);
                if updated.is_none() {
                    updated = ts;
                }
                if let Some(msg) = stream_message(role, content, ts) {
                    messages.push(msg);
                }
            }
            "prompt" | "response" | "tool" => {
                let Some(content) = v.get("text").or_else(|| v.get("content")) else {
                    continue;
                };
                let role = match typ {
                    "prompt" => "user",
                    "response" => "assistant",
                    _ => v.get("role").and_then(|r| r.as_str()).unwrap_or("tool"),
                };
                if let Some(msg) = stream_message(role, content, None) {
                    messages.push(msg);
                }
            }
            _ => {}
        }
    }
    let title = title.or_else(|| fallback_title(&messages));
    stream_conversation(ChatSource::Dsh, stem, title, created, updated, messages)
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

    /// 对齐公开 UnifyChat 的真实 CodeBuddy/WorkBuddy JSONL 结构：
    /// summary 行 + 嵌套 message.content + ISO8601/毫秒时间戳。
    #[test]
    fn codebuddy_native_jsonl_event_stream() {
        let dir = std::env::temp_dir().join(format!("px-format-native-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("codebuddy_session.jsonl");
        write(
            &p,
            concat!(
                "{\"type\":\"summary\",\"summary\":\"React 项目\"}\n",
                "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"帮我创建项目\"},\"timestamp\":\"2026-11-15T10:00:00Z\"}\n",
                "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"好的\"}]},\"timestamp\":1763196000000}\n",
            ),
        );
        let (src, _) = detect_by_content(&p).unwrap().unwrap();
        assert_eq!(src, ChatSource::Codebuddy);
        let convs = parse_path(&p, src).unwrap();
        assert_eq!(convs.len(), 1);
        assert_eq!(convs[0].title.as_deref(), Some("React 项目"));
        assert_eq!(convs[0].messages.len(), 2);
        assert_eq!(convs[0].messages[0].content, "帮我创建项目");
        assert_eq!(convs[0].messages[1].content, "好的");
        assert!(convs[0].messages[0].timestamp > 1_700_000_000_000);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 对齐公开 UnifyChat 的 DSH v4 事件流：session/session/title/user/message/assistant/message。
    #[test]
    fn dsh_v4_native_event_stream() {
        let dir = std::env::temp_dir().join(format!("px-format-native-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("dsh_session.jsonl");
        write(
            &p,
            concat!(
                "{\"type\":\"session\",\"cwd\":\"D:\\\\work\\\\spider\",\"createdAt\":1700000000000}\n",
                "{\"type\":\"session/title\",\"data\":{\"title\":\"爬虫\"}}\n",
                "{\"type\":\"user/message\",\"time\":1700000001000,\"data\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"抓取\"}]}}\n",
                "{\"type\":\"assistant/message\",\"time\":1700000002000,\"data\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"完成\"}]}}\n",
            ),
        );
        let (src, _) = detect_by_content(&p).unwrap().unwrap();
        assert_eq!(src, ChatSource::Dsh);
        let convs = parse_path(&p, src).unwrap();
        assert_eq!(convs.len(), 1);
        assert_eq!(convs[0].title.as_deref(), Some("爬虫"));
        assert_eq!(convs[0].messages.len(), 2);
        assert_eq!(convs[0].messages[0].content, "抓取");
        assert_eq!(convs[0].messages[1].role, "assistant");
        assert_eq!(convs[0].messages[1].timestamp, 1_700_000_002_000);
        let _ = std::fs::remove_dir_all(dir);
    }
}
