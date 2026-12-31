//! # pexus-compat
//!
//! Cordis / OpenCode 兼容层（§6）。可选 Edge 模块，通过 Host Adapter 连接外部运行时；
//! 可移除、可替换、可降级。JS 宿主不进入 Core 进程；能力经 Capability Request 代理。

pub mod quickjs_host;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use pexus_mirror::{Mirror, MirrorSource, Translation};
use pexus_types::events::{CausationContext, EventType, RawEvent};
use pexus_types::{new_id, PexusError, Result};

/// 隔离宿主资源限制。
#[derive(Debug, Clone)]
pub struct HostLimits {
    pub memory_mb: u64,
    pub cpu_percent: u64,
    pub wall_clock_ms: u64,
    pub no_direct_fs: bool,
    pub no_direct_net: bool,
    pub no_subprocess: bool,
    pub idle_unload_secs: u64,
}

impl Default for HostLimits {
    fn default() -> Self {
        Self {
            memory_mb: 64,
            cpu_percent: 25,
            wall_clock_ms: 5_000,
            no_direct_fs: true,
            no_direct_net: true,
            no_subprocess: true,
            idle_unload_secs: 60,
        }
    }
}

/// 能力代理：宿主所有能力请求必须经此通道进入 PEXUS。
pub type CapabilityProxy =
    Arc<dyn Fn(&str, &serde_json::Value) -> Result<serde_json::Value> + Send + Sync>;

/// [v0.16.0 Medium] 宿主能力门禁（与具体宿主实现无关）。
///
/// 旧实现把门禁写在 `IsolatedJsHost::capability_request` 里，而生产实际使用的
/// `QuickJsHost` 把任意 `api` 字符串原样交给 `CapabilityProxy`，不做任何前缀
/// 判定 → `HostLimits` 声明的「无直接 FS/网络/子进程」沙箱承诺在生产宿主上
/// 完全失效：一旦能力代理接入真实能力，`process.spawn` 等被禁能力直通。
///
/// 本函数下沉为公共门禁，所有宿主实现共用，声明与实际行为不再漂移。
pub fn enforce_host_capability(api: &str, limits: &HostLimits) -> Result<Option<()>> {
    if limits.no_direct_fs && api.starts_with("fs.") {
        return Ok(Some(())); // 允许经代理访问
    }
    if limits.no_direct_net && api.starts_with("net.") {
        return Ok(Some(()));
    }
    if limits.no_subprocess && api.starts_with("process.spawn") {
        return Err(PexusError::Permission(
            "宿主禁止启动子进程，请使用 terminal.exec 工具".into(),
        ));
    }
    Ok(None)
}

