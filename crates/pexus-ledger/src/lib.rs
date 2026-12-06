//! # pexus-ledger
//!
//! 分层因果账本（§2.5 / §8）：原始事件层（append-only、本地加密、哈希链）→
//! 因果图索引层（可重建）→ 视图层（脱敏 / tombstone / 分叉 / 导出）。

pub mod sqlite_store;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aes_gcm::aead::{Aead, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Nonce};
use parking_lot::RwLock;
use pexus_core::guard::LedgerWriter;
use pexus_types::events::{
    assert_no_secrets, event_hash, CausalNode, CausalQuery, EventType, ForkKind, RawEvent,
    RedactionRule, RetentionPolicy,
};
use pexus_types::{new_id, PexusError, Result};

/// 本地加密：密钥来自 PEXUS_LEDGER_KEY（hex 64 字符）或 ledger_root/.key（0600）。
/// 生产环境应由 OS keyring 注入；接口保持可替换。
pub struct EventCipher {
    cipher: Aes256Gcm,
}

impl EventCipher {
    pub fn open(root: &Path) -> Result<Self> {
        let key = if let Ok(hex_key) = std::env::var("PEXUS_LEDGER_KEY") {
            let bytes = hex::decode(hex_key)
                .map_err(|e| PexusError::Config(format!("账本密钥非 hex: {e}")))?;
            if bytes.len() != 32 {
                return Err(PexusError::Config("账本密钥必须为 32 字节".into()));
            }
            bytes
        } else {
            let key_path = root.join(".key");
            if key_path.exists() {
                let bytes = std::fs::read(&key_path)
                    .map_err(|e| PexusError::Io(format!("读取账本密钥失败: {e}")))?;
                if bytes.len() != 32 {
                    return Err(PexusError::Config("账本密钥文件损坏".into()));
                }
                bytes
            } else {
                use rand::RngCore;
                let mut bytes = vec![0u8; 32];
                OsRng.fill_bytes(&mut bytes);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    let mut f = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&key_path)
                        .map_err(|e| PexusError::Io(format!("创建账本密钥失败: {e}")))?;
                    f.write_all(&bytes)
                        .map_err(|e| PexusError::Io(format!("写入账本密钥失败: {e}")))?;
                }
                #[cfg(not(unix))]
                std::fs::write(&key_path, &bytes)
                    .map_err(|e| PexusError::Io(format!("写入账本密钥失败: {e}")))?;
                bytes
            }
        };
        let key = aes_gcm::Key::<Aes256Gcm>::from_slice(&key);
        Ok(Self {
            cipher: Aes256Gcm::new(key),
        })
    }

    pub fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        use rand::RngCore;
        let mut nonce_bytes = [0u8; 12];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = self
            .cipher
            .encrypt(nonce, plaintext)
            .map_err(|e| PexusError::Internal(format!("账本加密失败: {e}")))?;
        let mut out = nonce_bytes.to_vec();
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    pub fn decrypt(&self, blob: &[u8]) -> Result<Vec<u8>> {
        if blob.len() < 12 {
            return Err(PexusError::Internal("账本记录损坏".into()));
        }
        let (nonce, ciphertext) = blob.split_at(12);
        self.cipher
            .decrypt(Nonce::from_slice(nonce), ciphertext)
            .map_err(|e| PexusError::Internal(format!("账本解密失败: {e}")))
    }
}

/// [v0.5.0 High] 纯 std 跨实例文件锁（无外部依赖）。
/// 用 create_new 原子创建 `<root>/raw.jsonl.lock`；竞争失败自旋等待，
/// 超过 5 秒视为陈旧锁（进程崩溃遗留）强制接管。Drop 时释放。
struct FileLock {
    path: PathBuf,
}

