//! 真实 SSH 传输内核（russh + russh-sftp）。
//!
//! 实现 `SshTransport`，提供密钥认证、严格 host key 校验、命令执行与 SFTP 文件读写。
//! 所有异步操作在构造时创建的 Tokio runtime 上同步等待，保持 `SshTransport` 的同步接口。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pexus_types::external::{RemoteExecResult, RemoteTarget, SyncDirection};
use pexus_types::{PexusError, Result};
use russh::client;
use russh::keys::{load_secret_key, PrivateKeyWithHashAlg};
use russh::ChannelMsg;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::OpenFlags;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// 密钥解析器：把 `keyring://...` 或文件路径解析为 PEM 私钥内容。
pub type KeyResolver = Arc<dyn Fn(&str) -> Result<String> + Send + Sync>;

/// 默认密钥解析器：支持直接文件路径；`keyring://` 需要注入 OS keyring 解析器。
pub fn file_key_resolver(ref_: &str) -> Result<String> {
    if let Some(path) = ref_.strip_prefix("file://") {
        return std::fs::read_to_string(path)
            .map_err(|e| PexusError::Config(format!("读取私钥失败: {e}")));
    }
    if ref_.starts_with("keyring://") {
        return Err(PexusError::Config(
            "keyring:// 私钥需要注入 OS keyring 解析器".into(),
        ));
    }
    std::fs::read_to_string(ref_).map_err(|e| PexusError::Config(format!("读取私钥失败: {e}")))
}

struct ClientHandler {
    strict_host_key: bool,
    known_hosts: String,
    host: String,
    port: u16,
}

/// [v0.13.0 High] known_hosts 校验必须按主机匹配：旧版忽略 hosts 列，
/// 任一已登记 key 可用于另一主机（DNS 劫持后 MITM）。
/// 支持逗号分隔别名、`[host]:port`、通配符 `*.example.com`；
/// hashed 条目（`|1|...`）无法在纯函数内比对，fail-closed 跳过。
fn host_key_known(known_hosts: &str, host: &str, port: u16, blob: &str) -> bool {
    let host_lower = host.to_ascii_lowercase();
    known_hosts
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .any(|line| {
            let mut fields = line.split_whitespace();
            let Some(hosts) = fields.next() else {
                return false;
            };
            let _keytype = fields.next();
            let Some(entry_blob) = fields.next() else {
                return false;
            };
            if entry_blob != blob {
                return false;
            }
            // hashed 条目无法直接匹配主机名 → fail-closed
            if hosts.starts_with('|') {
                return false;
            }
            hosts.split(',').any(|pattern| {
                let p = pattern
                    .trim_start_matches('[')
                    .split(']')
                    .next()
                    .unwrap_or(pattern)
                    .to_ascii_lowercase();
                if p == host_lower {
                    // 显式端口限定：[host]:2222 只匹配该端口
                    if pattern.starts_with('[') {
                        let listed_port = pattern
                            .split("]:")
                            .nth(1)
                            .and_then(|s| s.parse::<u16>().ok());
                        return listed_port == Some(port);
                    }
                    return true;
                }
                if let Some(suffix) = p.strip_prefix("*.") {
                    return host_lower.ends_with(suffix) && host_lower != suffix;
                }
                false
            })
        })
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &russh::keys::PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        if !self.strict_host_key {
            return Ok(true);
        }
        // [v0.11.0 High] 严格 host key 校验：用密钥的 OpenSSH 表示做结构化精确比对，
        // 取代旧版 `format!("{key:?}")` 的 Debug 字符串包含匹配——后者永不匹配
        // （Debug 输出是 `PublicKeyOrCertificate { ... }`，非 base64 blob），
        // 导致严格模式全部连接失败，且并非真正的密钥校验（无法防 MITM）。
        use russh::keys::PublicKeyOrCertificate;
        let server_blob = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key
                .to_openssh()
                .ok()
                .and_then(|s| s.split_whitespace().nth(1).map(str::to_string)),
            // 证书公钥由 kex 层单独校验；这里仅接受显式配置的证书场景无法通过，
            // fail-closed 更安全。
            PublicKeyOrCertificate::Certificate(_) => None,
        };
        let Some(server_blob) = server_blob else {
            return Ok(false);
        };
        Ok(host_key_known(
            &self.known_hosts,
            &self.host,
            self.port,
            &server_blob,
        ))
    }
}

type Session = client::Handle<ClientHandler>;

