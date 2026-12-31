//! 真实 rquickjs 隔离 JS 宿主（§6.6）。
//!
//! 每个插件每次调用都在独立 Runtime/Context 中执行，不进入 Core 进程地址空间：
//! · 内存上限（set_memory_limit）
//! · 墙钟超时（set_interrupt_handler）
//! · 无 FS / 网络 / 子进程直连，所有能力经 `CapabilityProxy`
//! · 崩溃写入 Ledger 并降级为不可用
//! · 空闲卸载由 `HostAdapter::sweep_idle` 统一处理

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use pexus_mirror::MirrorSource;
use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::{new_id, PexusError, Result};
use rquickjs::{Context, Function, Runtime};

use crate::{CapabilityProxy, HostAdapter, HostLimits};

/// 桥接预lude：JS 侧只能通过 pexus.call 请求能力，错误以 JSON 返回并由 JS 抛出。
const PRELUDE: &str = r#"
globalThis.__pexus_call = globalThis.__pexus_call || function() {
  throw new Error('capability proxy missing');
};
globalThis.pexus = {
  call: function(api, args) {
    var raw = globalThis.__pexus_call(api, JSON.stringify(args || {}));
    var value = JSON.parse(raw);
    if (value && value.__error) { throw new Error(value.__error); }
    return value;
  }
};
globalThis.__pexus_invoke = function(api, argsJson) {
  var plugin = globalThis.__pexus_plugin;
  if (!plugin || typeof plugin.invoke !== 'function') {
    return JSON.stringify({ __error: 'plugin has no invoke()' });
  }
  try {
    var result = plugin.invoke(api, JSON.parse(argsJson));
    return JSON.stringify(result === undefined ? {} : result);
  } catch (e) {
    return JSON.stringify({ __error: String(e && e.message ? e.message : e) });
  }
};
"#;

/// 把常见插件模块的导出写法转换为可执行的全局赋值。
fn transform_module(code: &str) -> String {
    let mut src = code.trim().to_string();
    if let Some(pos) = src.find("export default") {
        src.replace_range(
            pos..pos + "export default".len(),
            "globalThis.__pexus_plugin =",
        );
    } else if let Some(pos) = src.find("module.exports") {
        src.replace_range(
            pos..pos + "module.exports".len(),
            "globalThis.__pexus_plugin =",
        );
    } else if src.contains("__pexus_plugin") {
        // 插件自行写入全局，保持原样。
    } else {
        // 把裸表达式视为插件对象：形如 `{ invoke(api,args){...} }`。
        src = format!("globalThis.__pexus_plugin = ({src});");
    }
    format!("{PRELUDE}\n{src}\n")
}

struct PluginEntry {
    code: String,
    last_used: Instant,
}

/// 隔离 JS 宿主的生产实现。
pub struct QuickJsHost {
    source: MirrorSource,
    name: &'static str,
    limits: HostLimits,
    proxy: CapabilityProxy,
    plugins: RwLock<BTreeMap<String, PluginEntry>>,
    crashed: RwLock<Vec<String>>,
    /// 每个插件一把执行锁：串行化同一插件的 invoke，保证"崩溃后不再执行"的
    /// 隔离语义（原实现 crashed 检查与 evaluate 之间可被并发 invoke 抢跑）。[第三轮独立审查]
    exec_locks: RwLock<BTreeMap<String, Arc<parking_lot::Mutex<()>>>>,
    event_sink: RwLock<Option<Arc<dyn Fn(RawEvent) + Send + Sync>>>,
}

