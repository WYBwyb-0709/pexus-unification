//! Ledger 的可替换 SQLite 存储实现。
//!
//! 默认实现是加密 JSONL + 内存因果索引；本模块提供同样的 append-only + 哈希链语义，
//! 但把原始事件落到 SQLite（WAL、事务、索引）。存储实现可替换，格式契约不变。

use std::path::Path;
use std::time::Duration;

use pexus_types::events::{event_hash, RawEvent};
use pexus_types::{PexusError, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

/// 基于 SQLite 的原始事件存储。
///
/// Connection 用 Mutex 保护：rusqlite 的 Connection 非 Sync，写事务需要 &mut，
/// 且多 writer 共享时必须串行化，避免基于同一旧尾部校验后互相覆盖。[gpt-5.5 审查 #7]
pub struct SqliteEventStore {
    conn: parking_lot::Mutex<Connection>,
}

impl SqliteEventStore {
    /// 打开（或创建）SQLite 账本文件，建立表与索引。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path.as_ref())
            .map_err(|e| PexusError::Io(format!("打开 SQLite 账本失败: {e}")))?;
        // 多 writer 场景下等待锁而非立即失败（文件账本可能被多进程打开）。[gpt-5.5 审查 #7]
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| PexusError::Io(format!("设置 SQLite 忙等待失败: {e}")))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS raw_events (
               seq INTEGER PRIMARY KEY AUTOINCREMENT,
               event_id TEXT NOT NULL UNIQUE,
               correlation_id TEXT NOT NULL,
               causation_id TEXT NOT NULL,
               parent_span TEXT,
               prev_hash TEXT NOT NULL,
               hash TEXT NOT NULL,
               payload TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_raw_causation ON raw_events(causation_id);
             CREATE INDEX IF NOT EXISTS idx_raw_correlation ON raw_events(correlation_id);",
        )
        .map_err(|e| PexusError::Io(format!("初始化 SQLite 账本失败: {e}")))?;
        Ok(Self {
            conn: parking_lot::Mutex::new(conn),
        })
    }

    /// 内存数据库，便于测试与嵌入场景。
    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|e| PexusError::Io(format!("创建内存账本失败: {e}")))?;
        conn.execute_batch(
            "CREATE TABLE raw_events (
               seq INTEGER PRIMARY KEY AUTOINCREMENT,
               event_id TEXT NOT NULL UNIQUE,
               correlation_id TEXT NOT NULL,
               causation_id TEXT NOT NULL,
               parent_span TEXT,
               prev_hash TEXT NOT NULL,
               hash TEXT NOT NULL,
               payload TEXT NOT NULL
             );",
        )
        .map_err(|e| PexusError::Io(format!("初始化内存账本失败: {e}")))?;
        Ok(Self {
            conn: parking_lot::Mutex::new(conn),
        })
    }

    /// 校验事件在哈希链中的位置并规范化 hash：
    /// - genesis（首条）必须以空 prev_hash 起始，防止伪造起点。[gpt-5.5 审查 #6]
    /// - 非空 event.hash 必须等于按 prev_hash + 内容重算的值，防止篡改后入库。[gpt-5.5 审查 #6]
    /// 返回应入库的规范 hash。
    fn checked_hash(prev: Option<&str>, event: &RawEvent) -> Result<String> {
        match prev {
            None if !event.prev_hash.is_empty() => {
                return Err(PexusError::Causation(
                    "账本首事件 prev_hash 必须为空".into(),
                ));
            }
            Some(h) if event.prev_hash != h => {
                return Err(PexusError::Causation("SQLite 账本哈希链断裂".into()));
            }
            _ => {}
        }
        let expected = event_hash(&event.prev_hash, event);
        if !event.hash.is_empty() && event.hash != expected {
            return Err(PexusError::Contract(format!(
                "事件 {} hash 与内容不符（疑似篡改）",
                event.event_id
            )));
        }
        Ok(expected)
    }

    /// 事务化追加单条事件。哈希链断裂时拒绝。
    pub fn append(&self, event: &RawEvent) -> Result<()> {
        // Immediate 事务 + Mutex 串行化：多 writer 不会基于同一旧尾部校验后互相覆盖。[gpt-5.5 审查 #7]
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| PexusError::Io(format!("开启事务失败: {e}")))?;
        let last: Option<String> = tx
            .query_row(
                "SELECT hash FROM raw_events ORDER BY seq DESC LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| PexusError::Io(format!("查询末条事件失败: {e}")))?;
        let canonical_hash = Self::checked_hash(last.as_deref(), event)?;
        // payload 中的 hash 同步为规范值，保证 DB 列与 payload 反序列化结果一致。[gpt-5.5 审查 #6]
        let mut stored = event.clone();
        stored.hash = canonical_hash.clone();
        let payload = serde_json::to_string(&stored)
            .map_err(|e| PexusError::Serialization(format!("序列化事件失败: {e}")))?;
        tx.execute(
            "INSERT INTO raw_events
             (event_id, correlation_id, causation_id, parent_span, prev_hash, hash, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                event.event_id,
                event.correlation_id,
                event.causation_id,
                event.parent_span,
                event.prev_hash,
                canonical_hash,
                payload,
            ],
        )
        .map_err(|e| PexusError::Io(format!("写入事件失败: {e}")))?;
        tx.commit()
            .map_err(|e| PexusError::Io(format!("提交事务失败: {e}")))
    }

    /// 批量追加（单事务，任一条失败整体回滚）。
    pub fn append_batch(&self, events: &[RawEvent]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| PexusError::Io(format!("开启事务失败: {e}")))?;
        let mut prev: Option<String> = tx
            .query_row(
                "SELECT hash FROM raw_events ORDER BY seq DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| PexusError::Io(format!("查询末条事件失败: {e}")))?;
        // 计算好的规范 hash 列表：事件中 hash 为空时用重算值补齐，保证链可校验。
        let mut canonical: Vec<String> = Vec::with_capacity(events.len());
        for event in events {
            let h = Self::checked_hash(prev.as_deref(), event)?;
            canonical.push(h.clone());
            prev = Some(h);
        }
        for (event, hash) in events.iter().zip(canonical.iter()) {
            let mut stored = event.clone();
            stored.hash = hash.clone();
            let payload = serde_json::to_string(&stored)
                .map_err(|e| PexusError::Serialization(format!("序列化事件失败: {e}")))?;
            tx.execute(
                "INSERT INTO raw_events
                 (event_id, correlation_id, causation_id, parent_span, prev_hash, hash, payload)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    event.event_id,
                    event.correlation_id,
                    event.causation_id,
                    event.parent_span,
                    event.prev_hash,
                    hash,
                    payload,
                ],
            )
            .map_err(|e| PexusError::Io(format!("批量写入失败: {e}")))?;
        }
        tx.commit()
            .map_err(|e| PexusError::Io(format!("提交批量事务失败: {e}")))
    }

    fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawEvent> {
        let payload: String = row.get(7)?;
        serde_json::from_str(&payload).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(e))
        })
    }

    pub fn count(&self) -> Result<usize> {
        let conn = self.conn.lock();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM raw_events", [], |r| r.get(0))
            .map_err(|e| PexusError::Io(format!("统计事件失败: {e}")))?;
        Ok(n as usize)
    }

    pub fn all(&self) -> Result<Vec<RawEvent>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare("SELECT seq, event_id, correlation_id, causation_id, parent_span, prev_hash, hash, payload FROM raw_events ORDER BY seq")
            .map_err(|e| PexusError::Io(format!("查询事件失败: {e}")))?;
        let rows = stmt
            .query_map([], Self::decode)
            .map_err(|e| PexusError::Io(format!("查询事件失败: {e}")))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| PexusError::Io(format!("读取事件失败: {e}")))
    }

    pub fn by_causation(&self, causation_id: &str) -> Result<Vec<RawEvent>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare("SELECT seq, event_id, correlation_id, causation_id, parent_span, prev_hash, hash, payload FROM raw_events WHERE causation_id = ?1 ORDER BY seq")
            .map_err(|e| PexusError::Io(format!("查询因果失败: {e}")))?;
        let rows = stmt
            .query_map(params![causation_id], Self::decode)
            .map_err(|e| PexusError::Io(format!("查询因果失败: {e}")))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| PexusError::Io(format!("读取因果事件失败: {e}")))
    }

    pub fn by_correlation(&self, correlation_id: &str) -> Result<Vec<RawEvent>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare("SELECT seq, event_id, correlation_id, causation_id, parent_span, prev_hash, hash, payload FROM raw_events WHERE correlation_id = ?1 ORDER BY seq")
            .map_err(|e| PexusError::Io(format!("查询关联失败: {e}")))?;
        let rows = stmt
            .query_map(params![correlation_id], Self::decode)
            .map_err(|e| PexusError::Io(format!("查询关联失败: {e}")))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| PexusError::Io(format!("读取关联事件失败: {e}")))
    }

    /// 校验整条链的完整性：相邻指针连续 + 每个 hash 与内容重算值一致。
    /// 后者可检测写入后 payload 被直接篡改（绕过 append 校验）的场景。[gpt-5.5 审查 #6]
    pub fn verify_chain(&self) -> Result<bool> {
        // [v0.3.0 #L2] 先校验 DB 的 hash 列与 payload 内 hash 一致，
        // 否则直接篡改 DB 列（payload 不变）可绕过下方的内容重算校验。
        {
            let conn = self.conn.lock();
            let mut stmt = conn
                .prepare("SELECT hash, payload FROM raw_events ORDER BY seq")
                .map_err(|e| PexusError::Io(format!("校验 hash 列失败: {e}")))?;
            let rows = stmt
                .query_map([], |r| {
                    let col_hash: String = r.get(0)?;
                    let payload: String = r.get(1)?;
                    Ok((col_hash, payload))
                })
                .map_err(|e| PexusError::Io(format!("读取 hash 列失败: {e}")))?;
            for row in rows {
                let (col_hash, payload) =
                    row.map_err(|e| PexusError::Io(format!("解析 hash 列失败: {e}")))?;
                let decoded: RawEvent = serde_json::from_str(&payload)
                    .map_err(|e| PexusError::Serialization(format!("校验 payload 失败: {e}")))?;
                if decoded.hash != col_hash {
                    return Ok(false);
                }
            }
        }
        let events = self.all()?;
        if events.is_empty() {
            return Ok(true);
        }
        // genesis 校验
        if !events[0].prev_hash.is_empty() {
            return Ok(false);
        }
        for (i, event) in events.iter().enumerate() {
            if event_hash(&event.prev_hash, event) != event.hash {
                return Ok(false);
            }
            if i > 0 && event.prev_hash != events[i - 1].hash {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pexus_types::events::CausationContext;
    use pexus_types::Mode;

    fn event(tag: &str, prev: &str) -> RawEvent {
        let mut ctx = CausationContext::root("session", Mode::Standard);
        ctx.correlation_id = "corr".into();
        let mut e = RawEvent::new(
            pexus_types::events::EventType::ToolCall,
            "session",
            "corr",
            serde_json::json!({"tag": tag}),
        )
        .inherit(&ctx);
        e.prev_hash = prev.to_string();
        e.hash = event_hash(prev, &e);
        e
    }

    #[test]
    fn append_and_query() {
        let store = SqliteEventStore::in_memory().unwrap();
        let a = event("a", "");
        let b = event("b", &a.hash); // 真实链式 hash
        store.append(&a).unwrap();
        store.append(&b).unwrap();
        assert_eq!(store.count().unwrap(), 2);
        assert!(store.verify_chain().unwrap());
        assert_eq!(store.all().unwrap().len(), 2);
        assert_eq!(store.by_correlation("corr").unwrap().len(), 2);
        assert_eq!(store.by_causation(&a.causation_id).unwrap().len(), 1);
    }

    #[test]
    fn broken_chain_rejected() {
        let store = SqliteEventStore::in_memory().unwrap();
        store.append(&event("a", "")).unwrap();
        assert!(store.append(&event("b", "wrong")).is_err());
        assert_eq!(store.count().unwrap(), 1);
    }

    #[test]
    fn genesis_must_start_empty() {
        let store = SqliteEventStore::in_memory().unwrap();
        // 首事件伪造非空 prev_hash 必须被拒绝（防止伪造链起点）。[gpt-5.5 审查 #6]
        assert!(store.append(&event("forged", "some-genesis")).is_err());
        assert_eq!(store.count().unwrap(), 0);
    }

    #[test]
    fn tampered_hash_rejected() {
        let store = SqliteEventStore::in_memory().unwrap();
        let mut a = event("a", "");
        a.hash = "deadbeef".into(); // 篡改 hash 字段，与内容重算值不符
        assert!(store.append(&a).is_err());
        assert_eq!(store.count().unwrap(), 0);
    }

    #[test]
    fn db_hash_column_matches_payload() {
        let store = SqliteEventStore::in_memory().unwrap();
        let a = event("a", "");
        store.append(&a).unwrap();
        let conn = store.conn.lock();
        let mut stmt = conn
            .prepare("SELECT hash, payload FROM raw_events")
            .unwrap();
        let (col_hash, payload): (String, String) =
            stmt.query_row([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let decoded: RawEvent = serde_json::from_str(&payload).unwrap();
        assert_eq!(decoded.hash, col_hash); // DB 列与 payload 内 hash 一致
    }

    /// 回归 [v0.3.0 #L2]：直接篡改 DB 的 hash 列（payload 不变）必须被 verify_chain 检出。
    /// 此前 decode 只读 payload，完全忽略 hash 列，链校验对 DB 列篡改无效。
    #[test]
    fn verify_chain_detects_tampered_hash_column() {
        let store = SqliteEventStore::in_memory().unwrap();
        let a = event("a", "");
        store.append(&a).unwrap();
        // 篡改 DB 的 hash 列，payload 保持原样。
        {
            let conn = store.conn.lock();
            conn.execute("UPDATE raw_events SET hash = 'deadbeef'", [])
                .unwrap();
        }
        assert!(
            !store.verify_chain().unwrap(),
            "DB hash 列被篡改，verify_chain 必须返回 false"
        );
    }

    #[test]
    fn batch_is_atomic() {
        let store = SqliteEventStore::in_memory().unwrap();
        let ok = event("a", "");
        let bad = event("b", "wrong");
        assert!(store.append_batch(&[ok, bad]).is_err());
        assert_eq!(store.count().unwrap(), 0);
    }
}
