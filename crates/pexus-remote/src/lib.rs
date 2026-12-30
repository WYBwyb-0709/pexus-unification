//! # pexus-remote
//!
//! 远端 SSH（§16）。Edge 能力，受 Policy、审批、因果、急停约束。
//! 传输优先纯 Rust russh；本 crate 定义 Transport trait，内置受控 Mock 实现用于测试与离线，
//! 生产已实现基于 russh + russh-sftp 的真实传输内核（见 `russh_transport`）。

pub mod russh_transport;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::external::{RemoteExecResult, RemoteTarget, SyncDirection};
use pexus_types::{new_id, PexusError, Result};

/// [v0.13.0 High] 递归检查 JSON 树是否含密钥材料：敏感键名（不区分大小写）
/// 或常见密钥值模式。keys 与 values 都查，数组递归，深度上限 64 防栈溢出。
///
/// [v0.16.0 Medium] 键名判定复用 `pexus_types::events::is_sensitive_key`，
/// 值级判定复用 `contains_secret_value`——旧实现自带一份更弱的清单
/// （不识别 `ghp_`/`github_pat_`/`AKIA`/`xoxb-`/PEM 私钥块），
/// 导致 `{"note":"ghp_abcdefghijklmnop"}` 能通过同步门禁，
/// 被明文写到远端主机的 ledger-view-*.json → 密钥跨主机泄漏。
fn contains_secret_material(value: &serde_json::Value) -> bool {
    fn walk(v: &serde_json::Value, depth: usize) -> bool {
        if depth > 64 {
            return true; // fail-closed：异常深结构一律拒绝
        }
        match v {
            serde_json::Value::Object(map) => map.iter().any(|(k, child)| {
                pexus_types::events::is_sensitive_key(k)
                    || ["apikey", "credential", "private_key"]
                        .iter()
                        .any(|m| k.to_ascii_lowercase().contains(m))
                    || walk(child, depth + 1)
            }),
            serde_json::Value::Array(items) => items.iter().any(|x| walk(x, depth + 1)),
            serde_json::Value::String(s) => pexus_types::events::contains_secret_value(s),
            _ => false,
        }
    }
    walk(value, 0)
}

/// SSH 传输接口。
pub trait SshTransport: Send + Sync {
    fn connect(&self, target: &RemoteTarget) -> Result<()>;
    fn exec(
        &self,
        target: &RemoteTarget,
        command: &str,
        cwd: Option<&str>,
        timeout_ms: u64,
    ) -> Result<RemoteExecResult>;
    fn file_read(&self, target: &RemoteTarget, path: &str) -> Result<String>;
    fn file_write(&self, target: &RemoteTarget, path: &str, content: &str) -> Result<()>;
    fn file_list(&self, target: &RemoteTarget, path: &str) -> Result<Vec<String>>;
    fn sync(
        &self,
        target: &RemoteTarget,
        direction: SyncDirection,
        view: &serde_json::Value,
    ) -> Result<()>;
    fn disconnect(&self, target: &RemoteTarget) -> Result<()>;
}

/// 受控 Mock 传输：不发起真实网络，用于测试与离线演示。
pub struct MockTransport;

impl SshTransport for MockTransport {
    fn connect(&self, _: &RemoteTarget) -> Result<()> {
        Ok(())
    }
    fn exec(
        &self,
        target: &RemoteTarget,
        command: &str,
        _: Option<&str>,
        _: u64,
    ) -> Result<RemoteExecResult> {
        Ok(RemoteExecResult {
            stdout: format!("mock: {command}"),
            stderr: String::new(),
            exit_code: 0,
            duration_ms: 0,
            truncated: false,
            remote_host: target.id.clone(),
        })
    }
    fn file_read(&self, _: &RemoteTarget, path: &str) -> Result<String> {
        Ok(format!("mock content of {path}"))
    }
    fn file_write(&self, _: &RemoteTarget, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
    fn file_list(&self, _: &RemoteTarget, _: &str) -> Result<Vec<String>> {
        Ok(vec![])
    }
    fn sync(&self, _: &RemoteTarget, _: SyncDirection, _: &serde_json::Value) -> Result<()> {
        Ok(())
    }
    fn disconnect(&self, _: &RemoteTarget) -> Result<()> {
        Ok(())
    }
}

/// 连接状态。
#[derive(Debug, Clone)]
struct Connection {
    connected_at: Instant,
    last_used: Instant,
}

/// 远程执行审批器。
pub trait RemoteApprover: Send + Sync {
    fn approve_exec(&self, target: &RemoteTarget, command: &str) -> Result<bool>;
    fn approve_write(&self, target: &RemoteTarget, path: &str) -> Result<bool>;
}

/// Remote Manager。
pub struct RemoteManager {
    targets: RwLock<BTreeMap<String, RemoteTarget>>,
    connections: RwLock<BTreeMap<String, Connection>>,
    transport: Arc<dyn SshTransport>,
    approver: Option<Arc<dyn RemoteApprover>>,
    event_sink: RwLock<Option<Arc<dyn Fn(RawEvent) + Send + Sync>>>,
    halted: RwLock<bool>,
}

impl RemoteManager {
    pub fn new(transport: Arc<dyn SshTransport>) -> Self {
        Self {
            targets: RwLock::new(BTreeMap::new()),
            connections: RwLock::new(BTreeMap::new()),
            transport,
            approver: None,
            event_sink: RwLock::new(None),
            halted: RwLock::new(false),
        }
    }