impl QuickJsHost {
    pub fn new(source: MirrorSource, proxy: CapabilityProxy, limits: HostLimits) -> Self {
        let name = match source {
            MirrorSource::Cordis => "cordis-quickjs-host",
            MirrorSource::Opencode => "opencode-quickjs-host",
        };
        Self {
            source,
            name,
            limits,
            proxy,
            plugins: RwLock::new(BTreeMap::new()),
            crashed: RwLock::new(Vec::new()),
            exec_locks: RwLock::new(BTreeMap::new()),
            event_sink: RwLock::new(None),
        }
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

    /// 执行一次真实 JS 调用，返回插件 invoke 的 JSON 结果。
    fn evaluate(
        &self,
        code: &str,
        api: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let started = Instant::now();
        let timeout = Duration::from_millis(self.limits.wall_clock_ms);
        let proxy = self.proxy.clone();
        let source = transform_module(code);
        // [v0.16.0 Medium] 能力门禁下沉到公共函数：旧实现把任意 api 字符串
        // 原样交给 CapabilityProxy，HostLimits 声明的「无直接 FS/网络/子进程」
        // 在生产宿主上形同虚设（process.spawn 等被禁能力可直通）。
        let limits = self.limits.clone();

        let runtime = Runtime::new()
            .map_err(|e| PexusError::External(format!("创建 QuickJS runtime 失败: {e}")))?;
        runtime.set_memory_limit((self.limits.memory_mb as usize) * 1024 * 1024);
        runtime.set_max_stack_size(256 * 1024);
        let deadline = started;
        runtime.set_interrupt_handler(Some(Box::new(move || deadline.elapsed() > timeout)));

        let context = Context::full(&runtime)
            .map_err(|e| PexusError::External(format!("创建 QuickJS context 失败: {e}")))?;

        let result = context.with(|ctx| -> Result<serde_json::Value> {
            let bridge = Function::new(
                ctx.clone(),
                move |call_api: String, args_json: String| -> String {
                    let parsed: serde_json::Value =
                        serde_json::from_str(&args_json).unwrap_or(serde_json::Value::Null);
                    // 门禁与 IsolatedJsHost 共用同一份判定。
                    if let Err(e) = crate::enforce_host_capability(&call_api, &limits) {
                        return serde_json::json!({"__error": e.to_string()}).to_string();
                    }
                    match proxy(&call_api, &parsed) {
                        Ok(value) => value.to_string(),
                        Err(e) => serde_json::json!({"__error": e.to_string()}).to_string(),
                    }
                },
            )
            .map_err(|e| PexusError::External(format!("注册能力代理失败: {e}")))?;
            ctx.globals()
                .set("__pexus_call", bridge)
                .map_err(|e| PexusError::External(format!("设置能力代理失败: {e}")))?;
            ctx.eval::<(), _>(source)
                .map_err(|e| PexusError::External(format!("插件脚本执行失败: {e}")))?;
            if started.elapsed() > timeout {
                return Err(PexusError::Timeout("插件执行超过墙钟预算".into()));
            }
            let invoke: Function = ctx
                .globals()
                .get("__pexus_invoke")
                .map_err(|e| PexusError::External(format!("获取 invoke 失败: {e}")))?;
            let raw: String = invoke
                .call((api, args.to_string()))
                .map_err(|e| PexusError::External(format!("调用插件 invoke 失败: {e}")))?;
            serde_json::from_str(&raw)
                .map_err(|e| PexusError::External(format!("插件返回非 JSON: {e}")))
        });
        result
    }
}

impl HostAdapter for QuickJsHost {
    fn name(&self) -> &'static str {
        self.name
    }

    fn source(&self) -> MirrorSource {
        self.source
    }

    fn load(&self, plugin_id: &str, code: &str) -> Result<()> {
        if code.len() > (self.limits.memory_mb as usize * 1024) {
            return Err(PexusError::Budget("插件代码超过宿主内存上限".into()));
        }
        self.plugins.write().insert(
            plugin_id.to_string(),
            PluginEntry {
                code: code.to_string(),
                last_used: Instant::now(),
            },
        );
        Ok(())
    }

