//! 真实导出格式适配器（§15）。
//!
//! 设计基线列出六类来源：DSH / WorkBuddy / CodeBuddy / Trae / OpenCode / Cloud。
//! 各来源的字段命名不同，本模块把它们规范化为 `ImportedConversation`，
//! 再交给 `UnifyChat` 做去重、脱敏与索引。
//!
//! 每个适配器都是数据驱动的字段映射，不使用正则依赖；支持单文件、JSON 数组、
//! JSONL 以及目录递归（常见导出包形态）。

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader};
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
        // 旧版 Trae 的 memento JSON 导出以 list 作为会话容器。
        generic_normalize(
            v,
            ChatSource::Trae,
            &["conversations", "chats", "messages", "list"],
        )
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

/// 按内容特征探测来源：只读取前 5 行，避免为取样而把整个大文件读进内存。
pub fn detect_by_content(path: &Path) -> Result<Option<(ChatSource, String)>> {
    let file =
        std::fs::File::open(path).map_err(|e| PexusError::Io(format!("读取探测文件失败: {e}")))?;
    let head: Vec<String> = BufReader::new(file)
        .lines()
        .take(5)
        .map_while(|line| line.ok())
        .collect();
    let mut samples: Vec<Value> = Vec::new();
    // 单行 JSON（含单行数组）与小体积 pretty-printed JSON 可整体解析。
    if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&head.join("\n")) {
        samples.extend(arr.into_iter().take(5));
    } else {
        for line in &head {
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
        // 真实导出大多是 JSONL：逐行读取、逐行解析、增量聚合，
        // 不保留 Vec<Value>，峰值内存与文件大小无关。
        let handle = std::fs::File::open(&file)
            .map_err(|e| PexusError::Io(format!("读取 {} 失败: {e}", file.display())))?;
        let mut agg = StreamAggregator::new(source, &file);
        let mut file_out = Vec::new();
        let mut parsed_any = false;
        for line in BufReader::new(handle).lines() {
            let Ok(line) = line else { continue };
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                parsed_any = true;
                file_out.extend(adapter.normalize(&v));
                agg.push(&v);
            }
        }
        if !file_out.is_empty() {
            out.extend(file_out);
        } else if StreamAggregator::supports(source) {
            // 单条事件不足以构成会话：逐行事件流聚合为一个会话。
            out.extend(agg.finish());
        } else if !parsed_any
            && std::fs::metadata(&file).map_or(false, |m| m.len() <= 4 * 1024 * 1024)
        {
            // 小体积 pretty-printed JSON 的回退路径。
            let content = std::fs::read_to_string(&file)
                .map_err(|e| PexusError::Io(format!("读取 {} 失败: {e}", file.display())))?;
            let values = json_values(&content)?;
            for v in &values {
                out.extend(adapter.normalize(v));
            }
            if out.is_empty() {
                out.extend(normalize_native_stream(&values, source, &file));
            }
        }
    }
    Ok(out)
}