    pub fn with_approver(mut self, approver: Arc<dyn RemoteApprover>) -> Self {
        self.approver = Some(approver);
        self
    }

    pub fn set_event_sink(&self, sink: Arc<dyn Fn(RawEvent) + Send + Sync>) {
        *self.event_sink.write() = Some(sink);
    }

    fn emit(&self, event_type: EventType, ctx: &CausationContext, payload: serde_json::Value) {
        if let Some(sink) = self.event_sink.read().clone() {
            let mut event =
                RawEvent::new(event_type, &ctx.session, &ctx.correlation_id, payload).inherit(ctx);
            event = event.with_remote(&ctx.remote_host.clone().unwrap_or_default());
            if ctx.remote_span {
                // remote_span 标记通过 parent_span 保留因果边
            }
            sink(event);
        }
    }

    pub fn add_target(&self, target: RemoteTarget) -> Result<()> {
        target.validate()?;
        if target.allow_agent_forwarding || target.allow_port_forwarding {
            return Err(PexusError::Permission("默认禁止 agent/端口转发".into()));
        }
        if target.auth_method == "password" {
            return Err(PexusError::Permission(
                "密码认证默认禁用，需显式审批后开启".into(),
            ));
        }
        self.targets.write().insert(target.id.clone(), target);
        Ok(())
    }

    pub fn targets(&self) -> Vec<RemoteTarget> {
        self.targets.read().values().cloned().collect()
    }

    fn target(&self, id: &str) -> Result<RemoteTarget> {
        self.targets
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| PexusError::NotFound(format!("远端主机不存在: {id}")))
    }

    fn ensure_connected(&self, target: &RemoteTarget, ctx: &CausationContext) -> Result<()> {
        // [v0.11.0 Medium] 原实现先 read() 判定存在再 write().get_mut().unwrap()，
        // 两次加锁之间并发 disconnect/sweep_idle 可移除条目 → panic。
        // 合并为单个 write 临界区，存在则原地更新时间戳，无需 unwrap。
        {
            let mut connections = self.connections.write();
            if let Some(conn) = connections.get_mut(&target.id) {
                conn.last_used = Instant::now();
                return Ok(());
            }
        }
        self.transport.connect(target)?;
        self.connections.write().insert(
            target.id.clone(),
            Connection {
                connected_at: Instant::now(),
                last_used: Instant::now(),
            },
        );
        let mut c = ctx.clone();
        c.remote_host = Some(target.id.clone());
        self.emit(
            EventType::RemoteConnect,
            &c,
            serde_json::json!({"target": target.id}),
        );
        Ok(())
    }