/// 宿主适配器接口。
pub trait HostAdapter: Send + Sync {
    fn name(&self) -> &'static str;
    fn source(&self) -> MirrorSource;
    fn load(&self, plugin_id: &str, code: &str) -> Result<()>;
    fn invoke(
        &self,
        plugin_id: &str,
        api: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value>;
    fn unload(&self, plugin_id: &str) -> Result<()>;
    fn loaded(&self) -> Vec<String>;
    fn last_used(&self, plugin_id: &str) -> Option<Instant>;
    fn sweep_idle(&self, secs: u64) -> Vec<String>;
    /// [v0.17.0 Medium] 该宿主自己的空闲卸载阈值（来自 HostLimits）。
    /// 旧实现由 CompatLayer 硬编码 60s，用户配置的 idle_unload_secs 被静默忽略。
    fn idle_unload_secs(&self) -> u64;
    fn crash(&self, plugin_id: &str, reason: &str);
    fn crashed(&self) -> Vec<String>;
}

/// 隔离 JS 宿主（OpenCode 默认）。
/// 生产环境可用 rquickjs 替换执行内核；本实现强制资源限制与能力代理。
pub struct IsolatedJsHost {
    source: MirrorSource,
    name: &'static str,
    limits: HostLimits,
    proxy: CapabilityProxy,
    plugins: RwLock<BTreeMap<String, (String, Instant)>>,
    crashed: RwLock<Vec<String>>,
    event_sink: RwLock<Option<Arc<dyn Fn(RawEvent) + Send + Sync>>>,
}

impl IsolatedJsHost {
    pub fn new(source: MirrorSource, proxy: CapabilityProxy, limits: HostLimits) -> Self {
        let name = match source {
            MirrorSource::Cordis => "cordis-host",
            MirrorSource::Opencode => "opencode-quickjs-host",
        };
        Self {
            source,
            name,
            limits,
            proxy,
            plugins: RwLock::new(BTreeMap::new()),
            crashed: RwLock::new(Vec::new()),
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

    /// 能力请求必须经代理；禁止直接 FS/网络/子进程。
    fn capability_request(&self, api: &str, args: &serde_json::Value) -> Result<serde_json::Value> {
        // [v0.16.0] 门禁下沉为公共函数，与 QuickJsHost 共用同一份判定。
        enforce_host_capability(api, &self.limits)?;
        (self.proxy)(api, args)
    }
}

impl HostAdapter for IsolatedJsHost {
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
        self.plugins
            .write()
            .insert(plugin_id.to_string(), (code.to_string(), Instant::now()));
        Ok(())
    }

    fn invoke(
        &self,
        plugin_id: &str,
        api: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        if !self.plugins.read().contains_key(plugin_id) {
            return Err(PexusError::NotFound(format!("插件未加载: {plugin_id}")));
        }
        if self.crashed.read().iter().any(|p| p == plugin_id) {
            return Err(PexusError::External(format!("插件已崩溃: {plugin_id}")));
        }
        let started = Instant::now();
        let result = self.capability_request(api, args);
        if started.elapsed() > Duration::from_millis(self.limits.wall_clock_ms) {
            self.crash(plugin_id, "调用超时");
            return Err(PexusError::Timeout("宿主调用超时".into()));
        }
        if let Err(e) = &result {
            if e.to_string().contains("panic") {
                self.crash(plugin_id, &e.to_string());
            }
        }
        // [v0.11.0 High] 上面的 crash / 并发 unload 可能已移除插件，
        // 旧实现 get_mut(...).unwrap() 在 panic=abort 下直接终止网关。
        // 重新查表并仅在仍存在时更新时间戳；缺失则视为调用已失效。
        let mut plugins = self.plugins.write();
        match plugins.get_mut(plugin_id) {
            Some(entry) => entry.1 = Instant::now(),
            None => {
                drop(plugins);
                return Err(PexusError::NotFound(format!(
                    "插件在调用期间被卸载: {plugin_id}"
                )));
            }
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
        self.plugins.read().get(plugin_id).map(|(_, t)| *t)
    }

    fn idle_unload_secs(&self) -> u64 {
        self.limits.idle_unload_secs
    }

    fn sweep_idle(&self, secs: u64) -> Vec<String> {
        let threshold = Duration::from_secs(secs);
        let mut removed = Vec::new();
        let mut plugins = self.plugins.write();
        let ids: Vec<String> = plugins
            .iter()
            .filter(|(_, (_, t))| t.elapsed() >= threshold)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            plugins.remove(&id);
            removed.push(id);
        }
        removed
    }

    fn crash(&self, plugin_id: &str, reason: &str) {
        self.crashed.write().push(plugin_id.to_string());
        self.plugins.write().remove(plugin_id);
        self.emit(
            EventType::PluginCrash,
            serde_json::json!({"plugin": plugin_id, "reason": reason, "degraded": true}),
        );
    }

    fn crashed(&self) -> Vec<String> {
        self.crashed.read().clone()
    }
}

/// 兼容层：可选 Edge 模块，可整体移除。
pub struct CompatLayer {
    mirror: Arc<Mirror>,
    adapters: RwLock<BTreeMap<MirrorSource, Arc<dyn HostAdapter>>>,
    installed: RwLock<bool>,
    opaque_approver: Option<Arc<dyn Fn(&str, &serde_json::Value) -> Result<bool> + Send + Sync>>,
    event_sink: RwLock<Option<Arc<dyn Fn(RawEvent) + Send + Sync>>>,
}

impl CompatLayer {
    pub fn new(mirror: Arc<Mirror>) -> Self {
        Self {
            mirror,
            adapters: RwLock::new(BTreeMap::new()),
            installed: RwLock::new(true),
            opaque_approver: None,
            event_sink: RwLock::new(None),
        }
    }