fn collect_files(dir: &Path) -> Result<Vec<PathBuf>> {
    const MAX_DEPTH: usize = 8;
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((current, depth)) = stack.pop() {
        // symlink_metadata 不跟随符号链接：自指链接不会造成无限递归。
        let Ok(meta) = std::fs::symlink_metadata(&current) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        let canonical = std::fs::canonicalize(&current).unwrap_or_else(|_| current.clone());
        if !visited.insert(canonical) || depth >= MAX_DEPTH {
            continue;
        }
        let entries = std::fs::read_dir(&current)
            .map_err(|e| PexusError::Io(format!("列出目录失败: {e}")))?;
        for entry in entries.flatten() {
            let p = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push((p, depth + 1));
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
    let created = timestamp(
        v,
        &[
            "created_at",
            "createdAt",
            "timeCreated",
            "time",
            "timestamp",
        ],
    );
    let updated = timestamp(
        v,
        &[
            "updated_at",
            "updatedAt",
            "timeUpdated",
            "timeCreated",
            "time",
            "timestamp",
        ],
    );
    let mut conv = ImportedConversation {
        id: new_id(),
        source,
        source_id,
        title: first_str(v, &["title", "name", "subject"]).map(str::to_string),
        project_name: first_str(v, &["projectName", "project_name", "project"]).map(str::to_string),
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
                project_name: first_str(root, &["projectName", "project_name", "project"])
                    .map(str::to_string),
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
    let timestamp = timestamp(
        v,
        &[
            "timestamp",
            "created_at",
            "createdAt",
            "timeCreated",
            "time",
            "ts",
        ],
    )
    .or_else(|| {
        v.get("time")
            .and_then(|t| timestamp(t, &["created", "start"]))
    })
    .unwrap_or(0);
    let tool_calls = v
        .get("tool_calls")
        .or_else(|| v.get("toolCalls"))
        .and_then(|x| x.as_array())
        .cloned()
        .or_else(|| tool_calls_from(v));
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

/// 对齐上游 common.rs:221-228：未知角色归 Tool，agent/bot/model 归 Assistant。
fn normalize_role(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "user" | "human" | "u" | "input" | "prompt" => "user",
        "assistant" | "ai" | "model" | "bot" | "agent" | "a" => "assistant",
        "system" | "sys" => "system",
        _ => "tool",
    }
    .to_string()
}

/// 从 content 内容块中还原 tool_use{name,input}（上游 common.rs:86-92）。
/// 同时兼容 tool-call / 带 name 的块，以及 tool_calls / toolCalls 顶层字段。
fn tool_calls_from(v: &Value) -> Option<Vec<Value>> {
    let content = if v.is_array() {
        Some(v)
    } else {
        v.get("content")
            .or_else(|| v.get("parts"))
            .or_else(|| v.get("blocks"))
            .or_else(|| v.get("message").and_then(|m| m.get("content")))
            .filter(|c| c.is_array())
    }?;
    let mut out = Vec::new();
    for block in content.as_array()? {
        let kind = first_str(block, &["type", "kind"]).unwrap_or("");
        let has_name = block.get("name").and_then(|n| n.as_str()).is_some();
        if kind == "tool_use" || kind == "tool-call" || has_name {
            let name = first_str(block, &["name", "tool"])
                .unwrap_or("tool")
                .to_string();
            let input = block
                .get("input")
                .or_else(|| block.get("args"))
                .cloned()
                .unwrap_or(Value::Null);
            out.push(serde_json::json!({"name": name, "input": input}));
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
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
        if !s.is_empty() {
            return s.to_string();
        }
    }
    if let Some(s) = v.get("text").and_then(|c| c.as_str()) {
        if !s.is_empty() {
            return s.to_string();
        }
    }
    // 上游 trae.rs:439-480：旧版 memento 的 assistant 正文藏在 agentTaskContent。
    if let Some(text) = agent_task_content(v) {
        return text;
    }
    if let Some(text) = v.get("message").and_then(|m| agent_task_content(m)) {
        return text;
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

/// Trae 旧版 memento：proposal 正文 + guideline.planItems[].thought。
fn agent_task_content(v: &Value) -> Option<String> {
    let atc = v.get("agentTaskContent")?;
    let mut parts = Vec::new();
    if let Some(p) = atc.get("proposal").and_then(|p| p.as_str()) {
        if !p.is_empty() {
            parts.push(p.to_string());
        }
    }
    if let Some(items) = atc
        .get("guideline")
        .and_then(|g| g.get("planItems"))
        .and_then(|i| i.as_array())
    {
        for item in items {
            let thought = item.get("thought").and_then(|t| t.as_str()).unwrap_or("");
            if thought.is_empty() {
                continue;
            }
            let tool = item
                .get("toolName")
                .and_then(|t| t.as_str())
                .unwrap_or("tool");
            parts.push(format!("[{tool}] {thought}"));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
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
                // [v0.14.0 Medium] u64→i64 回绕：u64::MAX 会变成 -1000ms。
                return i64::try_from(n).ok().map(normalize_epoch);
            }
            if let Some(f) = value.as_f64() {
                // [v0.14.0 Medium] NaN/Inf/越界 f64 as i64 是饱和转换，
                // 1e300 → i64::MAX 污染时间线；明确拒绝非有限/越界值。
                if !f.is_finite() || f < i64::MIN as f64 || f > i64::MAX as f64 {
                    return None;
                }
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

/// 秒级时间戳补齐为毫秒；已经是毫秒的保持不变（上游阈值 1e12，严格大于）。
fn normalize_epoch(n: i64) -> i64 {
    // [v0.11.0 Medium] 原 `n.abs()` 对 i64::MIN 溢出（debug panic / release 静默错误）；
    // 用 unsigned_abs + checked_mul，越界时原样返回，避免溢出。
    if n.unsigned_abs() <= 1_000_000_000_000 {
        n.checked_mul(1000).unwrap_or(n)
    } else {
        n
    }
}

// ---------- 公开 UnifyChat 的真实数据格式 ----------

/// 逐行事件流增量聚合器：CodeBuddy/WorkBuddy JSONL 与 DSH v4 事件流都不是
/// 单条消息导出包，必须把同一个文件的所有事件合成一个会话。
/// 逐行 push、末尾 finish，避免在解析阶段驻留整文件 Value。
struct StreamAggregator {
    source: ChatSource,
    stem: String,
    title: Option<String>,
    project_name: Option<String>,
    created: Option<i64>,
    updated: Option<i64>,
    messages: Vec<ImportedMessage>,
}

impl StreamAggregator {
    fn new(source: ChatSource, path: &Path) -> Self {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("native")
            .to_string();
        Self {
            source,
            stem,
            title: None,
            project_name: None,
            created: None,
            updated: None,
            messages: Vec::new(),
        }
    }

    fn supports(source: ChatSource) -> bool {
        matches!(
            source,
            ChatSource::Codebuddy | ChatSource::Workbuddy | ChatSource::Dsh | ChatSource::Opencode
        )
    }

    fn push(&mut self, v: &Value) {
        match self.source {
            ChatSource::Codebuddy | ChatSource::Workbuddy => self.push_codebuddy(v),
            ChatSource::Dsh => self.push_dsh(v),
            ChatSource::Opencode => self.push_opencode(v),
            _ => {}
        }
    }

    /// OpenCode 旧版：session 元数据与 message 分文件存储，消息行含
    /// role/parts/timeCreated（上游 opencode.rs:345-354）。
    fn push_opencode(&mut self, v: &Value) {
        if self.title.is_none() {
            self.title = first_str(v, &["title"]).map(str::to_string);
        }
        if self.created.is_none() {
            self.created = timestamp(v, &["timeCreated", "createdAt", "time"]);
        }
        if let Some(sid) = first_str(v, &["sessionID", "session_id", "sessionId"]) {
            self.stem = sid.to_string();
        }
        if v.get("role").is_some()
            && (v.get("parts").is_some() || v.get("content").is_some() || v.get("text").is_some())
        {
            let msg = message_from(v);
            if !msg.content.trim().is_empty() {
                self.messages.push(msg);
            }
        }
    }

    /// CodeBuddy / WorkBuddy：`summary` 行给标题，消息正文在 `message.content`，
    /// 时间戳在行级 `timestamp`；WorkBuddy 生态的行可携带 `projectName`。
    fn push_codebuddy(&mut self, v: &Value) {
        if self.project_name.is_none() {
            self.project_name = first_str(v, &["projectName", "project_name", "project"])
                .map(str::to_string)
                .or_else(|| {
                    v.get("message")
                        .and_then(|m| first_str(m, &["projectName", "project_name", "project"]))
                        .map(str::to_string)
                });
        }
        let typ = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if typ == "summary" {
            if self.title.is_none() {
                self.title = v
                    .get("summary")
                    .and_then(|s| s.as_str())
                    .map(str::to_string);
            }
            return;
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
            return;
        };
        let ts = timestamp(v, &["timestamp", "createdAt", "timeCreated", "time", "ts"])
            .or_else(|| timestamp(m, &["timestamp", "createdAt", "timeCreated", "time", "ts"]));
        if self.created.is_none() {
            self.created = ts;
        }
        if ts.is_some() {
            self.updated = ts;
        }
        if let Some(msg) = stream_message(role, content, ts) {
            self.messages.push(msg);
        }
    }

    /// DSH v4：`session` / `session/title` / `user|assistant/message` 事件流，
    /// 兼容旧版扁平 `prompt` / `response` / `tool` 行。
    fn push_dsh(&mut self, v: &Value) {
        let typ = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match typ {
            "session" => {
                self.created = timestamp(v, &["createdAt", "created", "time"]);
            }
            "session/title" => {
                if self.title.is_none() {
                    self.title = v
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
                    return;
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
                    return;
                };
                let ts = timestamp(v, &["time", "timestamp"]);
                if self.updated.is_none() {
                    self.updated = ts;
                }
                if let Some(msg) = stream_message(role, content, ts) {
                    self.messages.push(msg);
                }
            }
            "prompt" | "response" | "tool" => {
                let Some(content) = v.get("text").or_else(|| v.get("content")) else {
                    return;
                };
                let role = match typ {
                    "prompt" => "user",
                    "response" => "assistant",
                    _ => v.get("role").and_then(|r| r.as_str()).unwrap_or("tool"),
                };
                let ts = timestamp(v, &["timestamp", "time"]);
                if let Some(msg) = stream_message(role, content, ts) {
                    self.messages.push(msg);
                }
            }
            _ => {}
        }
    }

    fn finish(self) -> Vec<ImportedConversation> {
        let title = self.title.or_else(|| fallback_title(&self.messages));
        stream_conversation(
            self.source,
            &self.stem,
            title,
            self.project_name,
            self.created,
            self.updated,
            self.messages,
        )
    }
}

/// 小体积 pretty-printed JSON 的回退路径（流式逐行无法解析跨行对象时）。
fn normalize_native_stream(
    values: &[Value],
    source: ChatSource,
    path: &Path,
) -> Vec<ImportedConversation> {
    let mut agg = StreamAggregator::new(source, path);
    for v in values {
        agg.push(v);
    }
    agg.finish()
}

fn stream_conversation(
    source: ChatSource,
    source_id: &str,
    title: Option<String>,
    project_name: Option<String>,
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
        project_name,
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
    let tool_calls = tool_calls_from(content).or_else(|| tool_calls_from_role(role, content));
    if text.trim().is_empty() && tool_calls.is_none() {
        return None;
    }
    Some(ImportedMessage {
        role: normalize_role(role),
        content: text,
        timestamp: timestamp.unwrap_or(0),
        tool_calls,
        attachments: None,
    })
}

/// 扁平 `tool` 行：`{"name":"write_file","text":"..."}` 形状的工具调用。
fn tool_calls_from_role(role: &str, content: &Value) -> Option<Vec<Value>> {
    if normalize_role(role) != "tool" {
        return None;
    }
    let name = first_str(content, &["name", "tool"])?;
    Some(vec![serde_json::json!({
        "name": name,
        "input": content.get("input").or_else(|| content.get("args")).cloned().unwrap_or(Value::Null),
    })])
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

    // ---------- 对齐上游真实 fixtures 的 golden 测试 ----------

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("px-golden-{tag}-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 上游 fixtures/codebuddy/.../sess-a1.jsonl 第 2 行含 tool_use{name,input}，
    /// 必须以 tool_call 形式保留（上游 common.rs:86-92 / dsh.rs:287-293）。
    #[test]
    fn golden_sess_a1_tool_use_preserved() {
        let dir = tmp_dir("a1");
        let p = dir.join("sess-a1.jsonl");
        write(
            &p,
            concat!(
                r#"{"type":"user","message":{"role":"user","content":"帮我搭一个 React 项目"},"timestamp":"2026-11-15T10:00:00Z","cwd":"D:\\work\\my-app"}"#,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"好的，我来创建项目结构。"},{"type":"tool_use","name":"create_file","input":{"path":"package.json"}}]},"timestamp":"2026-11-15T10:00:05Z"}"#,
                "\n",
                r#"{"type":"user","message":{"role":"user","content":"继续，加上路由"},"timestamp":"2026-11-15T10:05:00Z"}"#,
                "\n",
            ),
        );
        let convs = parse_path(&p, ChatSource::Codebuddy).unwrap();
        assert_eq!(convs.len(), 1);
        assert_eq!(convs[0].messages.len(), 3);
        let calls = convs[0].messages[1]
            .tool_calls
            .as_ref()
            .expect("sess-a1 第 2 条消息的 tool_use 被丢弃");
        assert!(calls
            .iter()
            .any(|c| c.get("name").and_then(|n| n.as_str()) == Some("create_file")));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 上游 common.rs:221-228：agent/bot/model → Assistant，未知 → Tool。
    #[test]
    fn golden_role_mapping_upstream() {
        let msg =
            |role: &str| message_from(&serde_json::json!({"role": role, "content": "x"})).role;
        assert_eq!(msg("agent"), "assistant");
        assert_eq!(msg("bot"), "assistant");
        assert_eq!(msg("model"), "assistant");
        assert_eq!(msg("unknown-role"), "tool");
    }

    /// 上游 opencode.rs:114-122 / ts_to_ms_v：阈值 1e12（> 1e12 视为毫秒）。
    #[test]
    /// [v0.14.0 Medium] u64 as i64 回绕、f64 NaN/Inf 未检：
    /// u64::MAX → -1000ms，1e300 → i64::MAX，污染导入会话时间线。
    #[test]
    fn timestamp_rejects_overflow_and_nonfinite() {
        assert_eq!(timestamp(&serde_json::json!({"t": u64::MAX}), &["t"]), None);
        assert_eq!(
            timestamp(&serde_json::json!({"t": (i64::MAX as u64) + 1}), &["t"]),
            None
        );
        assert_eq!(timestamp(&serde_json::json!({"t": f64::NAN}), &["t"]), None);
        assert_eq!(
            timestamp(&serde_json::json!({"t": f64::INFINITY}), &["t"]),
            None
        );
        assert!(timestamp(&serde_json::json!({"t": 1700000000000i64}), &["t"]).is_some());
    }

    #[test]
    fn golden_epoch_threshold_1e12() {
        assert_eq!(normalize_epoch(999_999_999_999), 999_999_999_999_000);
        assert_eq!(normalize_epoch(1_000_000_000_001), 1_000_000_000_001);
        assert_eq!(normalize_epoch(1_700_000_000), 1_700_000_000_000);
        // [v0.11.0] i64::MIN 不再因 abs() 溢出 panic；原样返回。
        assert_eq!(normalize_epoch(i64::MIN), i64::MIN);
        assert_eq!(normalize_epoch(-1_700_000_000), -1_700_000_000_000);
    }

    /// 上游 sess-wb1.jsonl 首行携带 projectName=商城重构（codebuddy.rs:123-136）。
    #[test]
    fn golden_sess_wb1_project_name() {
        let dir = tmp_dir("wb1");
        let p = dir.join("sess-wb1.jsonl");
        write(
            &p,
            concat!(
                r#"{"type":"user","message":{"role":"user","content":"把商城首页的接口换成 v2 版本"},"timestamp":"2026-11-20T10:00:00Z","cwd":"D:\\work\\mall-admin","projectName":"商城重构"}"#,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"已将首页接口切换到 v2，响应结构做了兼容处理。"}]},"timestamp":"2026-11-20T10:01:00Z"}"#,
                "\n",
            ),
        );
        let convs = parse_path(&p, ChatSource::Codebuddy).unwrap();
        // 经 serde 读取，避免测试本身依赖新增字段的编译期存在。
        let v = serde_json::to_value(&convs[0]).unwrap();
        assert_eq!(
            v.get("project_name").and_then(|x| x.as_str()),
            Some("商城重构")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 上游 opencode-legacy fixture 用 timeCreated / time.start 而非 time.created。
    #[test]
    fn golden_opencode_time_created_and_time_start() {
        let dir = tmp_dir("oc-legacy");
        let p = dir.join("oc-legacy-1.json");
        write(
            &p,
            r#"{"id":"oc-legacy-1","title":"旧版会话","timeCreated":"2026-11-14T08:00:00.000Z","messages":[{"role":"user","parts":[{"type":"text","text":"旧版格式的一条消息"}],"timeCreated":"2026-11-14T08:00:00.000Z"}]}"#,
        );
        let convs = parse_path(&p, ChatSource::Opencode).unwrap();
        assert_eq!(convs.len(), 1);
        assert!(convs[0].created_at > 0, "会话 timeCreated 未被识别");
        assert!(
            convs[0].messages[0].timestamp > 0,
            "消息 timeCreated 未被识别"
        );
        let m = message_from(&serde_json::json!({
            "role": "user", "content": "x", "time": {"start": 1_763_107_200_000_i64}
        }));
        assert!(m.timestamp > 0, "time.start 未被识别");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 上游 trae.rs:439-480：memento JSON 的 assistant 正文在
    /// agentTaskContent.proposal / guideline.planItems[].thought。
    #[test]
    fn golden_trae_memento_proposal_extracted() {
        let dir = tmp_dir("trae-mem");
        let p = dir.join("memento.json");
        write(
            &p,
            r#"{"list":[{"sessionId":"trae-1","createdAt":1763107200000,"messages":[{"role":"user","content":"怎么做重构"},{"role":"assistant","content":"","agentTaskContent":{"proposal":"建议方案：先拆模块","guideline":{"planItems":[{"toolName":"edit","thought":"第一步：提取公共函数"}]}}}]}]}"#,
        );
        let convs = parse_path(&p, ChatSource::Trae).unwrap();
        assert_eq!(convs.len(), 1);
        let body = &convs[0].messages[1].content;
        assert!(body.contains("建议方案"), "proposal 未抽取: {body}");
        assert!(body.contains("第一步"), "planItems.thought 未抽取: {body}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 探测只需前 5 行；第 6 行含非法 UTF-8，全文件 read_to_string 会失败。
    #[test]
    fn golden_detect_reads_only_first_five_lines() {
        let dir = tmp_dir("detect");
        let p = dir.join("dsh_stream.jsonl");
        let mut bytes = Vec::new();
        for _ in 0..5 {
            bytes.extend_from_slice(b"{\"type\":\"prompt\",\"role\":\"user\",\"text\":\"x\"}\n");
        }
        bytes.extend_from_slice(b"{\"type\":\"response\",\"text\":\"\xff\xfe\"}\n");
        std::fs::write(&p, &bytes).unwrap();
        assert!(detect_by_content(&p).unwrap().is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 符号链接目录不应被递归收集（避免自指链接无限递归）。
    #[test]
    fn golden_collect_files_skips_symlinks() {
        let dir = tmp_dir("symlink");
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        write(&real.join("session.json"), "{}");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&real, dir.join("alias")).unwrap();
            std::os::unix::fs::symlink(".", dir.join("self-loop")).unwrap();
        }
        let files = collect_files(&dir).unwrap();
        assert_eq!(files.len(), 1, "符号链接目录被重复递归或自指链接未截断");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 20MB 流式解析性能测试（手动运行：-- --ignored --nocapture）。
    #[test]
    #[ignore = "性能测试，手工运行以免拖慢常规测试"]
    fn perf_streaming_20mb() {
        let dir = tmp_dir("perf");
        let p = dir.join("large.jsonl");
        // 贴近真实数据：每行约 1KB（100MB/108100 行的密度）。
        let payload = "a".repeat(900);
        let line = format!("{{\"type\":\"prompt\",\"role\":\"user\",\"text\":\"{payload}\"}}\n");
        let mut content = String::with_capacity(20 * 1024 * 1024);
        while content.len() < 20 * 1024 * 1024 {
            content.push_str(&line);
        }
        std::fs::write(&p, &content).unwrap();
        drop(content);
        let before = peak_rss_kb();
        let convs = parse_path(&p, ChatSource::Dsh).unwrap();
        let after = peak_rss_kb();
        println!(
            "20MB JSONL 解析: 消息数={}, 峰值 RSS {} KB -> {} KB (增量 {} KB)",
            convs.first().map_or(0, |c| c.messages.len()),
            before,
            after,
            after - before
        );
        assert!(convs[0].messages.len() > 10_000);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "linux")]
    fn peak_rss_kb() -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .unwrap_or_default()
            .lines()
            .find_map(|l| {
                l.strip_prefix("VmHWM:").map(|v| {
                    v.trim()
                        .split_whitespace()
                        .next()
                        .unwrap_or("0")
                        .parse::<u64>()
                        .unwrap_or(0)
                })
            })
            .unwrap_or(0)
    }
}