    /// 远程执行：继承 correlation_id，命令白名单，写 Ledger。
    pub fn exec(
        &self,
        target_id: &str,
        command: &str,
        cwd: Option<&str>,
        timeout_ms: u64,
        ctx: &CausationContext,
    ) -> Result<RemoteExecResult> {
        if *self.halted.read() {
            return Err(PexusError::Halted("急停期间禁止远程执行".into()));
        }
        let target = self.target(target_id)?;
        if !target.command_allowed(command) {
            return Err(PexusError::Permission("命令不在白名单".into()));
        }
        // [v0.13.0 Critical] cwd 会被裸拼进 `cd {cwd} && {command}`，
        // 必须拒绝 shell 元字符（否则 `/tmp; id #` 可绕过命令白名单）。
        if let Some(cwd) = cwd {
            const SHELL_META: &[u8] = b";|&$<>`\"'\n\r\t\\ ";
            if cwd
                .bytes()
                .any(|b| SHELL_META.contains(&b) || b.is_ascii_control())
            {
                return Err(PexusError::Permission(
                    "工作目录含 shell 元字符，已拒绝".into(),
                ));
            }
        }
        if command.trim_start().starts_with("sudo") {
            return Err(PexusError::Permission("默认禁止 sudo".into()));
        }
        if let Some(approver) = &self.approver {
            if !approver.approve_exec(&target, command)? {
                return Err(PexusError::Policy("远程执行审批未通过".into()));
            }
        }
        self.ensure_connected(&target, ctx)?;
        let mut result = self.transport.exec(&target, command, cwd, timeout_ms)?;
        if result.duration_ms == 0 {
            result.duration_ms = 1;
        }
        let mut c = ctx.clone();
        c.remote_host = Some(target.id.clone());
        c.remote_span = true;
        self.emit(
            EventType::RemoteExec,
            &c,
            serde_json::json!({
                "target": target.id, "command": command, "exit_code": result.exit_code,
            }),
        );
        Ok(result)
    }