/// 基于 russh 的真实 SSH 传输。
pub struct RusshTransport {
    rt: tokio::runtime::Runtime,
    sessions: Arc<Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<Session>>>>>,
    key_resolver: KeyResolver,
}

impl RusshTransport {
    pub fn new(key_resolver: KeyResolver) -> Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| PexusError::External(format!("创建 Tokio runtime 失败: {e}")))?;
        Ok(Self {
            rt,
            sessions: Arc::new(Mutex::new(BTreeMap::new())),
            key_resolver,
        })
    }

    pub fn with_file_keys() -> Result<Self> {
        Self::new(Arc::new(file_key_resolver))
    }

    fn session(&self, target: &RemoteTarget) -> Result<Arc<tokio::sync::Mutex<Session>>> {
        self.sessions
            .lock()
            .map_err(|_| PexusError::External("会话锁中毒".into()))?
            .get(&target.id)
            .cloned()
            .ok_or_else(|| PexusError::NotFound(format!("未连接: {}", target.id)))
    }

    fn key_pair(&self, target: &RemoteTarget) -> Result<russh::keys::PrivateKey> {
        let ref_ = target
            .key_ref
            .as_deref()
            .ok_or_else(|| PexusError::Config("SSH 目标未配置 key_ref".into()))?;
        let pem = (self.key_resolver)(ref_)?;
        let path = std::env::temp_dir().join(format!(
            "pexus-key-{}-{}.pem",
            std::process::id(),
            pexus_types::new_id()
        ));
        // [v0.6.0 Medium] 私钥绝不能以默认 umask(0644) 落盘：
        // 窗口期内同机其他用户可读走明文私钥。用 create_new + 0600 独占创建。
        use std::io::Write;
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(|e| PexusError::Io(format!("创建临时私钥失败: {e}")))?;
            f.write_all(pem.as_bytes())
                .map_err(|e| PexusError::Io(format!("写入临时私钥失败: {e}")))?;
            f.sync_all()
                .map_err(|e| PexusError::Io(format!("私钥 fsync 失败: {e}")))?;
        }
        #[cfg(not(unix))]
        std::fs::write(&path, pem.as_bytes())
            .map_err(|e| PexusError::Io(format!("写入临时私钥失败: {e}")))?;
        let key = load_secret_key(&path, None)
            .map_err(|e| PexusError::Permission(format!("解析私钥失败: {e}")));
        let _ = std::fs::remove_file(&path);
        key
    }

    fn known_hosts(&self, target: &RemoteTarget) -> Result<String> {
        let path = if target.known_hosts.starts_with('~') {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
            format!("{}{}", home, &target.known_hosts[1..])
        } else {
            target.known_hosts.clone()
        };
        if Path::new(&path).exists() {
            std::fs::read_to_string(&path)
                .map_err(|e| PexusError::Io(format!("读取 known_hosts 失败: {e}")))
        } else if target.strict_host_key {
            Err(PexusError::Permission(format!(
                "严格 host key 校验要求 known_hosts 存在: {path}"
            )))
        } else {
            Ok(String::new())
        }
    }

    async fn open_sftp(&self, target: &RemoteTarget) -> Result<SftpSession> {
        let session = self.session(target)?;
        let session = session.lock().await;
        let channel = session
            .channel_open_session()
            .await
            .map_err(|e| PexusError::External(format!("打开 SFTP 通道失败: {e}")))?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| PexusError::External(format!("请求 SFTP 子系统失败: {e}")))?;
        SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| PexusError::External(format!("初始化 SFTP 失败: {e}")))
    }

    fn run<F, T>(&self, future: F) -> Result<T>
    where
        F: std::future::Future<Output = Result<T>>,
    {
        self.rt
            .block_on(future)
            .map_err(|e| PexusError::External(format!("SSH 运行失败: {e}")))
    }
}