    fn invoke(
        &self,
        plugin_id: &str,
        api: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        // 取得该插件的执行锁，并在锁内重新检查崩溃状态：确保同一插件的执行串行，
        // 且崩溃发生后排队中的调用不会再执行（隔离语义）。[第三轮独立审查]
        let exec = {
            let mut locks = self.exec_locks.write();
            locks
                .entry(plugin_id.to_string())
                .or_insert_with(|| Arc::new(parking_lot::Mutex::new(())))
                .clone()
        };
        let _exec_guard = exec.lock();
        if self.crashed.read().iter().any(|p| p == plugin_id) {
            return Err(PexusError::External(format!("插件已崩溃: {plugin_id}")));
        }
        let code = self
            .plugins
            .read()
            .get(plugin_id)
            .map(|entry| entry.code.clone())
            .ok_or_else(|| PexusError::NotFound(format!("插件未加载: {plugin_id}")))?;
        let started = Instant::now();
        let result = match self.evaluate(&code, api, args) {
            Ok(value) if value.get("__error").is_some() => {
                let message = value
                    .get("__error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("插件调用失败")
                    .to_string();
                Err(PexusError::Permission(message))
            }
            other => other,
        };
        if let Err(e) = &result {
            let message = e.to_string();
            if message.contains("interrupt")
                || message.contains("out of memory")
                || message.contains("stack overflow")
            {
                self.crash(plugin_id, &message);
                return Err(PexusError::External(format!("插件崩溃: {message}")));
            }
        }
        if started.elapsed() > Duration::from_millis(self.limits.wall_clock_ms) {
            self.crash(plugin_id, "墙钟超时");
            return Err(PexusError::Timeout("宿主调用超时".into()));
        }
        if let Some(entry) = self.plugins.write().get_mut(plugin_id) {
            entry.last_used = Instant::now();
        }
        result
    }

    fn unload(&self, plugin_id: &str) -> Result<()> {
        self.plugins.write().remove(plugin_id);
        Ok(())
    }

    fn loaded(&self) -> Vec<String> {
        self.plugins.read().keys().cloned().collect()
    }

    fn last_used(&self, plugin_id: &str) -> Option<Instant> {
        self.plugins.read().get(plugin_id).map(|e| e.last_used)
    }

    fn idle_unload_secs(&self) -> u64 {
        self.limits.idle_unload_secs
    }

    fn sweep_idle(&self, secs: u64) -> Vec<String> {
        let threshold = Duration::from_secs(secs);
        let mut plugins = self.plugins.write();
        let ids: Vec<String> = plugins
            .iter()
            .filter(|(_, e)| e.last_used.elapsed() >= threshold)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            plugins.remove(id);
        }
        ids
    }

    fn crash(&self, plugin_id: &str, reason: &str) {
        // 幂等：同一插件崩溃只记录一次，避免重复 emit 与列表膨胀。[第三轮独立审查]
        let already = self.crashed.read().iter().any(|p| p == plugin_id);
        if !already {
            self.crashed.write().push(plugin_id.to_string());
            self.plugins.write().remove(plugin_id);
            self.emit(
                EventType::PluginCrash,
                serde_json::json!({"plugin": plugin_id, "reason": reason, "degraded": true}),
            );
        }
    }

    fn crashed(&self) -> Vec<String> {
        self.crashed.read().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy() -> CapabilityProxy {
        Arc::new(|api: &str, args: &serde_json::Value| {
            Ok(
                serde_json::json!({"api": api, "sum": args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) + 1}),
            )
        })
    }

    #[test]
    fn executes_real_javascript_with_capability_proxy() {
        let host = QuickJsHost::new(MirrorSource::Opencode, proxy(), HostLimits::default());
        let code = r#"
          export default {
            invoke(api, args) {
              const r = pexus.call(api, args);
              return { semantic: r.api, value: r.sum };
            }
          };
        "#;
        host.load("js1", code).unwrap();
        let out = host
            .invoke("js1", "ctx.inject", &serde_json::json!({"x": 41}))
            .unwrap();
        assert_eq!(out["semantic"], "ctx.inject");
        assert_eq!(out["value"], 42);
        assert!(host.loaded().contains(&"js1".to_string()));
    }