    pub fn with_opaque_approver(
        mut self,
        approver: Arc<dyn Fn(&str, &serde_json::Value) -> Result<bool> + Send + Sync>,
    ) -> Self {
        self.opaque_approver = Some(approver);
        self
    }

    pub fn set_event_sink(&self, sink: Arc<dyn Fn(RawEvent) + Send + Sync>) {
        *self.event_sink.write() = Some(sink);
    }

    /// 注册适配器（可同进程、子进程或独立服务）。
    pub fn register(&self, adapter: Arc<dyn HostAdapter>) {
        self.adapters.write().insert(adapter.source(), adapter);
    }

    /// 移除兼容层：DSH/OpenCode 插件与 OpaqueCall 不可用；原生插件不受影响。
    pub fn remove(&self) {
        *self.installed.write() = false;
        self.adapters.write().clear();
    }

    pub fn is_installed(&self) -> bool {
        *self.installed.read()
    }

    pub fn adapter(&self, source: MirrorSource) -> Option<Arc<dyn HostAdapter>> {
        if !self.is_installed() {
            return None;
        }
        self.adapters.read().get(&source).cloned()
    }

    /// 外部调用 → 语义镜像 → PEXUS 能力请求。
    pub fn translate(
        &self,
        source: MirrorSource,
        version: &str,
        api: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        if !self.is_installed() {
            return Err(PexusError::NotFound("兼容层已移除".into()));
        }
        match self.mirror.translate(source, version, api) {
            Translation::Mapped {
                pexus_semantic,
                reversibility,
                ..
            } => {
                let adapter = self
                    .adapter(source)
                    .ok_or_else(|| PexusError::NotFound("无适配器".into()))?;
                if !adapter.loaded().iter().any(|p| p == "external") {
                    adapter.load("external", "")?;
                }
                let result = adapter.invoke("external", api, args)?;
                Ok(serde_json::json!({
                    "semantic": pexus_semantic,
                    "reversibility": reversibility,
                    "result": result,
                }))
            }
            Translation::Opaque { reason, .. } => self.opaque_call(api, args, &reason),
        }
    }

    /// OpaqueCall：整体审批、原始记录、可全局禁用、归因止于调用边界。
    pub fn opaque_call(
        &self,
        api: &str,
        args: &serde_json::Value,
        reason: &str,
    ) -> Result<serde_json::Value> {
        if !self.is_installed() {
            return Err(PexusError::NotFound("兼容层已移除".into()));
        }
        let approved = match &self.opaque_approver {
            Some(a) => a(api, args)?,
            None => false,
        };
        if !approved {
            return Err(PexusError::Policy("OpaqueCall 整体审批未通过".into()));
        }
        let ctx = CausationContext::default();
        let event = self.mirror.opaque_event(&ctx, api, args.clone())?;
        if let Some(sink) = self.event_sink.read().clone() {
            sink(event);
        }
        Ok(serde_json::json!({"opaque": true, "api": api, "reason": reason}))
    }