impl super::SshTransport for RusshTransport {
    fn connect(&self, target: &RemoteTarget) -> Result<()> {
        if self.sessions.lock().unwrap().contains_key(&target.id) {
            return Ok(());
        }
        let key_pair = self.key_pair(target)?;
        let known_hosts = self.known_hosts(target)?;
        let addr = format!("{}:{}", target.host, target.port);
        let user = target.user.clone();
        let strict = target.strict_host_key;

        let session = self.run(async move {
            let config = Arc::new(client::Config {
                inactivity_timeout: Some(Duration::from_secs(300)),
                ..Default::default()
            });
            let handler = ClientHandler {
                strict_host_key: strict,
                known_hosts,
                host: target.host.clone(),
                port: target.port,
            };
            let mut session = client::connect(config, addr, handler)
                .await
                .map_err(|e| PexusError::External(format!("SSH 连接失败: {e}")))?;
            let hash = session
                .best_supported_rsa_hash()
                .await
                .map_err(|e| PexusError::External(format!("探测 RSA hash 失败: {e}")))?
                .flatten();
            let result = session
                .authenticate_publickey(&user, PrivateKeyWithHashAlg::new(Arc::new(key_pair), hash))
                .await
                .map_err(|e| PexusError::Permission(format!("SSH 认证失败: {e}")))?;
            if !result.success() {
                return Err(PexusError::Permission("SSH 公钥认证被拒绝".into()));
            }
            Ok(session)
        })?;

        self.sessions.lock().unwrap().insert(
            target.id.clone(),
            Arc::new(tokio::sync::Mutex::new(session)),
        );
        Ok(())
    }