    #[test]
    fn direct_subprocess_still_blocked_via_proxy_policy() {
        let host = QuickJsHost::new(
            MirrorSource::Opencode,
            Arc::new(|api: &str, _: &serde_json::Value| {
                if api == "process.spawn" {
                    Err(PexusError::Permission("host forbids spawn".into()))
                } else {
                    Ok(serde_json::json!({}))
                }
            }),
            HostLimits::default(),
        );
        let code = "export default { invoke(api, args) { return pexus.call(api, args); } };";
        host.load("js2", code).unwrap();
        assert!(host
            .invoke("js2", "process.spawn", &serde_json::json!({}))
            .is_err());
    }

    #[test]
    fn infinite_loop_is_interrupted() {
        let host = QuickJsHost::new(
            MirrorSource::Opencode,
            proxy(),
            HostLimits {
                wall_clock_ms: 50,
                ..Default::default()
            },
        );
        host.load("spin", "export default { invoke() { while (true) {} } };")
            .unwrap();
        assert!(host
            .invoke("spin", "ctx.inject", &serde_json::json!({}))
            .is_err());
        assert!(host.crashed().contains(&"spin".to_string()));
    }

    #[test]
    fn crash_is_idempotent() {
        // 第三轮独立审查：同一插件重复 crash 不应在崩溃列表中重复记录。
        let host = QuickJsHost::new(MirrorSource::Opencode, proxy(), HostLimits::default());
        host.crash("p", "boom");
        host.crash("p", "boom again");
        assert_eq!(
            host.crashed().iter().filter(|x| *x == "p").count(),
            1,
            "崩溃记录应幂等"
        );
    }
}

#[cfg(test)]
mod v016_tests {
    use super::*;

    /// [v0.16.0 Medium] 生产宿主（QuickJsHost）必须执行宿主能力门禁：
    /// 旧实现把任意 api 字符串原样交给 CapabilityProxy，
    /// HostLimits 声明的「无直接 FS/网络/子进程」在生产上形同虚设。
    /// 这里用一个"什么都能做"的 proxy 验证：阻断必须来自宿主门禁本身。
    #[test]
    fn quickjs_host_enforces_capability_gate_independently_of_proxy() {
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = seen.clone();
        let host = QuickJsHost::new(
            MirrorSource::Opencode,
            Arc::new(move |_api: &str, _: &serde_json::Value| {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(serde_json::json!({"ok": true}))
            }),
            HostLimits::default(),
        );
        let code = "export default { invoke(api, args) { return pexus.call(api, args); } };";
        host.load("gate", code).unwrap();
        // 被禁能力：宿主门禁必须直接拒绝，且**不得**到达 proxy。
        let before = seen.load(std::sync::atomic::Ordering::SeqCst);
        let r = host.invoke("gate", "process.spawn", &serde_json::json!({}));
        assert!(r.is_err(), "process.spawn 必须被宿主门禁拒绝");
        assert_eq!(
            seen.load(std::sync::atomic::Ordering::SeqCst),
            before,
            "被禁能力不得触达 CapabilityProxy（说明门禁在宿主侧生效）"
        );
        // 允许的能力照常透传。
        let r = host.invoke("gate", "session.get", &serde_json::json!({}));
        assert!(r.is_ok(), "普通能力应正常透传");
    }

    /// [v0.16.0] 门禁下沉为公共函数：两个宿主实现共用同一份判定。
    #[test]
    fn enforce_host_capability_is_shared_by_both_hosts() {
        let limits = HostLimits::default();
        // 子进程能力被拒。
        assert!(crate::enforce_host_capability("process.spawn", &limits).is_err());
        // fs/net 走代理（不直接拒绝），但受 limits 开关控制。
        assert!(crate::enforce_host_capability("fs.read", &limits).is_ok());
        assert!(crate::enforce_host_capability("net.get", &limits).is_ok());
        // 关闭限制后不再拒绝子进程。
        let mut relaxed = limits.clone();
        relaxed.no_subprocess = false;
        assert!(crate::enforce_host_capability("process.spawn", &relaxed).is_ok());
    }
}