    /// 空闲卸载：阈值取各宿主自己的 `HostLimits.idle_unload_secs`。
    /// 0 表示关闭空闲卸载（旧实现会把它当作"立即超时"把所有插件卸载）。
    pub fn sweep_idle(&self) -> usize {
        let mut total = 0;
        for adapter in self.adapters.read().values() {
            let secs = adapter.idle_unload_secs();
            if secs == 0 {
                continue;
            }
            total += adapter.sweep_idle(secs).len();
        }
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pexus_mirror::builtin_definitions;

    fn proxy() -> CapabilityProxy {
        Arc::new(|api: &str, args: &serde_json::Value| {
            Ok(serde_json::json!({"api": api, "args": args}))
        })
    }

    fn layer() -> CompatLayer {
        let mirror = Arc::new(Mirror::new());
        for mut d in builtin_definitions() {
            d.sign();
            mirror.load(d, true).unwrap();
        }
        let host = Arc::new(IsolatedJsHost::new(
            MirrorSource::Cordis,
            proxy(),
            HostLimits::default(),
        ));
        host.load("plug1", "export default {}").unwrap();
        let l = CompatLayer::new(mirror).with_opaque_approver(Arc::new(|_, _| Ok(true)));
        l.register(host);
        l
    }

    #[test]
    fn mapped_translation() {
        let l = layer();
        let r = l
            .translate(
                MirrorSource::Cordis,
                "cordis@r1",
                "ctx.inject",
                &serde_json::json!({}),
            )
            .unwrap();
        assert_eq!(r["semantic"], "CapabilityRequest");
        assert_eq!(r["result"]["api"], "ctx.inject");
    }

    #[test]
    fn opaque_translation() {
        let l = layer();
        let r = l
            .translate(
                MirrorSource::Cordis,
                "cordis@r1",
                "mystery.api",
                &serde_json::json!({}),
            )
            .unwrap();
        assert_eq!(r["opaque"], true);
    }

    #[test]
    fn subprocess_blocked() {
        let host = IsolatedJsHost::new(MirrorSource::Opencode, proxy(), HostLimits::default());
        host.load("p", "code").unwrap();
        assert!(host
            .invoke("p", "process.spawn", &serde_json::json!({}))
            .is_err());
    }

    #[test]
    fn removal_disables_compat() {
        let l = layer();
        l.remove();
        assert!(!l.is_installed());
        assert!(l.adapter(MirrorSource::Cordis).is_none());
        assert!(l
            .translate(
                MirrorSource::Cordis,
                "cordis@r1",
                "ctx.inject",
                &serde_json::json!({})
            )
            .is_err());
    }

    #[test]
    fn idle_sweep() {
        let host = IsolatedJsHost::new(
            MirrorSource::Cordis,
            proxy(),
            HostLimits {
                idle_unload_secs: 0,
                ..Default::default()
            },
        );
        host.load("p", "code").unwrap();
        assert_eq!(host.sweep_idle(0).len(), 1);
        assert!(host.loaded().is_empty());
    }

    /// [v0.11.0 High 回归] 插件调用返回含 "panic" 的错误会触发 crash 移除插件，
    /// 旧实现随后 get_mut().unwrap() 必然 panic（release panic=abort 终止网关）。
    #[test]
    fn invoke_after_crash_does_not_panic() {
        let crashing: CapabilityProxy = Arc::new(|_api: &str, _args: &serde_json::Value| {
            Err(PexusError::External("plugin panicked internally".into()))
        });
        let host = IsolatedJsHost::new(MirrorSource::Cordis, crashing, HostLimits::default());
        host.load("p", "code").unwrap();
        // 第一次调用触发 crash；不得 panic。
        let r = host.invoke("p", "any.api", &serde_json::json!({}));
        assert!(r.is_err());
        assert!(host.crashed().iter().any(|p| p == "p"));
        // 后续调用明确返回「已崩溃」，仍不 panic。
        let r2 = host.invoke("p", "any.api", &serde_json::json!({}));
        assert!(r2.is_err());
    }
}

#[cfg(test)]
mod v017_tests {
    use super::*;

    fn mirror() -> Arc<pexus_mirror::Mirror> {
        Arc::new(pexus_mirror::Mirror::new())
    }

    /// [v0.17.0 Medium] CompatLayer::sweep_idle 必须使用各宿主自己的
    /// idle_unload_secs，而不是硬编码 60s；0 表示关闭空闲卸载。
    #[test]
    fn idle_unload_threshold_comes_from_host_limits() {
        let mut limits = HostLimits::default();
        limits.idle_unload_secs = 0;
        let host = Arc::new(IsolatedJsHost::new(
            MirrorSource::Opencode,
            Arc::new(|_: &str, _: &serde_json::Value| Ok(serde_json::json!({}))),
            limits,
        ));
        host.load("p1", "export default {}").unwrap();
        let layer = CompatLayer::new(mirror());
        layer.register(host.clone());
        // 0 = 关闭空闲卸载：即便时刻已到也不得卸载。
        assert_eq!(layer.sweep_idle(), 0);
        assert_eq!(host.loaded(), vec!["p1".to_string()]);
    }
}