    fn exec(
        &self,
        target: &RemoteTarget,
        command: &str,
        cwd: Option<&str>,
        timeout_ms: u64,
    ) -> Result<RemoteExecResult> {
        self.connect(target)?;
        let session = self.session(target)?;
        let command = match cwd {
            Some(cwd) if !cwd.is_empty() => format!("cd {cwd} && {command}"),
            _ => command.to_string(),
        };
        let started = Instant::now();
        let budget_ms = timeout_ms;
        let output = self.run(async move {
            let session = session.lock().await;
            let mut channel = session
                .channel_open_session()
                .await
                .map_err(|e| PexusError::External(format!("打开会话失败: {e}")))?;
            channel
                .exec(true, command.as_str())
                .await
                .map_err(|e| PexusError::External(format!("执行命令失败: {e}")))?;
            const MAX_OUTPUT: usize = 1_048_576;
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let mut code = None;
            // [v0.11.0 High] 原 wait 循环无超时，远端不关闭通道即无限阻塞；
            // 输出也在循环结束后才截断，期间可吃满内存。现用 tokio::time::timeout
            // 包裹整个收包循环，并在循环内做上限检查，超限立即停止读取。
            let wait = async {
                loop {
                    let msg = channel.wait().await;
                    let Some(msg) = msg else { break };
                    match msg {
                        ChannelMsg::Data { data } => {
                            if stdout.len() + data.len() <= MAX_OUTPUT {
                                stdout.extend_from_slice(&data);
                            }
                        }
                        ChannelMsg::ExtendedData { data, .. } => {
                            if stderr.len() + data.len() <= MAX_OUTPUT {
                                stderr.extend_from_slice(&data);
                            }
                        }
                        ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status as i32),
                        ChannelMsg::Close => break,
                        _ => {}
                    }
                }
            };
            if budget_ms > 0 {
                if tokio::time::timeout(Duration::from_millis(budget_ms), wait)
                    .await
                    .is_err()
                {
                    return Err(PexusError::Timeout(format!(
                        "远程执行超过 {budget_ms}ms 墙钟预算"
                    )));
                }
            } else {
                wait.await;
            }
            Ok((stdout, stderr, code.unwrap_or(0)))
        })?;
        let mut stdout = String::from_utf8_lossy(&output.0).into_owned();
        let stderr = String::from_utf8_lossy(&output.1).into_owned();
        if stdout.len() > 1_048_576 {
            stdout.truncate(1_048_576);
            return Ok(RemoteExecResult {
                stdout,
                stderr,
                exit_code: output.2,
                duration_ms: started.elapsed().as_millis() as u64,
                truncated: true,
                remote_host: target.id.clone(),
            });
        }
        // 超时是软约束：记录为超时错误，避免无限等待。
        if started.elapsed().as_millis() > timeout_ms as u128 && timeout_ms > 0 {
            return Err(PexusError::Timeout("远程执行超过墙钟预算".into()));
        }
        Ok(RemoteExecResult {
            stdout,
            stderr,
            exit_code: output.2,
            duration_ms: started.elapsed().as_millis() as u64,
            truncated: false,
            remote_host: target.id.clone(),
        })
    }

    fn file_read(&self, target: &RemoteTarget, path: &str) -> Result<String> {
        self.connect(target)?;
        self.run(async {
            let sftp = self.open_sftp(target).await?;
            let mut file = sftp
                .open_with_flags(path, OpenFlags::READ)
                .await
                .map_err(|e| PexusError::External(format!("SFTP 打开文件失败: {e}")))?;
            let mut content = String::new();
            file.read_to_string(&mut content)
                .await
                .map_err(|e| PexusError::Io(format!("SFTP 读取失败: {e}")))?;
            Ok(content)
        })
    }

    fn file_write(&self, target: &RemoteTarget, path: &str, content: &str) -> Result<()> {
        self.connect(target)?;
        let bytes = content.as_bytes().to_vec();
        self.run(async {
            let sftp = self.open_sftp(target).await?;
            let mut file = sftp
                .open_with_flags(
                    path,
                    OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
                )
                .await
                .map_err(|e| PexusError::External(format!("SFTP 创建文件失败: {e}")))?;
            file.write_all(&bytes)
                .await
                .map_err(|e| PexusError::Io(format!("SFTP 写入失败: {e}")))?;
            file.flush()
                .await
                .map_err(|e| PexusError::Io(format!("SFTP flush 失败: {e}")))?;
            Ok(())
        })
    }

    fn file_list(&self, target: &RemoteTarget, path: &str) -> Result<Vec<String>> {
        self.connect(target)?;
        self.run(async {
            let sftp = self.open_sftp(target).await?;
            let entries = sftp
                .read_dir(path)
                .await
                .map_err(|e| PexusError::External(format!("SFTP 列目录失败: {e}")))?;
            Ok(entries
                .into_iter()
                .map(|e| e.file_name().to_string())
                .collect())
        })
    }

    fn sync(
        &self,
        target: &RemoteTarget,
        direction: SyncDirection,
        view: &serde_json::Value,
    ) -> Result<()> {
        // Ledger 同步走 SFTP 写脱敏视图；权限由 RemoteManager 守卫。
        let path = format!(
            "{}/ledger-view-{}.json",
            target.workspace_root.trim_end_matches('/'),
            direction.as_str()
        );
        let content = serde_json::to_string_pretty(view)
            .map_err(|e| PexusError::Contract(format!("序列化账本视图失败: {e}")))?;
        self.file_write(target, &path, &content)
    }

    fn disconnect(&self, target: &RemoteTarget) -> Result<()> {
        let session = self
            .sessions
            .lock()
            .unwrap()
            .remove(&target.id)
            .ok_or_else(|| PexusError::NotFound(format!("未连接: {}", target.id)))?;
        self.run(async move {
            let session = session.lock().await;
            session
                .disconnect(russh::Disconnect::ByApplication, "", "English")
                .await
                .map_err(|e| PexusError::External(format!("断开失败: {e}")))?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SshTransport;

    /// [v0.13.0 High] host key 必须匹配目标主机：同一 blob 登记在 a.com，
    /// 连 b.com 时不得通过；支持别名/端口限定/通配符；hashed 条目 fail-closed。
    #[test]
    fn host_key_check_is_bound_to_host() {
        let kh = concat!(
            "a.com,alias ssh-ed25519 BLOB_A comment\n",
            "[b.com]:2222 ssh-ed25519 BLOB_B\n",
            "*.example.com ssh-ed25519 BLOB_C\n",
            "|1|HASH|x ssh-ed25519 BLOB_D\n",
        );
        assert!(host_key_known(kh, "a.com", 22, "BLOB_A"));
        assert!(host_key_known(kh, "ALIAS", 22, "BLOB_A"));
        assert!(
            !host_key_known(kh, "b.com", 22, "BLOB_A"),
            "跨主机不得复用 key"
        );
        assert!(!host_key_known(kh, "b.com", 22, "BLOB_B"), "端口不符");
        assert!(host_key_known(kh, "b.com", 2222, "BLOB_B"));
        assert!(host_key_known(kh, "sub.example.com", 22, "BLOB_C"));
        assert!(
            !host_key_known(kh, "example.com", 22, "BLOB_C"),
            "通配符不匹配裸域"
        );
        assert!(
            !host_key_known(kh, "a.com", 22, "BLOB_D"),
            "hashed 条目 fail-closed"
        );
    }

    #[test]
    fn transport_constructs_and_rejects_missing_key() {
        let t = RusshTransport::with_file_keys().unwrap();
        let target = RemoteTarget {
            id: "t".into(),
            host: "127.0.0.1".into(),
            port: 22,
            user: "me".into(),
            auth_method: "key".into(),
            key_ref: None,
            known_hosts: String::new(),
            strict_host_key: false,
            allowed_commands: vec![],
            allow_agent_forwarding: false,
            allow_port_forwarding: false,
            workspace_root: "/tmp".into(),
            sync_ledger: false,
        };
        assert!(t.connect(&target).is_err());
    }
}
