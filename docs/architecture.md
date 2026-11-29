# 架构说明

## 分层与依赖方向

```
pexus-types ← 所有 crate（契约底座，无 IO）
     ↑
pexus-core（强制点；依赖 types，不依赖任何 Edge）
     ↑
Edge: policy / ledger / mirror / subagent / ask / model / benchmark
     ↑
Capability: plugin / forge / compat / unifychat / remote
     ↑
pexus-runtime（组装） → pexus-bridge / pexus-cli
     ↘ pexus-motion（WASM 计算，独立）  pexus-sys（C 系统层，独立）
```

依赖方向单向：Core 不依赖 Edge；Edge 通过 Core 定义的 trait（`PolicyEnforcer`、`LedgerWriter`、`ApprovalChannel`）注入。这保证"Policy 可替换但不可绕过"。

## 一次工具调用的完整链路

1. `Bridge` 收到 JSON-RPC（stdio/HTTP/WS），提取或生成 `correlation_id`，构造 `CausationContext`。
2. `Runtime::call_tool` 先处理元工具（guide/ask/tool.*），其余进入 `Core::authorize`。
3. `Contract Guard` 依次检查：急停 → Guide 加载 → 可见工具集 → 参数 schema → 目录符号展开 → Policy → Ledger 存在性。
4. 通过后生成 `ToolCall` RawEvent，Runtime 调用执行器（内置工具或插件）。
5. 结果写回事件 payload，`Ledger` 追加（AES-256-GCM 加密 + 哈希链 + fsync），`EventBus` 广播。
6. `ToolResult` 经 Bridge 返回；因果字段随 response 回传。

## 模式与能力可见性

- `Registry` 维护全局持久能力集与 epoch，提交事务化。
- `ToolCatalog` 为每个会话锁定能力快照；`visible_tools(session, mode)` 计算当前可见集。
- 标准模式 = 元工具 + 快照全量；PTC = 元工具 + 已展开工具；创造/基准 = 快照（基准冻结）。
- 模式切换由 `HorizonManager` 状态机决定副作用（清空展开、创建 forge/benchmark 分支等）。

## 因果账本三层

| 层 | 实现 | 可变性 |
| --- | --- | --- |
| 原始层 | `ledger/raw.jsonl`，每条 AES-256-GCM 加密，哈希链 | append-only，不可静默篡改 |
| 索引层 | `CausalNode` + `by_causation` 映射，可从原始层重建 | 可重建 |
| 视图层 | `redact` / `tombstone` / `fork` / `export_view` | 不改原始层 |

`root_cause` 沿 `parent_span` 向上追溯；缺失父节点标记 `causation_unknown`，不静默推断。

## 兼容层可移除性

`CompatLayer::remove()` 清空适配器并置 `installed=false`。此后 `translate()` 与 `OpaqueCall` 返回 NotFound，但 `PexusRuntime` 中的原生插件与内置工具继续工作。OpenCode 插件经 `IsolatedJsHost` 运行：所有能力走 `CapabilityProxy`，FS/网络/子进程被拒绝；崩溃写 `plugin_crash` 并降级；空闲 60s 卸载。

## 动效运行时

- CSS：`transform` / `opacity` / `background-position` 声明式动效，合成器线程执行。
- Canvas 2D：创造模式粒子、事件密度图表；每帧只画脏区，粒子 ≤200。
- WASM（`pexus-motion`）：粒子物理、缓动、虚拟列表窗口、图表降采样；只计算不绘制。
- JS：仅 WebAssembly 实例化、rAF 调度、DOM 同步；无框架、无运行时 CSS-in-JS。
- `prefers-reduced-motion`：CSS 动画归零，Canvas 降级为静态图。