    /// [v0.16.0 Medium] 远程路径必须落在 `workspace_root` 内。
    ///
    /// 旧实现把 `path` 原样透传给 SFTP，`workspace_root` 只在 `sync()` 里用到
    /// → file_read/file_write/file_list 可读 `/etc/shadow`、写
    /// `~/.ssh/authorized_keys`。这里做词法归一 + 越界拒绝（远端为 POSIX 主机）。
    fn resolve_remote_path(target: &RemoteTarget, path: &str) -> Result<String> {
        let root = target.workspace_root.trim();
        if root.is_empty() {
            return Err(PexusError::Config(
                "远端目标未配置 workspace_root，拒绝文件访问".into(),
            ));
        }
        if path.contains('\0') {
            return Err(PexusError::Permission("路径含空字节".into()));
        }
        // 词法归一：拼接 root 后消解 `.`/`..`，不触碰远端文件系统（避免 TOCTOU）。
        let joined = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("{}/{}", root.trim_end_matches('/'), path)
        };
        let mut parts: Vec<&str> = Vec::new();
        for seg in joined.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    // 越出 root → 拒绝（不得静默截断到 root，那会读到意外文件）。
                    if parts.len() <= root.split('/').filter(|s| !s.is_empty()).count() {
                        return Err(PexusError::Permission(format!(
                            "路径越出 workspace_root: {path}"
                        )));
                    }
                    parts.pop();
                }
                s => parts.push(s),
            }
        }
        let normalized = format!("/{}", parts.join("/"));
        let root_norm = {
            let mut r: Vec<&str> = Vec::new();
            for seg in root.split('/') {
                match seg {
                    "" | "." => {}
                    ".." => {
                        r.pop();
                    }
                    s => r.push(s),
                }
            }
            format!("/{}", r.join("/"))
        };
        if normalized != root_norm && !normalized.starts_with(&format!("{root_norm}/")) {
            return Err(PexusError::Permission(format!(
                "路径越出 workspace_root: {path}"
            )));
        }
        Ok(normalized)
    }

    pub fn file_read(&self, target_id: &str, path: &str, ctx: &CausationContext) -> Result<String> {
        // [v0.16.0] 急停期间禁止一切远端访问（旧实现只有 exec 查 halted）。
        if *self.halted.read() {
            return Err(PexusError::Halted("急停期间禁止远程文件读取".into()));
        }
        let target = self.target(target_id)?;
        let resolved = Self::resolve_remote_path(&target, path)?;
        self.ensure_connected(&target, ctx)?;
        self.transport.file_read(&target, &resolved)
    }

    /// 远程文件写入视为 fs:write 高风险，需审批。
    ///
    /// [v0.16.0 Medium] 审批改为**强制**：旧实现审批仅在配置了 approver 时
    /// 执行（`Option`），而生产装配未设置任何 approver → 高风险写入完全无闸门。
    /// 现在无 approver 即拒绝（fail-closed）。
    #[allow(clippy::too_many_arguments)]
    pub fn file_write(
        &self,
        target_id: &str,
        path: &str,
        content: &str,
        ctx: &CausationContext,
    ) -> Result<()> {
        // [v0.16.0] 急停期间禁止一切远端写入。
        if *self.halted.read() {
            return Err(PexusError::Halted("急停期间禁止远程文件写入".into()));
        }
        let target = self.target(target_id)?;
        let resolved = Self::resolve_remote_path(&target, path)?;
        // [v0.16.0] 审批强制：无 approver 即拒绝，不得静默放行高风险写入。
        let approver = self
            .approver
            .as_ref()
            .ok_or_else(|| PexusError::Policy("远程写入未配置审批通道，拒绝执行".into()))?;
        if !approver.approve_write(&target, &resolved)? {
            return Err(PexusError::Policy("远程写入审批未通过".into()));
        }
        self.ensure_connected(&target, ctx)?;
        self.transport.file_write(&target, &resolved, content)
    }

    pub fn file_list(
        &self,
        target_id: &str,
        path: &str,
        ctx: &CausationContext,
    ) -> Result<Vec<String>> {
        // [v0.16.0] 急停期间禁止一切远端访问。
        if *self.halted.read() {
            return Err(PexusError::Halted("急停期间禁止远程目录列举".into()));
        }
        let target = self.target(target_id)?;
        let resolved = Self::resolve_remote_path(&target, path)?;
        self.ensure_connected(&target, ctx)?;
        self.transport.file_list(&target, &resolved)
    }

    /// Ledger 同步仅同步脱敏视图，不同步原始密钥。
    pub fn sync(
        &self,
        target_id: &str,
        direction: SyncDirection,
        view: &serde_json::Value,
        ctx: &CausationContext,
    ) -> Result<()> {
        // [v0.13.0 High] 递归扫描整棵 JSON 树：旧版只查顶层 secrets，
        // `{"a":{"secrets":"sk-live"}}` 会把密钥原文写到远端。
        if contains_secret_material(view) {
            return Err(PexusError::Contract("禁止同步含密钥的原始账本".into()));
        }
        let target = self.target(target_id)?;
        if !target.sync_ledger {
            return Err(PexusError::Permission("该主机未开启账本同步".into()));
        }
        self.ensure_connected(&target, ctx)?;
        self.transport.sync(&target, direction, view)?;
        let mut c = ctx.clone();
        c.remote_host = Some(target.id.clone());
        self.emit(
            EventType::RemoteSync,
            &c,
            serde_json::json!({"target": target.id,"direction": direction}),
        );
        Ok(())
    }

    pub fn disconnect(&self, target_id: &str, ctx: &CausationContext) -> Result<()> {
        let target = self.target(target_id)?;
        self.transport.disconnect(&target)?;
        self.connections.write().remove(target_id);
        let mut c = ctx.clone();
        c.remote_host = Some(target.id.clone());
        self.emit(
            EventType::RemoteDisconnect,
            &c,
            serde_json::json!({"target": target.id}),
        );
        Ok(())
    }

    /// 急停：立即断开所有远程会话，进行中命令标待终止。
    pub fn halt(&self, ctx: &CausationContext) -> Result<usize> {
        *self.halted.write() = true;
        let ids: Vec<String> = self.connections.read().keys().cloned().collect();
        for id in &ids {
            let _ = self.disconnect(id, ctx);
        }
        Ok(ids.len())
    }

    pub fn resume(&self) {
        *self.halted.write() = false;
    }

    /// 连接池：空闲 5 分钟关闭。
    pub fn sweep_idle(&self, ctx: &CausationContext) -> usize {
        let idle: Vec<String> = self
            .connections
            .read()
            .iter()
            .filter(|(_, c)| c.last_used.elapsed() >= Duration::from_secs(300))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &idle {
            let _ = self.disconnect(id, ctx);
        }
        idle.len()
    }

    pub fn connections(&self) -> Vec<String> {
        self.connections.read().keys().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> RemoteTarget {
        RemoteTarget {
            id: "dev-box".into(),
            host: "dev.example.com".into(),
            port: 22,
            user: "me".into(),
            auth_method: "key".into(),
            key_ref: Some("keyring://pexus/ssh/dev-box".into()),
            known_hosts: "~/.ssh/known_hosts".into(),
            strict_host_key: true,
            allowed_commands: vec!["git".into(), "ls".into()],
            allow_agent_forwarding: false,
            allow_port_forwarding: false,
            workspace_root: "/home/me/work".into(),
            sync_ledger: true,
        }
    }

    struct ApproveAll;
    impl RemoteApprover for ApproveAll {
        fn approve_exec(&self, _: &RemoteTarget, _: &str) -> Result<bool> {
            Ok(true)
        }
        fn approve_write(&self, _: &RemoteTarget, _: &str) -> Result<bool> {
            Ok(true)
        }
    }

    #[test]
    fn connect_exec_and_ledger() {
        let m = RemoteManager::new(Arc::new(MockTransport)).with_approver(Arc::new(ApproveAll));
        m.add_target(target()).unwrap();
        let ctx = CausationContext::root("s", pexus_types::Mode::Standard);
        let r = m.exec("dev-box", "git status", None, 5_000, &ctx).unwrap();
        assert_eq!(r.exit_code, 0);
        assert!(m.connections().contains(&"dev-box".to_string()));
        m.disconnect("dev-box", &ctx).unwrap();
        assert!(m.connections().is_empty());
    }

    #[test]
    fn rejects_forwarding_and_password() {
        let m = RemoteManager::new(Arc::new(MockTransport));
        let mut t = target();
        t.allow_agent_forwarding = true;
        assert!(m.add_target(t).is_err());
        let mut t2 = target();
        t2.auth_method = "password".into();
        t2.key_ref = None;
        assert!(m.add_target(t2).is_err());
    }

    #[test]
    fn command_whitelist_and_sudo() {
        let m = RemoteManager::new(Arc::new(MockTransport)).with_approver(Arc::new(ApproveAll));
        m.add_target(target()).unwrap();
        let ctx = CausationContext::default();
        assert!(m.exec("dev-box", "rm -rf /", None, 1000, &ctx).is_err());
        assert!(m.exec("dev-box", "sudo git", None, 1000, &ctx).is_err());
    }

    /// [v0.13.0 High] sync 只查顶层 `secrets`：嵌套对象里的密钥原文会被
    /// 写到远端。必须对整棵 JSON 树递归扫描敏感键名与值模式。
    #[test]
    fn sync_rejects_nested_secret_keys() {
        let m = RemoteManager::new(Arc::new(MockTransport)).with_approver(Arc::new(ApproveAll));
        m.add_target(target()).unwrap();
        let ctx = CausationContext::default();
        let nested = serde_json::json!({"a": {"secrets": "sk-live-xxx"}});
        assert!(m
            .sync("dev-box", SyncDirection::Push, &nested, &ctx)
            .is_err());
        let deep = serde_json::json!({"events": [{"api_key": "xyz"}]});
        assert!(m.sync("dev-box", SyncDirection::Push, &deep, &ctx).is_err());
        // 正常视图放行。
        assert!(m
            .sync(
                "dev-box",
                SyncDirection::Push,
                &serde_json::json!({"events": []}),
                &ctx
            )
            .is_ok());
    }

    /// [v0.13.0 Critical] exec 首 token 白名单 + cwd 裸拼 shell → 注入：
    /// `exec("dev-box", "git status", Some("/tmp; id #"))` 会执行 id。
    /// 命令与 cwd 均须拒绝 shell 元字符。
    #[test]
    fn exec_rejects_shell_metacharacters_in_command_and_cwd() {
        let m = RemoteManager::new(Arc::new(MockTransport)).with_approver(Arc::new(ApproveAll));
        m.add_target(target()).unwrap();
        let ctx = CausationContext::default();
        assert!(m
            .exec("dev-box", "git status; id", None, 1000, &ctx)
            .is_err());
        assert!(m
            .exec("dev-box", "git status", Some("/tmp; id #"), 1000, &ctx)
            .is_err());
        assert!(m
            .exec("dev-box", "git status", Some("/home/me/work"), 1000, &ctx)
            .is_ok());
    }

    #[test]
    fn halt_disconnects() {
        let m = RemoteManager::new(Arc::new(MockTransport)).with_approver(Arc::new(ApproveAll));
        m.add_target(target()).unwrap();
        let ctx = CausationContext::default();
        m.exec("dev-box", "ls", None, 1000, &ctx).unwrap();
        assert_eq!(m.halt(&ctx).unwrap(), 1);
        assert!(m.exec("dev-box", "ls", None, 1000, &ctx).is_err());
    }
}

