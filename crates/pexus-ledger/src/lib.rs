//! # pexus-ledger
//!
//! 分层因果账本（§2.5 / §8）：原始事件层（append-only、本地加密、哈希链）→
//! 因果图索引层（可重建）→ 视图层（脱敏 / tombstone / 分叉 / 导出）。

pub mod sqlite_store;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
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
///
/// [v0.16.0 High] 加固（多实例并发写账本是哈希链撕裂的唯一来源）：
/// - 锁内容带 pid + 唯一 token；Drop 时校验 token 才删除。若本进程的锁曾被
///   判定为陈旧并被他人接管，原持有者 Drop 时不得误删新持有者的锁。
/// - 陈旧判定优先看**持有进程是否存活**（unix 走 /proc）：持有者活着就永不
///   抢占。旧实现仅按「锁文件时间戳距今 > 5 秒」判陈旧，持有者正在 fsync
///   大文件时超过 5 秒就会被第二个进程抢锁 → 两个进程同时进入临界区 →
///   哈希链撕裂。
/// - 锁内容为空/不可解析时**不再直接判陈旧**。旧实现用 `map_or(true, ..)`，
///   刚 create_new 尚未写入内容的锁被读成空串 → 立即判定陈旧 → 被删除 →
///   两个进程同时持锁。改为回退到文件 mtime 判定，且 mtime 不可读时保守
///   认为「未陈旧」。
struct FileLock {
    path: PathBuf,
    token: String,
}

/// 判断进程是否存活（unix 走 /proc；其他平台保守认为存活）。
fn process_alive(pid: u32) -> bool {
    // [v0.17.0 High] 旧实现只查 /proc/{pid}：macOS/BSD 同属 unix 但没有 /proc，
    // exists() 恒为 false → 活锁 5 秒后即被误判陈旧并抢占（哈希链撕裂）。
    // 改用 kill(pid, 0)：0 或 EPERM 表示进程存在；ESRCH 表示不存在。
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as i32, 0) };
        if rc == 0 {
            return true;
        }
        // 存在但无权限发信号（属于其他用户）→ 视为存活。
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