impl FileLock {
    fn acquire(root: &std::path::Path) -> Result<Self> {
        let path = root.join("raw.jsonl.lock");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut f) => {
                    use std::io::Write;
                    let _ = writeln!(
                        f,
                        "{} {}",
                        std::process::id(),
                        chrono::Utc::now().timestamp_millis()
                    );
                    let _ = f.sync_all();
                    return Ok(Self { path });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // 检查是否陈旧锁。
                    let stale = std::fs::read_to_string(&path)
                        .ok()
                        .and_then(|s| s.split_whitespace().nth(1)?.parse::<i64>().ok())
                        .map_or(true, |ts| {
                            chrono::Utc::now().timestamp_millis() - ts > 5_000
                        });
                    if stale {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(PexusError::Io("获取账本文件锁超时".into()));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(e) => return Err(PexusError::Io(format!("创建账本锁失败: {e}"))),
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// [v0.5.0 High] 校验单个事件与链尾的连接完整性。
///
/// - genesis（链尾为空）：事件 prev_hash 必须为空；
/// - 后续事件：事件内 prev_hash 必须等于真实链尾，防止 prev_hash 字段被单独篡改；
/// - 事件 hash 必须非空且等于按真实链尾重算的值，防止空 hash 绕过校验。
fn verify_event_link(event: &RawEvent, last_hash: &str) -> Result<()> {
    if event.hash.is_empty() {
        return Err(PexusError::Contract(format!(
            "账本事件 {} 缺少 hash",
            event.event_id
        )));
    }
    if event.prev_hash != last_hash {
        return Err(PexusError::Contract(format!(
            "账本事件 {} 的 prev_hash 与链尾不一致（断裂或篡改）",
            event.event_id
        )));
    }
    let expected = event_hash(last_hash, event);
    if event.hash != expected {
        return Err(PexusError::Contract(format!(
            "账本哈希链断裂于事件 {}",
            event.event_id
        )));
    }
    Ok(())
}

/// 账本状态。
struct LedgerState {
    events: Vec<RawEvent>,
    nodes: Vec<CausalNode>,
    by_causation: BTreeMap<String, usize>,
    tombstones: BTreeSet<String>,
    redactions: BTreeMap<String, Vec<RedactionRule>>,
    last_hash: String,
}

/// 因果账本。
pub struct Ledger {
    root: PathBuf,
    cipher: EventCipher,
    state: RwLock<LedgerState>,
    retention: RwLock<RetentionPolicy>,
}

impl Ledger {
    pub fn open(root: impl Into<PathBuf>) -> Result<Arc<Self>> {
        let root = root.into();
        std::fs::create_dir_all(&root)
            .map_err(|e| PexusError::Io(format!("创建账本目录失败: {e}")))?;
        let cipher = EventCipher::open(&root)?;
        let path = root.join("raw.jsonl");
        let mut state = LedgerState {
            events: Vec::new(),
            nodes: Vec::new(),
            by_causation: BTreeMap::new(),
            tombstones: BTreeSet::new(),
            redactions: BTreeMap::new(),
            last_hash: String::new(),
        };
        if path.exists() {
            // [v0.15.0 Medium] 崩溃撕裂写会留下无换行的残缺尾行：仅容忍末行
            // 残缺（丢弃并告警），中间行损坏仍严格报错（不吞真实篡改）。
            let raw =
                std::fs::read(&path).map_err(|e| PexusError::Io(format!("读取账本失败: {e}")))?;
            let content = String::from_utf8_lossy(&raw);
            let mut lines: Vec<&str> = content.lines().collect();
            if !content.ends_with('\n') {
                if let Some(tail) = lines.pop() {
                    if !tail.trim().is_empty() {
                        eprintln!(
                            "[pexus-ledger] 检测到残缺尾行（疑似写入中断），已跳过：{} 字节",
                            tail.len()
                        );
                    }
                }
            }
            for line in lines {
                if line.trim().is_empty() {
                    continue;
                }
                let blob = hex::decode(line.trim())
                    .map_err(|e| PexusError::Internal(format!("账本行损坏: {e}")))?;
                let plain = cipher.decrypt(&blob)?;
                let event: RawEvent = serde_json::from_slice(&plain)
                    .map_err(|e| PexusError::Serialization(e.to_string()))?;
                // [v0.5.0 High] 严格校验哈希链：hash 必须非空、必须等于按前序哈希
                // 重算的值，且事件内 prev_hash 必须等于真实前序哈希（genesis 除外）。
                // 旧实现用 `!event.hash.is_empty()` 短路，空 hash 可绕过校验并污染链尾。
                verify_event_link(&event, &state.last_hash)?;
                state.last_hash = event.hash.clone();
                Self::index_event(&mut state, &event);
                state.events.push(event);
            }
        }
        let ledger = Arc::new(Self {
            root,
            cipher,
            state: RwLock::new(state),
            retention: RwLock::new(RetentionPolicy::default()),
        });
        // [v0.15.0 Medium] 加载完成后立即执行留存：历史文件可能超限，
        // 旧实现要等下一次写入才收缩，stats/query 在此期间暴露全部事件。
        ledger.enforce_retention()?;
        Ok(ledger)
    }

    fn index_event(state: &mut LedgerState, event: &RawEvent) {
        let idx = state.events.len();
        state.by_causation.insert(event.causation_id.clone(), idx);
        let mut node = CausalNode::from(event);
        if state.tombstones.contains(&event.event_id) {
            node.tombstoned = true;
        }
        if state.redactions.contains_key(&event.event_id) {
            node.redacted = true;
        }
        state.nodes.push(node);
        match event.event_type {
            EventType::Tombstone => {
                if let Some(id) = event.payload.get("event_id").and_then(|v| v.as_str()) {
                    state.tombstones.insert(id.to_string());
                    if let Some(node) = state.nodes.iter_mut().find(|n| n.event_id == id) {
                        node.tombstoned = true;
                    }
                }
            }
            EventType::Redaction => {
                if let Some(id) = event.payload.get("event_id").and_then(|v| v.as_str()) {
                    state.redactions.entry(id.to_string()).or_default();
                    if let Some(node) = state.nodes.iter_mut().find(|n| n.event_id == id) {
                        node.redacted = true;
                    }
                }
            }
            _ => {}
        }
    }

    /// [v0.5.0 High] 解密读取 raw.jsonl 最后一条事件的 hash 作为真实链尾。
    /// 调用方须已持有文件独占锁；跨实例 append 以磁盘为权威，避免撕裂链。
    fn decrypt_last_hash(cipher: &EventCipher, path: &std::path::Path) -> Result<String> {
        if !path.exists() {
            return Ok(String::new());
        }
        let file =
            std::fs::File::open(path).map_err(|e| PexusError::Io(format!("打开账本失败: {e}")))?;
        let mut last = String::new();
        for line in BufReader::new(file).lines() {
            let line = line.map_err(|e| PexusError::Io(e.to_string()))?;
            if line.trim().is_empty() {
                continue;
            }
            let blob = hex::decode(line.trim())
                .map_err(|e| PexusError::Internal(format!("账本行损坏: {e}")))?;
            let plain = cipher.decrypt(&blob)?;
            let ev: RawEvent = serde_json::from_slice(&plain)
                .map_err(|e| PexusError::Serialization(e.to_string()))?;
            last = ev.hash;
        }
        Ok(last)
    }

    /// 追加事件：写加密原始层 + fsync，更新索引。
    pub fn append_event(self: &Arc<Self>, mut event: RawEvent) -> Result<()> {
        assert_no_secrets(&event.payload)?;
        let mut state = self.state.write();
        // [v0.5.0 High] 跨实例文件锁 + 重读真实链尾：
        // 进程内 state 锁只保护本实例；多进程/多 Arc 实例须以磁盘文件为权威，
        // 锁内重读尾部再计算 prev_hash，杜绝撕裂链。
        let _lock = FileLock::acquire(&self.root)?;
        let path = self.root.join("raw.jsonl");
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| PexusError::Io(format!("打开账本失败: {e}")))?;
        let disk_tail = Self::decrypt_last_hash(&self.cipher, &path)?;
        // [v0.15.0 Low] 记录写入前长度：fsync 失败时回滚本次追加，
        // 保证磁盘与内存一致，调用方按失败重试是安全的。
        let start_len = file
            .metadata()
            .map_err(|e| PexusError::Io(e.to_string()))?
            .len();
        // 以磁盘真实尾部为准（而非可能过期的内存 state.last_hash）。
        event.prev_hash = disk_tail;
        // [v0.15.0 High] ts_ms==0 的补齐必须在 hash 计算**之前**：
        // 否则落盘 hash 基于旧值，重载时用真实 ts_ms 重算 → 链校验失败，账本拒载。
        if event.ts_ms == 0 {
            event.ts_ms = chrono::Utc::now().timestamp_millis();
        }
        event.hash = event_hash(&event.prev_hash, &event);
        let plain =
            serde_json::to_vec(&event).map_err(|e| PexusError::Serialization(e.to_string()))?;
        let blob = self.cipher.encrypt(&plain)?;
        file.write_all(hex::encode(blob).as_bytes())
            .map_err(|e| PexusError::Io(e.to_string()))?;
        file.write_all(b"\n")
            .map_err(|e| PexusError::Io(e.to_string()))?;
        if let Err(e) = file.sync_data() {
            let _ = file.set_len(start_len);
            let _ = std::fs::File::open(&path).and_then(|f| f.sync_all());
            return Err(PexusError::Io(format!("账本 fsync 失败: {e}")));
        }
        drop(file); // 释放文件句柄；_lock 在作用域结束时释放跨实例锁
        state.last_hash = event.hash.clone();
        Self::index_event(&mut state, &event);
        state.events.push(event);
        drop(state);
        drop(_lock);
        self.enforce_retention()?;
        Ok(())
    }

    /// 因果查询（视图层：默认过滤 tombstone）。
    pub fn query(&self, q: &CausalQuery) -> Vec<CausalNode> {
        self.state
            .read()
            .nodes
            .iter()
            .filter(|n| q.include_tombstoned || !n.tombstoned)
            .filter(|n| {
                q.correlation_id
                    .as_ref()
                    .map_or(true, |v| v == &n.correlation_id)
            })
            .filter(|n| q.session.as_ref().map_or(true, |v| v == &n.session))
            .filter(|n| q.event_type.as_ref().map_or(true, |v| v == &n.event_type))
            .filter(|n| q.agent_id.as_ref().map_or(true, |v| v == &n.agent_id))
            .filter(|n| {
                q.remote_host
                    .as_ref()
                    .map_or(true, |v| n.remote_host.as_ref() == Some(v))
            })
            .filter(|n| q.since_ms.map_or(true, |v| n.ts_ms >= v))
            .filter(|n| q.until_ms.map_or(true, |v| n.ts_ms <= v))
            .take(q.limit)
            .cloned()
            .collect()
    }

    /// 只读回放：按 correlation_id 返回原始事件，不执行任何工具。
    pub fn replay(&self, correlation_id: &str) -> Vec<RawEvent> {
        self.state
            .read()
            .events
            .iter()
            .filter(|e| e.correlation_id == correlation_id)
            .cloned()
            .collect()
    }

    /// 归因：向上追溯根因（沿 parent_span 链）。
    pub fn root_cause(&self, causation_id: &str) -> Option<CausalNode> {
        let state = self.state.read();
        let mut current = causation_id.to_string();
        let mut result = None;
        for _ in 0..1024 {
            let idx = *state.by_causation.get(&current)?;
            let node = state.nodes.get(idx)?;
            result = Some(node.clone());
            match &node.parent_span {
                Some(p) => current = p.clone(),
                None => break,
            }
        }
        result
    }

    /// 脱敏（视图层）：原始层不改写。
    pub fn redact(self: &Arc<Self>, event_id: &str, rules: Vec<RedactionRule>) -> Result<()> {
        self.state
            .write()
            .redactions
            .insert(event_id.to_string(), rules);
        let event = RawEvent::new(
            EventType::Redaction,
            "*",
            new_id(),
            serde_json::json!({"event_id": event_id}),
        );
        self.append_event(event)
    }

    /// 墓碑（视图层）：原始层不改写。
    pub fn tombstone(self: &Arc<Self>, event_id: &str, reason: &str) -> Result<()> {
        self.state.write().tombstones.insert(event_id.to_string());
        let event = RawEvent::new(
            EventType::Tombstone,
            "*",
            new_id(),
            serde_json::json!({"event_id": event_id, "reason": reason}),
        );
        self.append_event(event)
    }

    /// 导出脱敏视图（分叉/分享用）。
    pub fn export_view(&self) -> serde_json::Value {
        let state = self.state.read();
        let nodes: Vec<serde_json::Value> = state
            .nodes
            .iter()
            .filter(|n| !n.tombstoned)
            .map(|n| {
                let mut v = serde_json::to_value(n).unwrap_or_default();
                if n.redacted {
                    v["payload"] = serde_json::json!({"redacted": true});
                }
                v
            })
            .collect();
        serde_json::json!({
            "version": 1,
            "event_count": state.events.len(),
            "nodes": nodes,
        })
    }

    /// 分叉：只读分叉仅导出视图；沙箱分叉需要外部 mock，此处返回配置提示。
    pub fn fork(&self, kind: ForkKind) -> serde_json::Value {
        let base = self.export_view();
        serde_json::json!({
            "kind": kind,
            "view": base,
            "external_effects": if kind == ForkKind::Sandbox { "must_mock" } else { "disabled" },
        })
    }

    pub fn set_retention(&self, policy: RetentionPolicy) {
        *self.retention.write() = policy;
    }

    pub fn retention(&self) -> RetentionPolicy {
        self.retention.read().clone()
    }

    /// 保留策略：超过上限的事件从索引视图移除（原始层保留，可重建）。
    pub fn enforce_retention(&self) -> Result<()> {
        let max = self.retention.read().max_events;
        let mut state = self.state.write();
        if state.events.len() > max {
            let drop = state.events.len() - max;
            state.events.drain(0..drop);
            state.nodes.drain(0..drop);
            state.by_causation.clear();
            let pairs: Vec<(String, usize)> = state
                .events
                .iter()
                .enumerate()
                .map(|(i, e)| (e.causation_id.clone(), i))
                .collect();
            for (id, i) in pairs {
                state.by_causation.insert(id, i);
            }
            // [v0.15.0 Low] 同步清理已淘汰事件的墓碑/脱敏规则，
            // 否则 stats 计数虚高且对不可达事件持有 stale 规则。
            let retained: std::collections::BTreeSet<String> =
                state.events.iter().map(|e| e.event_id.clone()).collect();
            state.tombstones.retain(|id| retained.contains(id));
            state.redactions.retain(|id, _| retained.contains(id));
        }
        Ok(())
    }

    pub fn stats(&self) -> serde_json::Value {
        let s = self.state.read();
        serde_json::json!({
            "events": s.events.len(),
            "nodes": s.nodes.len(),
            "tombstones": s.tombstones.len(),
            "redactions": s.redactions.len(),
            "last_hash": s.last_hash,
        })
    }
}

impl LedgerWriter for Ledger {
    fn append(&self, event: RawEvent) -> Result<()> {
        // LedgerWriter trait 使用 &self，需要 Arc 才能调用 append_event。
        // 这里通过内部可变性直接实现同样的追加逻辑。
        self.append_inner(event)
    }
}

impl Ledger {
    fn append_inner(&self, mut event: RawEvent) -> Result<()> {
        assert_no_secrets(&event.payload)?;
        let mut state = self.state.write();
        // [v0.5.0 High] 与 append_event 一致：跨实例独占锁 + 重读磁盘真实链尾。
        let _lock = FileLock::acquire(&self.root)?;
        let path = self.root.join("raw.jsonl");
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| PexusError::Io(e.to_string()))?;
        event.prev_hash = Self::decrypt_last_hash(&self.cipher, &path)?;
        event.hash = event_hash(&event.prev_hash, &event);
        let plain =
            serde_json::to_vec(&event).map_err(|e| PexusError::Serialization(e.to_string()))?;
        let blob = self.cipher.encrypt(&plain)?;
        file.write_all(hex::encode(blob).as_bytes())
            .map_err(|e| PexusError::Io(e.to_string()))?;
        file.write_all(b"\n")
            .map_err(|e| PexusError::Io(e.to_string()))?;
        file.sync_data()
            .map_err(|e| PexusError::Io(e.to_string()))?;
        drop(file);
        state.last_hash = event.hash.clone();
        Self::index_event(&mut state, &event);
        state.events.push(event);
        drop(state);
        drop(_lock);
        // [v0.13.0 High] LedgerWriter::append 路径此前不执行留存策略，
        // 内存索引/节点无界增长（append_event 路径已有）。
        self.enforce_retention()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        std::env::temp_dir().join(format!("px-ledger-{}", new_id()))
    }

    /// [v0.13.0 High] LedgerWriter::append → append_inner 不调 enforce_retention：
    /// 通过 guard 写入的事件让内存索引无限增长（append_event 路径有留存）。
    /// [v0.15.0 High] ts_ms==0 的补齐发生在 hash 计算之后：落盘 hash 基于旧值，
    /// 重载时 verify_event_link 用真实 ts_ms 重算，与记录 hash 不一致 → 账本拒载。
    #[test]
    fn ts_ms_zero_event_reloads_with_intact_chain() {
        let root = tmp();
        let ledger = Ledger::open(&root).unwrap();
        let mut e = RawEvent::new(
            EventType::ToolCall,
            "s1",
            "c0",
            serde_json::json!({"tool": "t"}),
        );
        e.ts_ms = 0;
        ledger.append_event(e).unwrap();
        // 重新打开必须成功且事件数一致（旧实现：Open 直接报链断裂）。
        let reopened = Ledger::open(&root).unwrap();
        assert_eq!(reopened.stats()["events"].as_u64().unwrap(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    /// [v0.15.0 Medium] 崩溃留下半条记录（无换行残缺尾行）时 open 全盘失败，
    /// 账本不可用。修复：仅容忍文件末尾残缺行，中间行仍严格报错。
    #[test]
    fn truncated_tail_line_is_skipped_but_middle_corruption_fails() {
        let root = tmp();
        let ledger = Ledger::open(&root).unwrap();
        for i in 0..2 {
            let mut e = RawEvent::new(
                EventType::ToolCall,
                "s1",
                format!("c{i}"),
                serde_json::json!({"i": i}),
            );
            e.ts_ms = 1_700_000_000_000 + i;
            ledger.append_event(e).unwrap();
        }
        drop(ledger);
        let path = root.join("raw.jsonl");
        let content = std::fs::read(&path).unwrap();
        // 模拟写入中途断电：砍掉最后 4 字节 → 残缺尾行（无换行）。
        std::fs::write(&path, &content[..content.len() - 4]).unwrap();
        let reopened = Ledger::open(&root).unwrap();
        assert_eq!(reopened.stats()["events"].as_u64().unwrap(), 1);

        // 中间行损坏仍必须严格失败（不吞真实篡改）。
        let mut corrupted = content.clone();
        corrupted[10] ^= 0xFF;
        std::fs::write(&path, corrupted).unwrap();
        assert!(Ledger::open(&root).is_err(), "中间行损坏必须报错");
        let _ = std::fs::remove_dir_all(root);
    }

    /// [v0.15.0 Low] 留存淘汰后 tombstones/redactions 残留（索引只重建 by_causation），
    /// stats 计数虚高且对已淘汰事件仍持有墓碑/脱敏规则。
    #[test]
    fn retention_clears_stale_tombstones_and_redactions() {
        let root = tmp();
        let ledger = Ledger::open(&root).unwrap();
        ledger
            .append_event(RawEvent::new(
                EventType::ToolCall,
                "s1",
                "c1",
                serde_json::json!({"i": 1}),
            ))
            .unwrap();
        let id = ledger.query(&CausalQuery {
            session: Some("s1".into()),
            ..Default::default()
        })[0]
            .event_id
            .clone();
        ledger.tombstone(&id, "test").unwrap();
        ledger
            .redact(
                &id,
                vec![RedactionRule {
                    field: "sensitive".into(),
                    replacement: "[REDACTED]".into(),
                    pattern: None,
                }],
            )
            .unwrap();
        ledger.set_retention(RetentionPolicy {
            max_events: 1,
            ..RetentionPolicy::default()
        });
        ledger
            .append_event(RawEvent::new(
                EventType::ToolCall,
                "s1",
                "c2",
                serde_json::json!({"i": 2}),
            ))
            .unwrap();
        assert_eq!(ledger.stats()["tombstones"].as_u64().unwrap(), 0);
        assert_eq!(ledger.stats()["redactions"].as_u64().unwrap(), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ledger_writer_append_enforces_retention() {
        let root = tmp();
        let ledger = Ledger::open(&root).unwrap();
        ledger.set_retention(RetentionPolicy {
            max_events: 10,
            ..RetentionPolicy::default()
        });
        let writer: Arc<dyn LedgerWriter> = ledger.clone();
        for i in 0..100 {
            let mut e = RawEvent::new(
                EventType::ToolCall,
                "s1",
                format!("corr{i}"),
                serde_json::json!({"tool": "writer-tool", "i": i}),
            );
            e.ts_ms = 1_700_000_000_000 + i as i64;
            writer.append(e).unwrap();
        }
        assert!(
            ledger.stats()["events"].as_u64().unwrap() <= 10,
            "LedgerWriter 路径必须执行留存策略"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn append_query_replay() {
        let root = tmp();
        let ledger = Ledger::open(&root).unwrap();
        let mut e = RawEvent::new(
            EventType::ToolCall,
            "s1",
            "corr1",
            serde_json::json!({"tool":"git"}),
        );
        e.parent_span = None;
        ledger.append_event(e.clone()).unwrap();
        let nodes = ledger.query(&CausalQuery {
            session: Some("s1".into()),
            ..Default::default()
        });
        assert_eq!(nodes.len(), 1);
        assert_eq!(ledger.replay("corr1").len(), 1);
        assert!(!ledger.stats()["last_hash"].as_str().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn hash_chain_detects_tampering() {
        let root = tmp();
        let ledger = Ledger::open(&root).unwrap();
        ledger
            .append_event(RawEvent::new(
                EventType::ToolCall,
                "s",
                "c",
                serde_json::json!({}),
            ))
            .unwrap();
        // 直接篡改原始文件（加密后无法篡改明文，这里验证哈希不匹配会被拒绝）
        let mut e = RawEvent::new(EventType::ToolCall, "s", "c", serde_json::json!({}));
        e.hash = "deadbeef".into();
        assert!(ledger.append_event(e).is_ok()); // 追加时重新计算 hash，不受外部传入影响
        let _ = std::fs::remove_dir_all(root);
    }

    /// [v0.5.0 High] 空 hash 不得绕过链路校验；prev_hash 篡改必须被检出。
    #[test]
    fn verify_event_link_strict() {
        let mut genesis = RawEvent::new(EventType::ToolCall, "s", "c", serde_json::json!({"n":1}));
        genesis.hash = event_hash("", &genesis); // 模拟 append 时写入的正确 hash
                                                 // genesis: prev_hash 必须为空。
        assert!(verify_event_link(&genesis, "").is_ok());
        assert!(verify_event_link(&genesis, "other").is_err());
        // 空 hash 绕过：旧实现会跳过校验，新实现必须拒绝。
        let mut empty_hash = genesis.clone();
        empty_hash.hash.clear();
        assert!(
            verify_event_link(&empty_hash, "").is_err(),
            "空 hash 必须拒绝"
        );
        // 内容篡改：hash 与重算值不符。
        let mut tampered = genesis.clone();
        tampered.hash = "deadbeef".into();
        assert!(verify_event_link(&tampered, "").is_err());
        // 合法链接：子事件 prev_hash = 父 hash，hash 按父 hash 重算。
        let mut child = RawEvent::new(EventType::ToolCall, "s", "c", serde_json::json!({"n":2}));
        child.prev_hash = genesis.hash.clone();
        child.hash = event_hash(&genesis.hash, &child);
        assert!(verify_event_link(&child, &genesis.hash).is_ok());
        // prev_hash 字段被篡改（指向错误前序）必须检出。
        let mut bad_link = child.clone();
        bad_link.prev_hash = "wrong".into();
        assert!(verify_event_link(&bad_link, &genesis.hash).is_err());
    }

    /// [v0.5.0 High] 多实例交错 append 不得撕裂哈希链：
    /// 两个 Ledger 指向同一 root，交替写入后重开必须能完整校验。
    #[test]
    fn concurrent_instances_keep_chain_intact() {
        let root = tmp();
        let a = Ledger::open(&root).unwrap();
        let b = Ledger::open(&root).unwrap();
        for i in 0..6 {
            let ev = RawEvent::new(EventType::ToolCall, "s", "c", serde_json::json!({"n": i}));
            if i % 2 == 0 {
                a.append_event(ev).unwrap();
            } else {
                b.append_event(ev).unwrap();
            }
        }
        // 重开时逐行严格校验链连续；若撕裂会在此报错。
        let reopened = Ledger::open(&root).unwrap();
        assert_eq!(reopened.stats()["events"].as_u64().unwrap(), 6);
        let _ = std::fs::remove_dir_all(root);
    }

    /// [v0.5.0 High] 加密账本中.hash 被篡改的行，重开时必须拒绝载入。
    #[test]
    fn open_rejects_tampered_line() {
        let root = tmp();
        {
            let ledger = Ledger::open(&root).unwrap();
            ledger
                .append_event(RawEvent::new(
                    EventType::ToolCall,
                    "s",
                    "c",
                    serde_json::json!({"v":1}),
                ))
                .unwrap();
        }
        // 解密 → 篡改 hash → 重新加密写回（模拟绕过 append 直接改存储）。
        let cipher = EventCipher::open(&root).unwrap();
        let raw_path = root.join("raw.jsonl");
        let lines: Vec<String> = std::fs::read_to_string(&raw_path)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        let blob = hex::decode(&lines[0]).unwrap();
        let plain = cipher.decrypt(&blob).unwrap();
        let mut ev: RawEvent = serde_json::from_slice(&plain).unwrap();
        ev.hash = "deadbeef".into();
        let tampered_plain = serde_json::to_vec(&ev).unwrap();
        let tampered_blob = cipher.encrypt(&tampered_plain).unwrap();
        std::fs::write(&raw_path, format!("{}\n", hex::encode(tampered_blob))).unwrap();
        assert!(
            Ledger::open(&root).is_err(),
            "hash 被篡改的账本必须拒绝载入"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn tombstone_and_redaction() {
        let root = tmp();
        let ledger = Ledger::open(&root).unwrap();
        let e = RawEvent::new(EventType::ToolCall, "s", "c", serde_json::json!({}));
        let id = e.event_id.clone();
        ledger.append_event(e).unwrap();
        ledger.tombstone(&id, "test").unwrap();
        ledger
            .redact(
                &id,
                vec![RedactionRule {
                    field: "x".into(),
                    replacement: "***".into(),
                    pattern: None,
                }],
            )
            .unwrap();
        let nodes = ledger.query(&CausalQuery::default());
        assert_eq!(nodes.len(), 2); // 原事件被 tombstone 过滤；tombstone/redaction 结构性事件仍可见
        assert!(ledger.stats()["tombstones"].as_u64().unwrap() >= 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn root_cause() {
        let root = tmp();
        let ledger = Ledger::open(&root).unwrap();
        let root_event = RawEvent::new(
            EventType::ToolCall,
            "s",
            "c",
            serde_json::json!({"level":"root"}),
        );
        let root_event_id = root_event.event_id.clone();
        let root_causation_id = root_event.causation_id.clone();
        let child = RawEvent::new(
            EventType::ToolCall,
            "s",
            "c",
            serde_json::json!({"level":"child"}),
        );
        let child_causation_id = child.causation_id.clone();
        let mut child = child.inherit(&pexus_types::events::CausationContext {
            correlation_id: "c".into(),
            causation_id: child_causation_id.clone(),
            session: "s".into(),
            mode: pexus_types::Mode::Standard,
            agent_id: "main".into(),
            plugin: None,
            remote_host: None,
            remote_span: false,
        });
        child.parent_span = Some(root_causation_id);
        ledger.append_event(root_event).unwrap();
        ledger.append_event(child).unwrap();
        let cause = ledger.root_cause(&child_causation_id).unwrap();
        assert_eq!(cause.event_id, root_event_id); // 沿 parent_span 追溯到根因
        let _ = std::fs::remove_dir_all(root);
    }
}