#[cfg(test)]
mod v016_tests {
    use super::*;

    struct ApproveAll;
    impl RemoteApprover for ApproveAll {
        fn approve_exec(&self, _: &RemoteTarget, _: &str) -> Result<bool> {
            Ok(true)
        }
        fn approve_write(&self, _: &RemoteTarget, _: &str) -> Result<bool> {
            Ok(true)
        }
    }

    fn target() -> RemoteTarget {
        RemoteTarget {
            id: "dev".into(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            auth_method: "key".into(),
            key_ref: Some("keyring://x".into()),
            known_hosts: "~/.ssh/known_hosts".into(),
            strict_host_key: true,
            allowed_commands: vec!["git".into()],
            allow_agent_forwarding: false,
            allow_port_forwarding: false,
            workspace_root: "/home/me/work".into(),
            sync_ledger: true,
        }
    }

    /// [v0.16.0 Medium] 远端文件路径必须落在 workspace_root 内：
    /// 旧实现把 path 原样透传给 SFTP → 可读 /etc/shadow、写 ~/.ssh/authorized_keys。
    #[test]
    fn remote_paths_must_stay_within_workspace_root() {
        let t = target();
        for bad in [
            "/etc/shadow",
            "../../../etc/passwd",
            "/home/me/work/../../../root/.ssh/authorized_keys",
            "..",
            "a/../../b",
        ] {
            assert!(
                RemoteManager::resolve_remote_path(&t, bad).is_err(),
                "应拒绝越界路径: {bad}"
            );
        }
        // root 内与 root 本身必须放行。
        assert_eq!(
            RemoteManager::resolve_remote_path(&t, "/home/me/work").unwrap(),
            "/home/me/work"
        );
        assert_eq!(
            RemoteManager::resolve_remote_path(&t, "sub/file.txt").unwrap(),
            "/home/me/work/sub/file.txt"
        );
        assert_eq!(
            RemoteManager::resolve_remote_path(&t, "./sub/../f.txt").unwrap(),
            "/home/me/work/f.txt"
        );
    }

    /// [v0.16.0 Medium] 远程写入审批强制：无 approver 即拒绝（fail-closed）。
    /// 生产装配未设置 approver，旧实现因此对高风险写入完全无闸门。
    #[test]
    fn remote_write_without_approver_is_denied() {
        let m = RemoteManager::new(Arc::new(MockTransport));
        let ctx = CausationContext::default();
        let r = m.file_write("dev", "f.txt", "x", &ctx);
        assert!(r.is_err(), "无审批通道时必须拒绝远程写入");
    }

    /// [v0.16.0] 急停期间禁止一切远端文件访问（旧实现只有 exec 查 halted）。
    #[test]
    fn remote_file_ops_are_blocked_after_halt() {
        let m = RemoteManager::new(Arc::new(MockTransport)).with_approver(Arc::new(ApproveAll));
        let ctx = CausationContext::default();
        m.halt(&ctx).unwrap();
        assert!(m.file_read("dev", "/home/me/work/f.txt", &ctx).is_err());
        assert!(m
            .file_write("dev", "/home/me/work/f.txt", "x", &ctx)
            .is_err());
        assert!(m.file_list("dev", "/home/me/work", &ctx).is_err());
    }

    /// [v0.16.0 Medium] 远端同步的密钥检测必须与账本本体一致：
    /// 旧实现不识别 ghp_/github_pat_/AKIA/xoxb-/PEM → 密钥可明文落到远端主机。
    #[test]
    fn remote_sync_blocks_github_and_pem_secrets() {
        assert!(contains_secret_material(&serde_json::json!({
            "note": "ghp_abcdefghijklmnopqrst"
        })));
        assert!(contains_secret_material(&serde_json::json!({
            "note": "github_pat_11ABCDEFG0abcdefghijklmnop"
        })));
        assert!(contains_secret_material(&serde_json::json!({
            "note": "AKIAIOSFODNN7EXAMPLE"
        })));
        assert!(contains_secret_material(&serde_json::json!({
            "note": "-----BEGIN RSA PRIVATE KEY-----\nMIIEow\n-----END RSA PRIVATE KEY-----"
        })));
        // 正常内容不得误报。
        assert!(!contains_secret_material(&serde_json::json!({
            "note": "hello world", "count": 3
        })));
    }
}