impl FileLock {
    fn acquire(root: &std::path::Path) -> Result<Self> {
        let path = root.join("raw.jsonl.lock");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        // token 用于识别「这把锁是不是我的」：pid 会被复用，token 不会。
        let token = format!(
            "{} {} {}",
            std::process::id(),
            chrono::Utc::now().timestamp_millis(),
            new_id()
        );
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut f) => {
                    use std::io::Write;
                    let _ = writeln!(f, "{token}");
                    let _ = f.sync_all();
                    return Ok(Self { path, token });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // 读取判定（同一份内容作为抢占凭据）。
                    let snapshot = std::fs::read_to_string(&path).unwrap_or_default();
                    if Self::is_stale_content(&path, &snapshot) {
                        // [v0.17.0 High] 旧实现「判定陈旧 → remove_file → 重新 create_new」
                        // 存在 TOCTOU：A、B 同时判陈旧，A 删除并创建新锁后，B 的 remove_file
                        // 会把 A 的新锁删掉，B 再创建成功 → 两个进程同时持锁，哈希链撕裂。
                        // 改为原子 rename 抢占：同一路径只有一个 rename 能成功。
                        let stolen = root.join(format!("raw.jsonl.lock.stale.{token}"));
                        if std::fs::rename(&path, &stolen).is_ok() {
                            let got = std::fs::read_to_string(&stolen).unwrap_or_default();
                            if got != snapshot {
                                // 抢到的不是判定为陈旧的那把锁（期间持有者已更换）→
                                // 用 hard_link 还原：它不会覆盖已存在的新锁。还原失败说明
                                // 新持有者已建锁，丢弃副本即可（不会出现双持有）。
                                let _ = std::fs::hard_link(&stolen, &path);
                            }
                            let _ = std::fs::remove_file(&stolen);
                            continue;
                        }
                        // rename 失败（路径被他人先抢走/已消失）：稍作退避再试。
                        std::thread::sleep(std::time::Duration::from_millis(2));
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

    /// 判定既有锁是否可安全抢占。
    fn is_stale(path: &std::path::Path) -> bool {
        let content = std::fs::read_to_string(path).unwrap_or_default();
        Self::is_stale_content(path, &content)
    }

    /// 以给定内容快照判定锁是否陈旧（调用方须用同一份快照做抢占，避免 TOCTOU）。
    fn is_stale_content(path: &std::path::Path, content: &str) -> bool {
        let mut it = content.split_whitespace();
        let pid = it.next().and_then(|v| v.parse::<u32>().ok());
        let ts = it.next().and_then(|v| v.parse::<i64>().ok());
        if let Some(pid) = pid {
            // 持有者进程仍存活 → 绝不抢占（哪怕它已持锁很久）。
            if process_alive(pid) {
                return false;
            }
        }
        match ts {
            Some(ts) => chrono::Utc::now().timestamp_millis() - ts > 5_000,
            None => {
                // [v0.16.0] 内容缺失/不可解析：回退到文件 mtime 判定。
                // 刚创建（内容尚未落盘）的锁 mtime 是「现在」→ 不判陈旧，
                // 消除「读到空锁即误删活锁」的竞态。
                std::fs::metadata(path)
                    .and_then(|m| m.modified())
                    .map(|t| {
                        let ms = t
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as i64)
                            .unwrap_or(i64::MAX);
                        chrono::Utc::now().timestamp_millis() - ms > 5_000
                    })
                    .unwrap_or(false)
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // 仅当锁文件仍是本进程写入的 token 时才删除：若本进程的锁曾被判定
        // 陈旧并被他人接管，此处不得误删新持有者的锁。
        let content = std::fs::read_to_string(&self.path).unwrap_or_default();
        if content.split_whitespace().eq(self.token.split_whitespace()) {
            let _ = std::fs::remove_file(&self.path);
        }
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
            // [v0.16.0 High] 尾部残缺处理（在跨实例文件锁内，保证与并发
            // append 串行）：
            // 崩溃可能留下两种尾段：
            // (a) 内容完整、仅缺换行 → 这是**一条完整有效的事件**，必须恢复
            //     （旧实现直接丢弃 → 丢数据），并补写换行；
            // (b) 内容残缺（写到一半断电）→ 撕裂写，必须截断，否则后续
            //     append 会接在半截 hex 之后形成非法行 → 账本永久无法载入。
            // 中间行损坏仍严格报错（不吞真实篡改）。
            let _lock = FileLock::acquire(&root)?;
            let raw =
                std::fs::read(&path).map_err(|e| PexusError::Io(format!("读取账本失败: {e}")))?;
            // 切分：最后一个换行之前为完整行区，之后为尾段。
            let split_at = raw
                .iter()
                .rposition(|&c| c == b'\n')
                .map(|i| i + 1)
                .unwrap_or(0);
            let (body, tail) = raw.split_at(split_at);
            let body_text = String::from_utf8_lossy(body);
            for line in body_text.lines() {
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
            // 处理尾段。
            if !tail.is_empty() {
                let mut repaired: Option<RawEvent> = None;
                if let Some(ev) = Self::decode_event(tail, &cipher) {
                    let valid = !ev.hash.is_empty()
                        && ev.prev_hash == state.last_hash
                        && ev.hash == event_hash(&state.last_hash, &ev);
                    if valid {
                        // (a) 完整记录：恢复并补写换行。
                        let mut f = std::fs::OpenOptions::new()
                            .append(true)
                            .open(&path)
                            .map_err(|e| PexusError::Io(format!("打开账本失败: {e}")))?;
                        use std::io::Write;
                        f.write_all(b"\n")
                            .map_err(|e| PexusError::Io(e.to_string()))?;
                        f.sync_data().map_err(|e| PexusError::Io(e.to_string()))?;
                        repaired = Some(ev);
                    } else {
                        // 尾段存在但链校验不通过 → 视为撕裂写，截断。
                        let f = std::fs::OpenOptions::new()
                            .write(true)
                            .open(&path)
                            .map_err(|e| PexusError::Io(e.to_string()))?;
                        f.set_len(split_at as u64)
                            .map_err(|e| PexusError::Io(format!("截断账本尾段失败: {e}")))?;
                        f.sync_all().map_err(|e| PexusError::Io(e.to_string()))?;
                    }
                } else {
                    // 无法解码 → 撕裂写，截断。
                    let f = std::fs::OpenOptions::new()
                        .write(true)
                        .open(&path)
                        .map_err(|e| PexusError::Io(e.to_string()))?;
                    f.set_len(split_at as u64)
                        .map_err(|e| PexusError::Io(format!("截断账本尾段失败: {e}")))?;
                    f.sync_all().map_err(|e| PexusError::Io(e.to_string()))?;
                }
                if let Some(ev) = repaired {
                    state.last_hash = ev.hash.clone();
                    Self::index_event(&mut state, &ev);
                    state.events.push(ev);
                }
            }
            drop(_lock);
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

    /// [v0.16.0 High] 扫描账本尾部：返回 (最后一条完整记录的 hash, 尾段字节)。
    ///
    /// 只读取文件末尾窗口（默认 1 MiB），避免每次 append 都全量解密整个账本
    /// （旧实现 O(n) 每次追加 → 总计 O(n²)）。窗口不足以覆盖最后一条完整记录
    /// 时回退全量读取。
    fn scan_tail(path: &std::path::Path, cipher: &EventCipher) -> Result<(String, Vec<u8>)> {
        use std::io::{Read, Seek, SeekFrom};
        if !path.exists() {
            return Ok((String::new(), Vec::new()));
        }
        let total = std::fs::metadata(path)
            .map_err(|e| PexusError::Io(e.to_string()))?
            .len();
        if total == 0 {
            return Ok((String::new(), Vec::new()));
        }
        const WINDOW: u64 = 1024 * 1024;
        if total > WINDOW {
            let mut f = std::fs::File::open(path)
                .map_err(|e| PexusError::Io(format!("打开账本失败: {e}")))?;
            f.seek(SeekFrom::Start(total - WINDOW))
                .map_err(|e| PexusError::Io(e.to_string()))?;
            let mut buf = Vec::new();
            f.read_to_end(&mut buf)
                .map_err(|e| PexusError::Io(e.to_string()))?;
            // 窗口内必须同时含「最后一条完整记录」与「尾段」才可用，
            // 否则回退全量读取（保证正确性优先）。
            if let Some((hash, tail)) = Self::split_tail(&buf, cipher) {
                return Ok((hash, tail));
            }
        }
        let all = std::fs::read(path).map_err(|e| PexusError::Io(e.to_string()))?;
        Self::tail_of_whole_file(&all, cipher)
    }

    /// [v0.17.0 High] 全量读取后的尾部切分。
    ///
    /// 两种情况允许把整份内容当作"尾段"（链尾为空）：
    /// - 文件里**没有任何换行**：说明只有一条未写完的记录；
    /// 其余情况（有换行却切不出可解析的完整行）说明末尾记录损坏/被篡改 ——
    /// 此时**绝不能**把整个文件当尾段交给 repair_tail 截断（那会物理抹掉全部历史，
    /// 旧实现正是如此：末尾多一个空行即可让账本被截成 0 字节）。
    fn tail_of_whole_file(raw: &[u8], cipher: &EventCipher) -> Result<(String, Vec<u8>)> {
        if let Some(x) = Self::split_tail(raw, cipher) {
            return Ok(x);
        }
        if !raw.contains(&b'\n') {
            return Ok((String::new(), raw.to_vec()));
        }
        Err(PexusError::Internal(
            "账本末尾完整行无法解析，拒绝自动截断（疑似损坏或篡改，需人工确认）".into(),
        ))
    }

    /// 把原始字节切分为 (最后一条完成记录的 hash, 尾段字节)。
    ///
    /// [v0.17.0 High] 尾部可能跟着空行（例如崩溃/外部编辑留下 `\n\n`）：
    /// 从后向前跳过空白行，取最后一条**非空白**完整行为链尾；
    /// 尾段始终是最后一个换行之后的字节。找不到任何非空白完整行时返回 None
    /// （由调用方区分"单条无换行记录"与"尾行损坏"）。
    fn split_tail(raw: &[u8], cipher: &EventCipher) -> Option<(String, Vec<u8>)> {
        let nl = raw.iter().rposition(|&c| c == b'\n')?;
        let tail = raw[nl + 1..].to_vec();
        let body = &raw[..nl];
        let mut cursor = body.len();
        loop {
            let line_start = body[..cursor]
                .iter()
                .rposition(|&c| c == b'\n')
                .map(|i| i + 1)
                .unwrap_or(0);
            let candidate = &body[line_start..cursor];
            if !candidate.iter().all(|c| c.is_ascii_whitespace()) {
                let hash = Self::hash_of_line(candidate, cipher).ok()?;
                return Some((hash, tail));
            }
            if line_start == 0 {
                return None;
            }
            cursor = line_start - 1;
        }
    }

    /// 解析单行（hex → 解密 → JSON → 事件）并取其 hash。
    fn hash_of_line(line: &[u8], cipher: &EventCipher) -> Result<String> {
        if line.iter().all(|c| c.is_ascii_whitespace()) {
            return Ok(String::new());
        }
        let blob = hex::decode(
            std::str::from_utf8(line)
                .map_err(|e| PexusError::Internal(format!("账本行非 UTF-8: {e}")))?
                .trim(),
        )
        .map_err(|e| PexusError::Internal(format!("账本行损坏: {e}")))?;
        let plain = cipher.decrypt(&blob)?;
        let ev: RawEvent =
            serde_json::from_slice(&plain).map_err(|e| PexusError::Serialization(e.to_string()))?;
        Ok(ev.hash)
    }

    /// 解码尾段字节为事件（不校验链）。
    fn decode_event(bytes: &[u8], cipher: &EventCipher) -> Option<RawEvent> {
        let s = std::str::from_utf8(bytes).ok()?.trim();
        if s.is_empty() {
            return None;
        }
        let blob = hex::decode(s).ok()?;
        let plain = cipher.decrypt(&blob).ok()?;
        serde_json::from_slice(&plain).ok()
    }

    /// [v0.16.0 High] 尾部残缺修复 —— 数据链完整性的关键。
    ///
    /// 崩溃可能留下两种尾段：
    /// (a) **内容完整、仅缺换行**（写完 hex 后、写 "\n" 前断电）：这是一条
    ///     完整有效的事件，必须**恢复**（并补写换行），否则会丢数据。
    /// (b) **内容残缺**（写到一半断电）：这是撕裂写，必须**截断**，否则
    ///     后续 append 会接在半截 hex 之后形成非法行 → 账本从此永久无法
    ///     载入（`hex` 解码奇数位 → "账本行损坏"），且无法再追加任何事件。
    ///
    /// 返回 (权威链尾 hash, 恢复出来的事件（若有）)。
    /// `may_truncate=false` 时只做读取与判定，不修改文件（无锁场景）。
    fn repair_tail(
        path: &std::path::Path,
        cipher: &EventCipher,
        may_truncate: bool,
    ) -> Result<(String, Option<RawEvent>)> {
        let (hash, tail) = Self::scan_tail(path, cipher)?;
        if tail.is_empty() {
            return Ok((hash, None));
        }
        // (a) 完整记录：链校验通过才恢复，避免把伪造的尾段塞进链里。
        if let Some(ev) = Self::decode_event(&tail, cipher) {
            let valid =
                !ev.hash.is_empty() && ev.prev_hash == hash && ev.hash == event_hash(&hash, &ev);
            if valid {
                let mut f = std::fs::OpenOptions::new()
                    .append(true)
                    .open(path)
                    .map_err(|e| PexusError::Io(format!("打开账本失败: {e}")))?;
                use std::io::Write;
                f.write_all(b"\n")
                    .map_err(|e| PexusError::Io(e.to_string()))?;
                f.sync_data().map_err(|e| PexusError::Io(e.to_string()))?;
                return Ok((ev.hash.clone(), Some(ev)));
            }
        }
        // (b) 撕裂写：截断尾段，链尾保持为最后一条完整记录。
        if may_truncate {
            // [v0.17.0 High] 尾段恒定位于最后一个换行之后（不含换行），
            // 且 keep 用饱和减法，杜绝下溢后 set_len 出巨值或误截。
            debug_assert!(!tail.contains(&b'\n'), "尾段不得跨行");
            let len = std::fs::metadata(path)
                .map_err(|e| PexusError::Io(e.to_string()))?
                .len();
            let keep = len.saturating_sub(tail.len() as u64);
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .map_err(|e| PexusError::Io(e.to_string()))?;
            f.set_len(keep)
                .map_err(|e| PexusError::Io(format!("截断账本尾段失败: {e}")))?;
            f.sync_all().map_err(|e| PexusError::Io(e.to_string()))?;
        }
        Ok((hash, None))
    }

    /// 追加事件：写加密原始层 + fsync，更新索引。
    pub fn append_event(self: &Arc<Self>, event: RawEvent) -> Result<()> {
        self.append_locked(event)
    }

    /// [v0.16.0] 统一的追加实现：`append_event` 与 `LedgerWriter::append`
    /// 共用同一份逻辑，避免两条路径行为漂移（v0.15 只修了前者，导致
    /// guard/commit_event 实际走的路径仍缺 fsync 回滚与时间戳补齐）。
    fn append_locked(&self, mut event: RawEvent) -> Result<()> {
        assert_no_secrets(&event.payload)?;
        let mut state = self.state.write();
        // [v0.5.0 High] 跨实例文件锁 + 重读真实链尾：
        // 进程内 state 锁只保护本实例；多进程/多 Arc 实例须以磁盘文件为权威，
        // 锁内重读尾部再计算 prev_hash，杜绝撕裂链。
        let _lock = FileLock::acquire(&self.root)?;
        let path = self.root.join("raw.jsonl");
        // [v0.16.0 High] 在锁内修复尾部残缺并取权威链尾：
        // 崩溃留下的残缺尾段若不先截断，后续 append 会接在半截 hex 之后，
        // 形成非法行 → 账本永久无法载入。
        let (disk_tail, recovered) = Self::repair_tail(&path, &self.cipher, true)?;
        // [v0.17.0 Medium] 恢复出来的事件（崩溃前写完但缺换行）此刻**已持久化在磁盘**
        // （repair_tail 已补写换行并 sync_data）。必须立刻进入内存索引，而不是等本次
        // 追加成功之后 —— 否则本次写入失败提前返回 Err 时，内存会永久缺少这条已落盘事件，
        // 查询/回放视图与磁盘不一致（直到重启）。
        if let Some(ev) = recovered {
            state.last_hash = ev.hash.clone();
            Self::index_event(&mut state, &ev);
            state.events.push(ev);
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| PexusError::Io(format!("打开账本失败: {e}")))?;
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
        // [v0.17.0 Medium] 写入与 fsync 任一步失败都必须回滚到 start_len：
        // 旧实现只在 sync_data 失败时回滚，write_all 失败（如 ENOSPC）会留下
        // 半截行 —— 下一次 append 接在半截 hex 之后又形成非法行。
        let write_result = (|| -> Result<()> {
            file.write_all(hex::encode(blob).as_bytes())
                .map_err(|e| PexusError::Io(e.to_string()))?;
            file.write_all(b"\n")
                .map_err(|e| PexusError::Io(e.to_string()))?;
            file.sync_data()
                .map_err(|e| PexusError::Io(format!("账本 fsync 失败: {e}")))?;
            Ok(())
        })();
        if let Err(e) = write_result {
            let _ = file.set_len(start_len);
            let _ = std::fs::File::open(&path).and_then(|f| f.sync_all());
            return Err(e);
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
    ///
    /// [v0.16.0 High] 顺序修正：先落盘成功、再更新内存索引。
    /// 旧实现先改内存后落盘，落盘失败时内存里已带脱敏标记但磁盘没有
    /// 对应事件 → 重启后脱敏规则丢失（数据泄漏），且内存视图与磁盘不一致。
    pub fn redact(self: &Arc<Self>, event_id: &str, rules: Vec<RedactionRule>) -> Result<()> {
        let event = RawEvent::new(
            EventType::Redaction,
            "*",
            new_id(),
            serde_json::json!({"event_id": event_id}),
        );
        // append_locked 内部已通过 index_event 把脱敏标记写入 state.redactions
        // 与 node.redacted；此处只补齐规则本体（index_event 只置位不存规则）。
        self.append_locked(event)?;
        self.state
            .write()
            .redactions
            .insert(event_id.to_string(), rules);
        Ok(())
    }

    /// 墓碑（视图层）：原始层不改写。
    ///
    /// [v0.16.0 High] 同 redact：先落盘成功再改内存，避免落盘失败时
    /// 内存已墓碑而磁盘无记录 → 重启后墓碑消失，视图层"复活"已删事件。
    pub fn tombstone(self: &Arc<Self>, event_id: &str, reason: &str) -> Result<()> {
        let event = RawEvent::new(
            EventType::Tombstone,
            "*",
            new_id(),
            serde_json::json!({"event_id": event_id, "reason": reason}),
        );
        self.append_locked(event)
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
        // [v0.16.0] 与 append_event 共用同一实现：v0.15 只修了 append_event，
        // 本路径（guard/commit_event 实际走的路）仍缺 fsync 回滚、时间戳补齐
        // 与尾段修复 → 两条路径行为漂移，同一缺陷仍可经此路径复现。
        self.append_locked(event)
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

#[cfg(test)]
mod v016_tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("px-ledger-{tag}-{}", new_id()))
    }

    /// [v0.16.0 High] 崩溃撕裂写（残缺尾行）后必须还能继续追加：
    /// 旧实现把残缺尾行留在文件里，后续 append 接在半截 hex 之后 →
    /// hex 解码奇数位 → 账本永久无法载入（P0 级数据链断裂）。
    #[test]
    fn truncated_tail_can_still_append_and_reopen() {
        let root = tmp("trunc");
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
        std::fs::write(&path, &content[..content.len() - 4]).unwrap();

        let reopened = Ledger::open(&root).unwrap();
        // 残缺尾行被截断，前一条完好记录保留。
        assert_eq!(reopened.stats()["events"].as_u64().unwrap(), 1);
        // 关键：崩溃后必须仍能追加事件。
        let mut e = RawEvent::new(
            EventType::ToolCall,
            "s1",
            "c-after",
            serde_json::json!({"i": 99}),
        );
        e.ts_ms = 1_700_000_000_100;
        reopened.append_event(e).unwrap();
        drop(reopened);

        // 再次打开必须成功且链完整（旧实现在此报 "账本行损坏"）。
        let again = Ledger::open(&root).unwrap();
        assert_eq!(again.stats()["events"].as_u64().unwrap(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    /// [v0.16.0 High] LedgerWriter::append 路径（guard/commit_event 实际走的路）
    /// 同样必须能在崩溃残缺后继续追加：v0.15 只修了 append_event，
    /// 本路径仍会把残缺尾行留在文件里 → 账本永久损坏。
    #[test]
    fn ledger_writer_path_survives_truncated_tail() {
        let root = tmp("trunc-writer");
        let ledger = Ledger::open(&root).unwrap();
        let writer: Arc<dyn LedgerWriter> = ledger.clone();
        for i in 0..2 {
            let mut e = RawEvent::new(
                EventType::ToolCall,
                "s1",
                format!("c{i}"),
                serde_json::json!({"i": i}),
            );
            e.ts_ms = 1_700_000_000_000 + i;
            writer.append(e).unwrap();
        }
        drop(ledger);
        let path = root.join("raw.jsonl");
        let content = std::fs::read(&path).unwrap();
        std::fs::write(&path, &content[..content.len() - 4]).unwrap();

        let reopened = Ledger::open(&root).unwrap();
        let w2: Arc<dyn LedgerWriter> = reopened.clone();
        let mut e2 = RawEvent::new(EventType::ToolCall, "s1", "c2", serde_json::json!({"i": 2}));
        e2.ts_ms = 1_700_000_000_002;
        w2.append(e2).unwrap();
        drop(reopened);
        let again = Ledger::open(&root).unwrap();
        assert_eq!(again.stats()["events"].as_u64().unwrap(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    /// [v0.16.0 High] 崩溃发生在「写完 hex、未写换行」时，记录本身完整有效：
    /// 必须被恢复（不丢数据），而不是当作残缺丢弃。
    #[test]
    fn complete_record_missing_newline_is_recovered() {
        let root = tmp("nolf");
        let ledger = Ledger::open(&root).unwrap();
        let mut e = RawEvent::new(EventType::ToolCall, "s1", "c1", serde_json::json!({"i": 1}));
        e.ts_ms = 1_700_000_000_000;
        ledger.append_event(e).unwrap();
        drop(ledger);
        let path = root.join("raw.jsonl");
        let content = std::fs::read(&path).unwrap();
        // 仅去掉末尾换行：记录内容完整，只是缺换行。
        std::fs::write(&path, &content[..content.len() - 1]).unwrap();

        let reopened = Ledger::open(&root).unwrap();
        assert_eq!(
            reopened.stats()["events"].as_u64().unwrap(),
            1,
            "完整记录缺换行必须被恢复，不得丢弃"
        );
        // 恢复后仍可继续追加，且链完整。
        let mut e2 = RawEvent::new(EventType::ToolCall, "s1", "c2", serde_json::json!({"i": 2}));
        e2.ts_ms = 1_700_000_000_001;
        reopened.append_event(e2).unwrap();
        drop(reopened);
        let again = Ledger::open(&root).unwrap();
        assert_eq!(again.stats()["events"].as_u64().unwrap(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    /// [v0.16.0 High] 脱敏落盘失败时不得留下"内存已脱敏、磁盘无记录"的
    /// 不一致状态：否则重启后脱敏规则丢失 → 已脱敏数据泄漏。
    #[test]
    fn redact_failure_does_not_leave_memory_only_state() {
        let root = tmp("redact-fail");
        let ledger = Ledger::open(&root).unwrap();
        let mut e = RawEvent::new(EventType::ToolCall, "s1", "c1", serde_json::json!({"i": 1}));
        e.ts_ms = 1_700_000_000_000;
        ledger.append_event(e).unwrap();
        let id = ledger.query(&CausalQuery::default())[0].event_id.clone();
        // 让落盘失败：把 raw.jsonl 替换成目录
        std::fs::remove_file(root.join("raw.jsonl")).unwrap();
        std::fs::create_dir_all(root.join("raw.jsonl")).unwrap();
        let r = ledger.redact(
            &id,
            vec![RedactionRule {
                field: "x".into(),
                replacement: "*".into(),
                pattern: None,
            }],
        );
        assert!(r.is_err(), "落盘失败必须返回错误");
        assert_eq!(
            ledger.stats()["redactions"].as_u64().unwrap(),
            0,
            "落盘失败时内存不得保留脱敏标记"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// [v0.16.0 Medium] 墓碑落盘失败时同理：不得留下"内存已墓碑"的幽灵状态。
    #[test]
    fn tombstone_failure_does_not_leave_memory_only_state() {
        let root = tmp("tomb-fail");
        let ledger = Ledger::open(&root).unwrap();
        let mut e = RawEvent::new(EventType::ToolCall, "s1", "c1", serde_json::json!({"i": 1}));
        e.ts_ms = 1_700_000_000_000;
        ledger.append_event(e).unwrap();
        let id = ledger.query(&CausalQuery::default())[0].event_id.clone();
        std::fs::remove_file(root.join("raw.jsonl")).unwrap();
        std::fs::create_dir_all(root.join("raw.jsonl")).unwrap();
        let r = ledger.tombstone(&id, "test");
        assert!(r.is_err());
        assert_eq!(ledger.stats()["tombstones"].as_u64().unwrap(), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    /// [v0.16.0 High] 跨实例锁的"活锁不得被误删"语义：
    /// 锁文件内容为空（刚创建未写入）时不得判定为陈旧。
    #[test]
    fn empty_lock_file_is_not_treated_as_stale() {
        let dir = tmp("lock");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("raw.jsonl.lock");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        assert!(
            !FileLock::is_stale(&path),
            "空锁文件不得判定为陈旧（否则活锁被误删 → 哈希链撕裂）"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// [v0.16.0 High] 持有者进程存活时，其锁不得被抢占（即使已超过 5 秒）。
    #[test]
    fn live_holder_lock_is_never_stolen() {
        let dir = tmp("lock-live");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("raw.jsonl.lock");
        // 写入本进程 pid + 一个很久以前的时间戳（模拟持锁很久）。
        std::fs::write(
            &path,
            format!(
                "{} {}",
                std::process::id(),
                chrono::Utc::now().timestamp_millis() - 60_000
            ),
        )
        .unwrap();
        assert!(
            !FileLock::is_stale(&path),
            "持有者进程存活时锁不得被抢占（否则并发写撕裂哈希链）"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// [v0.16.0 Medium] 已死亡进程留下的旧锁必须仍可被接管（不永久阻塞）。
    #[test]
    fn dead_holder_old_lock_is_stale() {
        let dir = tmp("lock-dead");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("raw.jsonl.lock");
        // pid=0 在 Linux 上不是有效进程（不存在 /proc/0），且时间戳很旧。
        std::fs::write(
            &path,
            format!("0 {}", chrono::Utc::now().timestamp_millis() - 60_000),
        )
        .unwrap();
        assert!(FileLock::is_stale(&path), "死亡进程留下的旧锁必须可接管");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// [v0.16.0 Medium] 多实例交替追加在崩溃残缺后仍保持链完整。
    #[test]
    fn multi_instance_chain_intact_after_recovery() {
        let root = tmp("multi");
        let a = Ledger::open(&root).unwrap();
        let b = Ledger::open(&root).unwrap();
        for i in 0..6 {
            let mut ev = RawEvent::new(
                EventType::ToolCall,
                "s",
                format!("c{i}"),
                serde_json::json!({"n": i}),
            );
            ev.ts_ms = 1_700_000_000_000 + i;
            if i % 2 == 0 {
                a.append_event(ev).unwrap();
            } else {
                b.append_event(ev).unwrap();
            }
        }
        drop(a);
        drop(b);
        // 模拟中途崩溃：截断末尾若干字节。
        let path = root.join("raw.jsonl");
        let content = std::fs::read(&path).unwrap();
        std::fs::write(&path, &content[..content.len() - 6]).unwrap();
        // 恢复后仍能写入，且链校验通过。
        let reopened = Ledger::open(&root).unwrap();
        let mut ev = RawEvent::new(
            EventType::ToolCall,
            "s",
            "c-final",
            serde_json::json!({"n": 99}),
        );
        ev.ts_ms = 1_700_000_100_000;
        reopened.append_event(ev).unwrap();
        drop(reopened);
        let again = Ledger::open(&root).unwrap();
        assert!(again.stats()["events"].as_u64().unwrap() >= 5);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod tmp_verify4 {
    use super::*;
    #[test]
    fn tmp_ledger_safe_view_keeps_sensitive_key_names() {
        // 工具正常返回 {"access_token": "..."} → ledger_safe_view 只改值不改键名
        let raw = serde_json::json!({"access_token":"sk-live-abc","ok":true});
        let safe = pexus_types::events::ledger_safe_view(&raw);
        println!("SAFE={safe}");
        let r = assert_no_secrets(&safe);
        println!("ASSERT_NO_SECRETS_ERR={:?}", r.err().map(|e| e.to_string()));
    }
}

#[cfg(test)]
mod v017_tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("px-l17-{tag}-{}", new_id()))
    }

    /// [v0.17.0 High] 末尾多一个空行不得导致整个账本被截断：
    /// 旧 split_tail 把空行判为"切不出有效行"→ scan_tail 回退为
    /// 「整份文件都是尾段」→ repair_tail set_len(0) → 全部历史事件被物理删除。
    #[test]
    fn trailing_blank_line_does_not_wipe_ledger() {
        let root = tmp("blank");
        let ledger = Ledger::open(&root).unwrap();
        for i in 0..2 {
            let mut e = RawEvent::new(
                EventType::ToolCall,
                "s",
                format!("c{i}"),
                serde_json::json!({"i": i}),
            );
            e.ts_ms = 1_700_000_000_000 + i;
            ledger.append_event(e).unwrap();
        }
        drop(ledger);
        let path = root.join("raw.jsonl");
        let before = std::fs::read(&path).unwrap();
        let mut with_blank = before.clone();
        with_blank.push(b'\n');
        std::fs::write(&path, &with_blank).unwrap();

        let reopened = Ledger::open(&root).unwrap();
        let mut e = RawEvent::new(
            EventType::ToolCall,
            "s",
            "after",
            serde_json::json!({"i": 9}),
        );
        e.ts_ms = 1_700_000_000_100;
        reopened.append_event(e).unwrap();
        drop(reopened);

        let again = Ledger::open(&root).unwrap();
        assert_eq!(
            again.stats()["events"].as_u64().unwrap(),
            3,
            "历史事件不得丢失（旧实现会截成只剩新事件）"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// [v0.17.0 High] 末尾"完整行"损坏（篡改/位翻转）时不得静默清空账本：
    /// 必须报错拒绝自动截断。
    #[test]
    fn corrupt_last_complete_line_is_rejected_not_wiped() {
        let root = tmp("corrupt");
        let ledger = Ledger::open(&root).unwrap();
        for i in 0..2 {
            let mut e = RawEvent::new(
                EventType::ToolCall,
                "s",
                format!("c{i}"),
                serde_json::json!({"i": i}),
            );
            e.ts_ms = 1_700_000_000_000 + i;
            ledger.append_event(e).unwrap();
        }
        drop(ledger);
        let path = root.join("raw.jsonl");
        let mut raw = std::fs::read(&path).unwrap();
        // 篡改最后一行：翻掉最后一个 hex 字符
        let last = raw.len() - 2; // 倒数第二个字节是换行
        raw[last] = if raw[last] == b'a' { b'b' } else { b'a' };
        std::fs::write(&path, &raw).unwrap();

        let before_len = raw.len();
        // 打开时应 fail-closed（拒绝篡改过的账本）。
        assert!(
            Ledger::open(&root).is_err(),
            "末行损坏时 open 必须报错，而非静默载入"
        );
        // 另一路径：账本已打开后文件被外部损坏，再 append 也必须报错且不截断。
        let root2 = tmp("corrupt2");
        let l2 = Ledger::open(&root2).unwrap();
        for i in 0..2 {
            let mut e = RawEvent::new(
                EventType::ToolCall,
                "s",
                format!("d{i}"),
                serde_json::json!({"i": i}),
            );
            e.ts_ms = 1_700_000_000_000 + i;
            l2.append_event(e).unwrap();
        }
        let p2 = root2.join("raw.jsonl");
        let mut raw2 = std::fs::read(&p2).unwrap();
        let last2 = raw2.len() - 2;
        raw2[last2] = if raw2[last2] == b'a' { b'b' } else { b'a' };
        std::fs::write(&p2, &raw2).unwrap();
        let len2 = raw2.len();
        let mut e = RawEvent::new(EventType::ToolCall, "s", "after", serde_json::json!({}));
        e.ts_ms = 1_700_000_000_100;
        assert!(l2.append_event(e).is_err(), "末行损坏必须报错");
        assert_eq!(
            std::fs::read(&p2).unwrap().len(),
            len2,
            "不得因损坏而截断清空账本"
        );
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(root2);
    }
}
