# 实现状态对照（R1 · 全量落实版）

图例：✅ 已实现并有测试 · 🟡 需真实运行环境/目标机器实测 · ⚪ 明确边界外

本版已关闭上一版「已知差距」中的 1、3、4、5 项，并为第 2 项加入可运行的性能采样。

## 18.1 Core

| 验收项 | 状态 | 落点 |
| --- | --- | --- |
| Contract Guard 强制 Policy 与 guide 检查 | ✅ | `pexus-core::guard` |
| Registry 事务与 epoch | ✅ | `pexus-core::registry`（回滚测试） |
| Causation Context 注入 | ✅ | `pexus-types::events::CausationContext` |
| 会话快照 / 可见工具集 / 持久能力集分离 | ✅ | `pexus-core::catalog` |
| Tool Catalog 搜索/描述/展开/收缩 | ✅ | `pexus-core::catalog` + 元工具 |

## 18.2 技术栈与性能

| 验收项 | 状态 | 落点 |
| --- | --- | --- |
| Rust 承载运行时主栈 | ✅ | 22 个 workspace crate |
| Lean 形式化 Core 契约 | ✅ | `lean/Pexus/*.lean`，**`lake build` 20 jobs 全绿**（Lean 4.36） |
| C 系统层（PTY/进程/文件监控/行追加） | ✅ | `native/` + `pexus-sys` FFI |
| HTML 视图 / CSS + Canvas + WASM 分层动效 | ✅ | `ui/` |
| WASM 构建期预编译打包 | ✅ | `scripts/build_wasm.sh`（24.9KB / Brotli 9KB） |
| 无前端框架 / 无运行时 CSS-in-JS / 无大型 CSS 框架 / 无动效库 / 无图标字体 | ✅ | 手写 HTML/CSS/JS |
| CSS gzip < 90KB / HTML 首屏 < 40KB / WASM < 60KB | ✅ | 脚本校验 |
| 冷启动 / 空闲内存 / 工具调度 / Ledger 写入 / UI 首帧 | 🟡 | 预算固化于 `docs/acceptance.md`；需目标机器实测 |
| 帧率 / 掉帧率 / WASM 实例化 P95 / 长任务 | 🟡→✅ | `ui/src/perf.js` 提供 30s 采样与预算判定；需在真实 WebView 运行取数 |

## 18.3 动效

| 验收项 | 状态 | 落点 |
| --- | --- | --- |
| 帧率 / 主线程长任务 / 合成层 / 粒子上限 | 🟡→✅ | `pexus-motion` 限制 Canvas 粒子 ≤200；`PexusPerf.report()` 输出 FPS/p95/掉帧率/长任务/WASM 实例化并判定预算 |
| `prefers-reduced-motion` 全量生效 | ✅ | `ui/styles/app.css` + `ui/src/motion.js` |
| Canvas 动效在 reduced motion 下降级为静态图 | ✅ | `MotionRuntime.drawStatic()` |

## 18.4–18.8

Guide / PTC / Subagent / Ask：全部 ✅（与上一版一致，见各模块测试）。

### 18.8 模型接入（真实外网验证完成）

| 验收项 | 状态 | 落点 |
| --- | --- | --- |
| keyring 凭证注入真实 Bearer | ✅ | `HttpProbeTransport` / `HttpChatTransport` + `KeyResolver`；配置层只存 `keyring://` 引用 |
| HTTP 200 软失败识别 | ✅ | `ProbeFailure::from_body`：结构化 `error.code/type/message` + 关键词兜底；含"欠费/额度/模型不存在/鉴权/限流/过滤"分类 |
| 真实推理 + 用量统计 | ✅ | `ChatTransport` / `ModelRouter::chat`；白名单与 provider 校验复用 `select`，工具默认禁用 |
| 推理摘要写因果账本 | ✅ | `EventType::ModelChat`；正文不落账本，用量字段用 `units` 规避 `assert_no_secrets` |
| 账本写入失败不再静默 | ✅ | Runtime 事件 sink 打印错误 |
| Pollinations 真实外网集成测试 | ✅ | `crates/pexus-runtime/tests/live_pollinations.rs`，3/3 通过（需 `POLLINATIONS_API_KEY`，默认忽略） |

**真实环境事实（2026-11-27 实测）**：

- `openai-large` 是 `gpt-5.5-2026-04-24` 的别名，不是 GPT-OSS 120B；探测与真实推理均成功，输出 `PONG`。
- `openai/gpt-oss-20b` 真实可用，返回 `reasoning` + `content`，探测与推理均成功。
- 目录内唯一的 120B 是 `community/ZapGaming/gpt-oss-120b-ultrafast`，当前 key **返回 HTTP 200 但正文为欠费提示**（需 paid balance）；新逻辑正确分类为 `ProbeFailure::Quota`，并拒绝设为默认模型。
- 探测 `max_tokens=1` 会被 azure-openai 上游拒绝（400），已改为可配置、默认 8。
- 传 `tools: []` 会让 gpt-oss-20b 在探测阶段耗尽 token 并返回 400；改为不传 tools 字段（默认无工具）。
- 成功的 OpenAI 响应含 `content_filter_results`（全部 false），不能按字段名判定内容过滤，已改为只认实际过滤结果或明确错误描述。

详细运行方式见 `docs/live-model-testing.md`。

## 18.9 兼容层

| 验收项 | 状态 | 落点 |
| --- | --- | --- |
| Cordis 与 OpenCode 双源 | ✅ | `pexus-mirror::builtin_definitions` |
| Host Adapter 可移除 | ✅ | `CompatLayer::remove()` |
| **隔离 JS 宿主，不进入 Core** | ✅ | `pexus-compat::quickjs_host::QuickJsHost`：rquickjs 真实执行、单 context、内存上限、中断超时、能力代理、崩溃降级 |
| 镜像定义签名/版本锁定/可回滚 | ✅ | `MirrorDefinition::verify_signature` |
| OpaqueCall 整体审批/原始记录/可禁用 | ✅ | `CompatLayer::opaque_call` |
| 移除兼容层原生插件不受影响 | ✅ | 测试覆盖 |

`PexusRuntime::new_production()` 默认注册 `QuickJsHost`；`new()` 保留受控 `IsolatedJsHost` 供离线/无依赖场景。

## 18.10 UnifyChat

| 验收项 | 状态 | 落点 |
| --- | --- | --- |
| detect/import/sync/status | ✅ | `pexus-unifychat::UnifyChat` |
| **六类来源的真实格式适配器** | ✅ | `pexus-unifychat::formats`：DSH / WorkBuddy / CodeBuddy / Trae / OpenCode / Cloud，含内容加权探测、目录递归、字段归一化、OpenCode parts 与时间戳秒/毫秒/RFC3339 |
| 去重与增量 / 脱敏 / preview 确认 / 凭证 keyring / 写 Ledger / 不自动注入上下文 | ✅ | 与上一版一致 |
| 流式解析峰值内存 < 128MB | 🟡 | JSONL 逐行解析已实现；峰值需大文件实测 |

> 更新：用户给出的 `github.com/WYBwyb-0709/unifychat` 已转为公开 MIT 仓库（Rust + Tauri 版）。本轮已按其真实源码对齐 `pexus-unifychat::formats`：CodeBuddy/WorkBuddy 的 `message.content` 嵌套 JSONL 与 summary 行、DSH v4 的 `session/session/title/user/message/assistant/message` 事件流、OpenCode 的 `parts`/`time.created`、Trae 与 Cloud 导出结构均有对应归一化路径，并新增两条真实结构回归测试。SQLCipher 加密库与 DSH zstd 压缩包属于上游 Tauri 应用的本地解密层，Pexus 侧保留通用 JSON/JSONL 导入边界，不复制其密钥处理逻辑。

## 18.11 Remote SSH

| 验收项 | 状态 | 落点 |
| --- | --- | --- |
| connect/exec/file/sync/disconnect | ✅ | `RemoteManager` |
| 密钥优先、密码默认禁用、严格 host key | ✅ | `RemoteTarget::validate` |
| **真实 SSH 传输** | ✅ | `pexus-remote::russh_transport::RusshTransport`：russh 0.65 密钥认证、`check_server_key` 严格校验、exec/read/write/list、russh-sftp 4 + 连接池 |
| 禁 agent/端口/X11 转发、命令白名单 | ✅ | 测试覆盖 |
| 远程执行写 Ledger 带 remote_host、跨主机因果 | ✅ | `remote_span` |
| 急停断开、远程 Ledger 仅同步脱敏视图 | ✅ | `halt()` / `sync()` 守卫 |
| 性能预算 | 🟡 | 设计值固化，需目标主机实测 |

`PexusRuntime::new_production()` 注入 `RusshTransport`，`keyring://` 引用经 `pexus-keyring` 解析。

## 18.12 其他

| 模块 | 状态 | 说明 |
| --- | --- | --- |
| **系统托盘** | ✅ | `pexus-desktop::spawn_tray`：急停 / 状态 / Ask 批准拒绝 / 退出，winit 事件循环 + KSNI 后端，无图形会话时降级 CLI |
| **原生渲染降级** | ✅ | `pexus-desktop::NativeApp`：egui/eframe 复用模式色彩与地平线语义，非主路径 |
| **SQLite 存储实现** | ✅ | `pexus-ledger::sqlite_store::SqliteEventStore`：WAL + 事务 + 哈希链校验 + 因果/关联索引，可替换 JSONL 实现 |
| **OS keyring 注入** | ✅ | `pexus-keyring`：`OsKeyProvider`（keyring crate）+ `MemoryKeyProvider`，`keyring://service/user` 解析，注入 Runtime |
| Policy / Ledger / Plugins / Mirror / Forge / UI / Bridge / Benchmark | ✅ | 均已实现并测试 |
| Python 隔离工具宿主 | ⚪ | 不随 Core 分发，边界外 |

## 18.13 生产级 GUI（新增）

| 验收项 | 状态 | 落点 |
| --- | --- | --- |
| 中英文双语 + 持久化 | ✅ | `ui/src/i18n.js`：静态文案/占位符/aria-label/动态 toast 全量字典化，实测 25 个静态 key 零缺失 |
| 深色/浅色主题 + 持久化 | ✅ | `ui/styles/tokens.css` 主题变量与模式强调色分层；Canvas 图表从 CSS 变量取色；浏览器实测两套主题对比度正常 |
| 五面板：工具/控制台/账本/**SubAgent**/**UnifyChat** | ✅ | `ui/index.html`；SubAgent 可派生（真实后端返回 completed 卡片），UnifyChat 展示统计与来源 |
| 响应式 / 空/加载/离线态 / toast / 快捷键 / 可访问性 | ✅ | `ui/styles/app.css` + `ui/src/app.js`；浏览器实测 ⌘/Ctrl+K 聚焦、非法 JSON toast 正常 |
| GUI 所需 RPC | ✅ | `pexus-bridge` 新增 `subagents/*`、`unifychat/*`、`model/providers`、`system/status`；默认实现向后兼容 |
| 真实后端联调 | ✅ | `crates/pexus-runtime/tests/gui_rpc.rs` 2/2；浏览器代理到 `pexus-cli mcp http` 实测 15 工具、echo 调用、SubAgent 派生、账本更新、零 JS 错误 |

详见 `docs/gui.md`。

## 18.14 gpt-5.5 深度代码审查与修复（第二轮协作）

用真实 key（`openai-large` → `gpt-5.5-2026-04-24`）对 Core 强制点、registry、SQLite 账本三个尚未深度审查的模块做独立代码审查，模型给出 8 条问题；交叉验证后 6 条成立、2 条加固，另有二轮复核发现 2 条回归，全部修复并补单元测试。

| # | 问题（模型/自发现） | 级别 | 修复落点 | 回归测试 |
| --- | --- | --- | --- | --- |
| 1 | Ledger 强制点用固定 `EventType::ToolCall` 判高风险，恒为假 → 永不触发 | P0 | `guard.rs`：按 `permission.is_high_risk()` 或 `side_effect∈{Write,External,Irreversible}` 判定 | `high_risk_without_ledger_is_denied` |
| 2 | 审批 `Decision::Ask` 通过后残留在 decisions → `strictest` 折叠落入 `unreachable!()` 线上 panic | P1 | `guard.rs`：审批通过 push `Allow` 归一 | `approved_ask_does_not_panic` |
| 3/4 | registry `commit` snapshot 读取与写回不在同一临界区 + state/epoch 分离 → 并发丢更新/撕裂读 | P1 | `registry.rs`：`RwLock<RegistryState>` 合并 state+epoch，commit 全程持写锁 | `concurrent_commits_do_not_lose_updates` |
| 5 | 权限权威源：catalog 描述符可被污染降级 | P1 | `guard.rs`：非 core 工具权限/副作用取 registry；schema 仍取 catalog 真实定义 | `catalog_schema_still_enforced` |
| 6 | SQLite store 不校验 genesis、不重算 hash、DB 列与 payload hash 不一致 | 加固 | `sqlite_store.rs`：`checked_hash` genesis+重算校验、payload hash 归一、`verify_chain` 重算 | `genesis_must_start_empty` / `tampered_hash_rejected` / `db_hash_column_matches_payload` |
| 7 | SQLite deferred 事务多 writer 基于旧尾部写入 | P2 | `sqlite_store.rs`：`Mutex<Connection>` + `TransactionBehavior::Immediate` + `busy_timeout(5s)` | `batch_is_atomic` |
| 8 | `allowed_without_guide()` 定义却未使用 → guide.get/ask 自举被拒 | P2 | `guard.rs`：自举工具豁免 Guide 强制加载 | `guide_bootstrap_tools_not_blocked` |
| 二轮 | registry placeholder schema 若被用作校验会绕过必填参数 | P1 | schema 取 catalog，权限取 registry（权威分工） | `catalog_schema_still_enforced` |
| 二轮 | catalog 未同步 disable 时 registry 已禁用工具仍放行 | P1 | `registry.rs::is_enabled` + guard 校验 | `registry_disabled_tool_is_blocked` |

模型明确指出且我采纳的边界：`event.hash` 为空时 store 采用重算值属于 canonicalize（非放宽校验）；`can_mount/get_plugin` 无死锁（commit 未在持写锁时回调读锁方法）。对"guard 应自行 append 账本"的建议**未采纳**——会破坏"guard 只定义写入点、Runtime 统一落账"的既有架构并导致重复写入。

本轮新增 11 个回归测试，core 由 17→23、ledger 由 7→10。所有测试、完整验收门禁与真实外网 live 测试均通过。

## 18.15 第三轮审查与加固（PTC / 模式 / SubAgent / JS 宿主）

本轮计划继续用 gpt-5.5 审查，但大 prompt（14KB+）触发付费额度门槛，返回 HTTP 200 + 欠费正文（即 `ProbeFailure::Quota` 软失败）。实测发现该 key 是**按请求量分级**：小额请求（`ping`、短 chat）走免费 tier 正常返回，大 prompt 需付费余额。因此审查改由我独立完成，未伪造"模型参与"。这恰好再次验证了上一轮修的 body 级软失败分类是必要的。

| 级别 | 问题 | 修复落点 | 回归测试 |
| --- | --- | --- | --- |
| P0 | Horizon `switch` 信任调用方传入的 `from`，可伪造起点绕过确认检查与副作用（逃离 Benchmark 不销毁影子环境、绕过 Creative 销毁草稿） | `horizon.rs`：以会话真实模式为准校验 `from`，且校验与写回在同一 write 临界区（消除 TOCTOU） | `forged_from_is_rejected` / `creative_confirm_cannot_be_bypassed_by_forged_from` |
| P1 | Catalog `enable` 不校验工具 enabled，可把已禁用工具加入 PTC 展开集 | `catalog.rs::enable`：存在且 enabled 才可展开 | `disabled_tool_cannot_be_enabled` |
| P1 | SubAgent `spawn` 并发上限检查（read 计数后 write 插入）TOCTOU，并发可超限 | `subagent.rs`：计数与插入合并进同一 write 临界区 | `state_passes_through_running_and_concurrency_is_enforced` |
| P1 | SubAgent 状态机从未进入 Running，`wait`/`send` 的运行中分支形同虚设；超时/超预算取消路径丢弃已产生的 usage/结果 | `subagent.rs`：执行前推进到 Running；取消前如实写入 usage 与已产生结果/错误 | 同上 |
| P2 | QuickJS `crash` 重复 push 同一插件，导致崩溃列表膨胀与重复 emit | `quickjs_host.rs::crash`：幂等 | `crash_is_idempotent` |
| P1 | QuickJS `crashed` 检查与 `evaluate` 之间有并发窗口，崩溃后排队调用仍可执行（隔离失效） | `quickjs_host.rs`：per-plugin 执行锁串行化 invoke，锁内复查崩溃状态 | （逻辑改动 + 既有 `infinite_loop_is_interrupted`） |

本轮新增 5 个回归测试，core 23→26、subagent 4→5、compat 8→9。全量测试与验收门禁通过；live 外网 3/3（小额请求正常，120B 仍按 Quota 软失败分类）。

## 18.16 动效/承载全量实测 + Pexus 自举（第四轮）

本轮按用户要求，把**所有动效与承载层真实跑起来逐个断言**（Chromium 真机 + 真实 MCP 进程），不再只做静态检查；并按"key 只够小请求"的现实，实现**Pexus 操作 Pexus 的自举**，全程不依赖外部大模型。

### 动效（Chromium 真机，22/22 PASS）

| 类别 | 实测项 | 结果 |
| --- | --- | --- |
| WASM 计算 | 内联模块实例化、8 个导出齐全、粒子场 120、坐标随时间演进（239/240 变化）、虚拟窗口 `[46,64]`、px_ease/px_mode_color | 全通过，实例化 11–18ms（<30ms 预算） |
| Canvas 绘制 | 地平线粒子（533 非空像素）、账本图表折线（946 像素） | 真机绘制通过 |
| CSS 关键帧 | standard=none / ptc=px-line-pulse / creative=px-flow / benchmark=none | 四模式动画切换正确 |
| 主题 | 深/浅切换、图表颜色从 CSS 变量自适应 | 通过 |
| Toast | 出现且带 `px-toast-in` 入场动画 | 通过 |
| 无障碍 | reduced-motion 关闭动态粒子、降级为静态图 | 通过 |

性能采样器 `PexusPerf.report()` 产出完整报告（fps/掉帧/long task/wasm 实例化 + 预算字段）。headless 容器 CPU 抖动大，硬预算仍需在目标机器实测（已知差距 1 不变）。

### 承载层（真实进程，逐个连通）

| 承载 | 实测 | 结果 |
| --- | --- | --- |
| stdio JSON-RPC | initialize/ping/tools/list(15)/call/subagents/unifychat/model/system/mode/halt | 11/11 PASS |
| loopback HTTP MCP | 全部 RPC 方法 + PTC 收缩(15→6) + 并发 12 请求 + health | 12/12 PASS |
| WebSocket | 101 握手 + masked 帧 JSON-RPC ping/tools/call | 3/3 PASS |
| 内联 WASM | base64 解码 + WebAssembly.compile/instantiate | PASS |
| Tray 降级 | 无图形会话优雅退出（不再 panic） | PASS |
| 原生 egui | 无 X server 返回明确错误（不再崩溃） | PASS |

### 本轮发现并修复的 3 个真实承载 bug

| 级别 | 问题 | 修复落点 | 回归测试 |
| --- | --- | --- | --- |
| P1 | HTTP 读到 `\r\n\r\n` 即停，未按 `Content-Length` 读满 body；并发/分包时 JSON 被截断 → 400 | `bridge.rs::handle_connection`：按 Content-Length 续读 | `http_content_length_split_body` |
| P1 | WebSocket mask key 偏移误用 `offset`（应为固定 4 字节），浏览器必发的 masked 帧 payload 错位 → 静默丢弃、客户端超时（WS 承载对浏览器完全不可用） | `bridge.rs::read_ws_frame`：`mask_len = if masked {4} else {0}` | `websocket_masked_frame_roundtrip` |
| P2 | Tray 后台线程创建 winit EventLoop 触发 panic；无图形会话无优雅降级 | `desktop.rs::spawn_tray`：图形会话检测 + `any_thread(true)` + 无会话返回明确错误 | 进程实测无 panic |

### Pexus 操作 Pexus（自举）

新增 `crates/pexus-runtime/tests/self_bootstrap.rs`：启动两个真实 Pexus 实例，A 通过 B 的 MCP HTTP RPC 驱动 B 完成完整工作链——协议握手 → 状态观察 → 能力发现 → 真实工具调用（带 correlation_id 因果关联）→ 派生子代理 → PTC 模式切换与工具收缩 → UnifyChat 同步 → 验证 B 侧账本事件增长。驱动方 A 自身也用真实 Runtime 并把每步写入自己的因果账本。**全程零外部大模型凭证**——证明 key 不可用时 Pexus 仍可用自身协议自持运作。测试 1/1 PASS。

## 18.17 Agnes 2.5 Flash 接入、真实协作审查与竞态修复（2026-11-28）

用户提供 Agnes API key，指定用 **Agnes 2.5 Flash**（OpenAI 兼容，`agnes-2.5-flash`）。本轮工作：

| 项 | 内容 |
| --- | --- |
| 新 provider | `agnes`：`https://apihub.agnes-ai.com/v1`，模型 `agnes-2.5-flash`，凭证 `AGNES_API_KEY` 环境变量 → keyring 引用 `keyring://pexus/agnes` |
| 真实 live 测试 | `crates/pexus-runtime/tests/live_agnes.rs`：探测→设默认→白名单→真实推理输出 `PONG`→账本摘要落库，1/1 PASS（实测 `served_model=agnes-2.5-flash`，`reasoning_content` 正确捕获） |
| 验收门禁 | `scripts/verify.sh` 检测 `AGNES_API_KEY` 自动执行该 live 用例 |

**真实 key 接入暴露的 2 个缺陷并修复**：`sk-` 前缀 key 脱敏缺失（`redact` 补 marker）、探测端 `reasoning_content` 字段未兼容（抽 `message_signals()` 统一处理）。

**agnes-2.5-flash 协作代码审查**（非伪造，真实 API 调用）：对 `guard.rs` 提出 2 条发现，交叉验证后全部落实——① 先展开符号再校验参数（纵深防御）；② 有副作用的非 core 工具空权限则拒绝（堵住策略绕过）。未采纳"空权限一刀切拒绝"以免误伤 `guide.get`/`echo` 等元工具，并补 3 条回归测试。复审返回 `[]` 确认无新问题。详见 `docs/live-model-testing.md`。

**自举测试竞态修复**：`self_bootstrap.rs` 的就绪探测原用会因连接失败直接 panic 的 `rpc()`，导致 `serve_loopback` 尚未 bind 时随机失败（`Connection refused`）。改用可容忍失败的 `rpc_try()` 轮询 + 4 秒超时断言，连跑 5/5 稳定通过。

## 18.18 第二轮严格审查、人性化改进与持久化（2026-11-29）

继续用 **agnes-2.5-flash** 审查 `bridge`/`unifychat`，逐条交叉验证后修复 7 项真实问题
（详见 `docs/live-model-testing.md`）：

| 模块 | 问题 | 修复 |
| --- | --- | --- |
| unifychat | 脱敏扫描用 byte 切片，中文/emoji 触发 char boundary panic | 重写为 `char_indices()` 边界安全扫描 |
| unifychat | 每类敏感字段只脱首个匹配，多条泄露 | `replace_all()` 循环全部替换 |
| unifychat | 手机号未校验第二位 [3-9]，订单号误脱敏 | 修正规则 + 回归 |
| unifychat | import 二次解析文件 TOCTOU | 抽 `preview_from()` 解析一次共用 |
| bridge | `pexus/halt` 不终止服务循环 | 非阻塞 accept + 轮询 + 每轮检查 halt |
| bridge | 非法 JSON 静默丢弃 | 返回标准 `-32700` parse error |
| bridge | 每连接无上限 spawn 线程 | loopback 并发上限 64 |

未采纳：模型称 WS close 帧检测"永远不匹配"属误读（哨兵 `vec![0x8]` 确实匹配，测试覆盖）。

**人性化 / 简洁性改进**：
- CLI `unifychat import` 默认输出可读预览（会话/消息/敏感字段/已导入），`--yes` 才写入，
  纠正此前"非 dry-run 即静默确认"绕过 preview 的问题。
- GUI 点击工具按 schema 自动生成参数模板填入控制台（免手写 JSON）；修正工具搜索按
  `schema.description` 匹配（原用 `tool.description` 失效）；调用失败给可读提示。
- **UnifyChat 持久化**：实测发现 CLI 导入后跨进程 `status=0`（纯内存 store 进程退出即丢）。
  新增 `with_persistence()`，构造加载、import/sync 原子落盘（`cache/unifychat.json`），
  Runtime 生产构造自动启用。实测跨进程导入后 `conversations=1`、重复导入正确去重。

## 18.19 移动端 P2P/Nostr 消息与公开 UnifyChat 对齐（v0.2.0）

按用户要求新增移动端：P2P 直连优先、Nostr relay 备用、端到端加密、离线队列与 PWA 安装。

| 验收项 | 状态 | 落点 |
| --- | --- | --- |
| secp256k1 身份与 Nostr npub/nsec（bech32） | ✅ | `pexus-mesh::identity` |
| 签名消息 + ECDH 共享密钥 + AES-GCM 密文 | ✅ | `pexus-mesh::message`，篡改消息端到端拒绝 |
| TCP 长度帧 P2P 直连 | ✅ | `pexus-mesh::p2p` |
| NIP-01 EVENT/REQ 中继发布与订阅 | ✅ | `pexus-mesh::nostr`，本地 mock relay 真实验证 |
| P2P 失败自动降级 relay、双向通道均失败入离线队列 | ✅ | `pexus-mesh::node`，`flush_pending()` 补发 |
| 身份/收件箱/relay 清单跨进程持久化，敏感文件 0600 | ✅ | `cache/mesh/nsec`、`inbox.json`、`relays.json` |
| CLI `mesh identity/status/conversations/messages/send/flush/add-relay/serve` | ✅ | `pexus-cli` |
| MCP `mesh/status|identity|send|messages|add_relay|flush` | ✅ | `pexus-bridge` + `PexusRuntime` |
| 移动端 PWA：双语、深浅主题、会话/消息、relay 管理、离线态、安装到主屏 | ✅ | `mobile/`（index.html / chat.js / i18n-mobile.js / chat.css / manifest / sw） |
| 端到端测试 | ✅ | `pexus-mesh/tests/mesh_e2e.rs`：P2P 往返、relay 降级回放、篡改拒绝；workspace 全量测试通过 |
| 浏览器实测 | ✅ | headless Chromium 渲染、RPC 调用、主题/语言切换、tabbar 与隐藏面板断言通过 |

**公开 UnifyChat 对齐**：确认 `github.com/WYBwyb-0709/unifychat` 已公开且为 MIT（Rust + Tauri 版）。本轮没有把其 Tauri 壳与 SQLCipher 密钥层搬入 Pexus Core，而是按四类真实数据格式扩展 `pexus-unifychat::formats` 的归一化：CodeBuddy/WorkBuddy JSONL 事件流、DSH v4 事件流、OpenCode `parts`/`time.created`、Trae/Cloud 导出；并加入两条针对真实结构的回归测试。这样保留 Pexus 的「导入不进入实时因果链」边界，同时避免把第三方加密密钥逻辑变成新的攻击面。

## 已知差距（更新后）

1. **目标机器性能实测**：冷启动、空闲内存、工具调度、Ledger 写入、帧率与合成层数量需要真实桌面/WebView 环境取数；源码侧约束与采样器均已就位。v0.3.0 已补大文件解析峰值内存实测（20MB JSONL 增量 2.4MB，外推 100MB 约 120MB，低于 128MB 预算），但桌面/WebView 帧率仍需在目标机取数。
2. **UnifyChat 上游加密层**：公开仓库已可访问并按真实 schema 对齐导入归一化；DSH zstd 压缩包与 Trae SQLCipher 解密仍由上游 Tauri 应用负责，Pexus 不复制其密钥提取逻辑（见 18.19 说明）。v0.3.0 支持导入已解密的 memento JSON，但不引入 SQLCipher 依赖。
3. **无图形会话验证**：Tray 与原生渲染已编译并通过逻辑测试，但无法在无显示服务器的沙箱中做交互演示；运行时会优雅降级。
4. **GPT-OSS 120B 真实推理**：该模型在 Pollinations 目录内为 community 付费模型，当前 key 余额不足（HTTP 200 软失败）。代码路径已用真实欠费响应验证失败分类，但**成功推理路径需用已充值的 key 复测**。20B 与 Agnes 2.5 Flash 的成功推理路径已完整验证。

以上差距不影响 Core 契约、因果账本、PTC、反身扩展、兼容层降级、真实 SSH/QuickJS 执行内核等核心验收项。

---

## 18.20 v0.3.0：严格审查加固 / UnifyChat 深度对齐 / 性能 / 移动端（四线并进）

本轮以四份只读审计报告（安全 / UnifyChat schema / 性能 / 移动端）为输入，共识别约 30 项真实问题，全部按「先写失败回归测试（RED）→ 最小修复（GREEN）→ 复测」推进。`scripts/verify.sh` 全绿。

### A. 安全与正确性加固

| 级别 | 问题 | 修复 | 回归测试 |
| --- | --- | --- | --- |
| High | 网络急停未联动运行时：`pexus/halt` 只置 Bridge 独立标志，已连接客户端仍可执行工具，`system/status` 报 halted:false | `RpcHandler` 新增 `halt()`，Bridge 收到 halt 转发给 handler 并调用 `core.halt()`；WS 每帧前检查 halt 拒绝执行 | WS 先 halt 再 `tools/call` 断言拒绝 |
| High | `fs.read` 可读取工作区外任意文件：目录符号仅做字符串替换，guard 只校验权限串不校验实参路径 | 新增 `assert_path_within_workspace()`：expand 后 `canonicalize()` 解符号链接，按路径分量比对前缀；不存在路径用父目录校验 | `/etc/passwd` 与 `${workspace_root}/../../escape.txt` 断言 Err |
| High | 私钥与聊天明文落盘 world-readable：`File::create` 按 umask 建 0644，之后才 chmod | Unix `OpenOptionsExt::mode(0o600)` 原子创建；mesh persist 加唯一 tmp + `sync_all()` 后 rename | 断言 nsec/store/temp 文件 `mode & 0o077 == 0` |
| Medium | 预览→导入 TOCTOU：preview 与 import 各自解析，确认后文件可被替换 | 新增 `file_content_hash()` + `import_verified()`；CLI 预览打印哈希，支持 `--expect-hash` 绑定 | 预览后改写文件，import 断言 Err |
| Medium | 目录递归跟随符号链接且无环检测 | `symlink_metadata` 跳过链接 + canonical 去重 + 深度上限 8 | 自指 symlink 断言有界返回 |
| Medium | 收件箱去重 check-then-act 竞态 | 同一写锁内检查 + 插入 | 8 线程并发 receive 同一 msg，断言 len=1 |
| Medium | Bridge 资源上限与读超时：HTTP 头/WS 帧无长度上限，空闲连接占用线程池 | 头 8KB / body 1MB / WS 帧 1MB 上限 + read timeout | 超长头/超长帧断言连接断开 |
| Low | api_key 脱敏空转：替换串仍含 marker，`replace_all` 空转 10000 次且后续 key 全泄露 | 替换串改为不含 marker 的 `[REDACTED_KEY]` | 双 api_key 断言全部脱敏 |
| Low | `verify_chain` 不校验 DB hash 列：decode 只读 payload，篡改 DB 列可绕过链校验 | `verify_chain` 先比对 DB hash 列与 payload 内 hash，再做内容重算 | 篡改 DB hash 列后断言 verify_chain=false |

### B. UnifyChat 与公开上游深度对齐

以 `github.com/WYBwyb-0709/unifychat` 公开 MIT 源码及其 `fixtures/` 为权威输入，8 条 golden 先全 RED 后全 GREEN：

- **工具调用保留**：从 content 的 `tool_use`/`tool-call` 块生成 `tool_calls`，真实 `sess-a1` 的 `create_file` 不再丢失。
- **role 映射对齐**：`agent/bot/model/prompt`→assistant，未知→tool（此前未知→user 导致 Trae agent 消息误标）。
- **时间戳单位**：`normalize_epoch` 阈值与上游 `ts_to_ms` 一致（1e12）；补 `timeCreated`/`time.start`，OpenCode 旧版 session/message 分文件聚合。
- **projectName**：`ImportedConversation` 增 `project_name`，真实 `sess-wb1` 的「商城重构」可解析。
- **Trae memento**：`list` 容器 + `agentTaskContent.proposal` + `guideline.planItems[].thought` 抽取。
- **边界偏差**：`ImportedConversation` 实际定义在 `pexus-types/src/external.rs`；`compute_hash` 改为逐字段增量 SHA-256，历史 hash 值会失效（重新导入即重建，源数据不丢）。SQLCipher 解密仍属上游应用边界，不引入依赖。

### C. 性能实测与优化

| 项 | 修复前 | 修复后 | 验证 |
| --- | --- | --- | --- |
| `detect_by_content` 取样 | 全文件 `read_to_string`，100MB 峰值 116MB | `BufReader::lines().take(5)` | 第 6 行非法 UTF-8 golden 证明只读前 5 行 |
| `parse_path` 大文件 | 全量 `Vec<Value>` 驻留 + 正文二次拷贝，100MB 峰值约 670MB | 逐行流式 + `StreamAggregator` 增量聚合，无全量驻留 | 20MB/22263 条实测增量 2.4MB，外推 100MB 约 120MB < 128MB |

### D. 移动端 P2P/Nostr 与 PWA

| 级别 | 问题 | 修复 |
| --- | --- | --- |
| P0 | runtime 构造 MeshNode 后从未 `start()`，移动端收不到入站消息 | runtime 构造时起后台 tokio 线程启动监听 + channel 等待启动结果 |
| P0 | 离线队列不持久化且 flush 先 drain，崩溃即丢消息 | pending 纳入 store，逐条 peek→送达才出队，失败保留并落盘 |
| P0 | persist 并发写用固定 tmp 名，无锁无 sync_all | persist_lock 串行 + 唯一 tmp + 0600 + sync_all 后 rename |
| P1 | P2P 失败后 Nostr 换新 id，Ack 丢失会重复投递 | send 只构造一个 MeshMessage，P2P/Nostr 复用同一 id |
| P1 | P2P 帧读取无超时，半开连接永久挂起 | `read_frame_timeout()` 8s，握手/消息/Ack/serve 全套用 |
| P1 | Nostr 订阅断线不重连、新增 relay 不订阅 | `subscribe_relay()` 常驻循环 + 5s 退避重连，add_relay 立即 spawn |
| P1 | UI 把 `isError` 误判为「已入队」，非法输入静默丢消息 | rpc 识别 result.isError 提取后端原文，失败保留草稿 |
| P2 | 轮询噪声 + 打开会话不刷新；PWA 缓存固定 v2 陈旧 | 会话签名比对 + activePeer 同步刷新；导航/JS/CSS network-first |
| 中 | perf.js 采样器不重置、阈值不一致、无 visibilitychange | 全量重置 + complete 标志 + 页面隐藏暂停 + 阈值对齐预算 |

**Nostr 合规边界**：`Identity` 当前用 ECDSA + 33B 压缩公钥，NIP-01 标准要求 BIP-340 Schnorr + x-only 公钥；启用需改加密依赖，本轮不引入，已在 `nostr.rs` 明确标注「私有 mesh relay 变体，不兼容标准公开 relay」。

**验收**：`scripts/verify.sh` 全绿；workspace 全量测试通过（mesh 26/26、unifychat 24/24、bridge/runtime 含新增 High/Medium 回归）；`cargo fmt --all -- --check` 通过；headless Chrome 移动端断言 5/5 + 成功路径 3/3 + PWA/perf 8/8；motion 22/22 向后兼容。

### E. 性能审计中「有意不优化」的项

- **账本每事件 `sync_data()`**：性能审计指出 `pexus-ledger/src/lib.rs:395-413` 每事件一次 fsync。这是因果账本的 durability 契约（崩溃不丢事件），且 agent runtime 事件量级低、非高吞吐日志系统。改为批量提交会以「崩溃丢事件」为代价，故保留。SQLite 版 `sqlite_store.rs` 的 `append_batch` 已提供批量路径供离线重放等场景使用。
- **Nostr Schnorr/x-only 公钥**：见上文边界说明，需改加密依赖，本轮不引入。

---

## 18.21 v0.4.0：面向「大家希望的 Agent 工具」的联网调研驱动优化

本轮先联网调研 2026 年开发者对 Agent 工具的真实期望（Stack Overflow 2026 开发者调查、Anthropic 2026 Agentic Coding Trends、MCP 官方最佳实践、Arcade.dev 54 工具模式、AI Expert / Zylos 工具设计指南），再把结论映射到 Pexus 的可落地差距，按 TDD 逐项修复。

### 调研结论（有数据支撑）

| 诉求 | 关键数据 | 来源 |
| --- | --- | --- |
| 可验证 / 可追溯 | 48% 仅在能验证答案时信任 AI；仅 6.6% 愿在重要决策信任 AI；93% 认为引用来源重要；diff/溯源/可回滚执行记录是「入场券」 | SO 2026 / Canace / ByteNote |
| 深度可观测 | 信任度 40%→29%；66% 困扰「几乎对但不完全」；需调用链追踪、逐步回放 | Anthropic 2026 / 53AI |
| 工具描述与可操作错误 | 描述要回答「做什么/何时用/何时不用/副作用」；错误信息要教 Agent 怎么修（含示例+建议）；命名命名空间化 | MCP 最佳实践 / AI Expert |
| CLI Agent 友好 | 所有命令提供 `--output json`，输出格式视为稳定 API 契约；操作幂等 | Zylos / Anthropic CLI for Agents |
| 输出 token 效率 | 7982 个 MCP server 中位 1919 token、P99 31561；需分页/结构化输出 | PolicyLayer |

### 落地优化

| # | 优化 | 调研依据 | 验证 |
| --- | --- | --- | --- |
| 1 | CLI 全局 `--output-json`（别名 `--json`），信息型命令输出稳定信封 `{ok,data}`；默认人类可读不变 | CLI for Agents | 端到端实测 `--json status` / `mesh identity` 输出紧凑 JSON |
| 2 | `tools/call` 同时返回 `structuredContent`（结构化）+ `content`（文本兼容）；错误带稳定 code + suggestion + example | MCP structuredContent / 可操作错误 | bridge 12/12，含新断言 |
| 3 | 新增 `ledger/query` RPC + GUI 账本可验证溯源视图：展示 correlation/causation 短码，点击链路按因果链过滤回放 | 48% 可验证诉求 / 深度可观测 | headless Chrome 6/6（渲染/溯源按钮/过滤/清除/无 JS 错误） |
| 4 | `ToolSchema` 增加 `when_to_use` / `examples` / `side_effect_hint`，6 个内置元工具填充真实指导 | 「何时用/何时不用/副作用」 | `meta_tools_carry_agent_guidance` + 序列化字段断言 |
| 5 | 修复 `initialize` 版本硬编码 0.1.0 → `env!("CARGO_PKG_VERSION")`（一致性 bug） | — | 版本断言测试 RED→GREEN |

### 边界说明

- `structuredContent` 为本次新增字段，与既有 `content` 并存，旧客户端不受影响（向后兼容）。
- 账本溯源视图展示的是因果链（correlation/causation/event_id），不含 payload 明文（账本加密存储），符合「不把敏感数据暴露给 UI」的安全边界。
- CLI `--json` 当前覆盖信息型命令（status / mesh status|identity）；变更型命令仍以人类可读为主，避免误用于脚本写入。

**验收**：`scripts/verify.sh` 全绿；workspace 全量测试通过；headless Chrome 账本溯源 6/6；`cargo fmt --all -- --check` 通过；发布前密钥扫描无真实密钥。

---

## 18.22 v0.5.0：MCP 2026-07-28 协议对齐 + 三路严格审查加固

本轮先联网调研 MCP `2026-07-28` 规范（史上最大修订：无状态核心、W3C Trace Context、错误分层、缓存语义、JSON Schema 2020-12）与 2026 Agent 工具设计最佳实践，再并行展开三路严格代码审查（协议/核心、UnifyChat/账本、Mesh/前端），按 TDD 逐项修复。

### 调研结论（规范条款 → 落地）

| 规范/实践 | 要求 | 落地 |
| --- | --- | --- |
| SEP-414 Trace Context | `_meta.traceparent/tracestate/baggage` 键名固定，trace-id 串联单 span tree | Bridge 解析 `_meta`，traceparent trace-id 作为 correlation_id 并在响应顶层/结果 `_meta` 回显 |
| 错误分层 | 协议错误走顶层 JSON-RPC error（-32601/-32602），工具业务错误走 `result.isError` | 未知方法改 -32601；非法工具名 -32602；急停 -32000；模式确认缺失走 isError + 可操作建议 |
| SEP-2549 缓存语义 | list 结果带 `resultType`/`ttlMs`/`cacheScope` | `tools/list` 返回 `resultType:complete`、`ttlMs:300000`、`cacheScope:public` |
| 版本协商 | 客户端声明版本则协商 | `initialize` 协议版本升 `2026-07-28`，回显客户端声明版本 |
| 工具名约束 | 1..128，仅 `[A-Za-z0-9_.-]` | `valid_tool_name` 校验，非法名走 -32602 |
| 工具设计清单 | 描述写场景、参数用枚举、错误带修改建议、副作用幂等 | 既有 `when_to_use`/`examples`/`side_effect_hint` + 本轮 confirm 显式化 |

### 三路审查修复（真实缺陷）

| 级别 | 缺陷 | 修复 | 验证 |
| --- | --- | --- | --- |
| Critical | 请求 `params.mode` 覆盖会话真实模式，PTC 会话可伪造 `mode:standard` 绕过 `tool.enable` 门禁 | 授权模式恒取 `current_mode(session)`，忽略请求声明 | `request_mode_cannot_override_session_mode` RED→GREEN |
| High | `pexus/mode` 硬编码 `confirm:true`，无需确认切入 Creative/Benchmark | confirm 由调用方显式传入，缺省 false | `mode_switch_requires_explicit_confirm` |
| High | HTTP/WS 入口 `tools/list` 等在急停后仍执行（仅 call_tool 判 halted） | `handle()` 统一拦截，非控制面方法一律 -32000 | `rpc_halt_forwards_to_handler`（协议错误层） |
| High | 账本 `open()` 用 `!hash.is_empty()` 短路绕过校验，且不校验 prev_hash 连续性 | 新增 `verify_event_link` 严格校验 hash 非空/重算一致/prev_hash 连续，open 与测试复用 | `verify_event_link_strict` + `open_rejects_tampered_line` |
| High | 账本多实例各持 `last_hash` 交错 append 撕裂哈希链 | 纯 std 文件锁（create_new + 陈旧接管）+ 锁内重读磁盘真实尾 hash，append_event/append_inner 统一 | `concurrent_instances_keep_chain_intact` |
| High | UnifyChat `import_verified` 校验哈希后 `import()` 又重新读盘，TOCTOU 仍在 | 读一次字节→校验→同一份字节写 0600 独占快照解析，消除确认→导入窗口 | 既有 `import_verified_rejects_file_changed_after_preview` 通过 |
| High | 移动端 `?api=https://evil` 静默持久化劫持 RPC 端点，明文消息/身份外发 | `sanitizeApiBase` 仅允许同源，`?api=` 不持久化，手动设置也校验 | JS 语法门禁 + 逻辑审查 |
| Medium | 脱敏 `replace_all` 每次重建 chars Vec（O(n²)），超 10000 次剩余明文泄露 | 重写为单遍线性扫描 + 最长匹配，所有匹配必覆盖 | `redaction_no_upper_bound_leak`（10050 组全脱敏） |
| Medium | UnifyChat save 固定 `.json.tmp`，多进程 rename 互相覆盖 | 唯一 tmp + create_new + 0600 + sync_all 后 rename | 既有持久化测试通过 |
| Medium | Mesh 并发 flush 拿到同一队首，未出队者仍 `record_outgoing` 重复入库 | 仅「确实出队」者入库/计数 | e2e 13/13 |
| Medium | Mesh 接收不校验消息时间戳，恶意 relay 重放旧消息 | `is_fresh(ts, now)` ±5 分钟窗口 | `message_freshness_window` |
| Medium | Mesh channel 不参与签名，截获 P2P 改 channel 经 relay 重放；且接收侧以不可信 channel 做鉴权 | 明确 channel 为传输元数据（不签名、P2P→Nostr 降级复用 id），接收侧移除 channel 鉴权依赖，真实性由签名+去重保证 | `channel_is_transport_metadata_only` + e2e 13/13 |
| Low | GUI `rpc()` 用全局 `requestSeq` 丢弃「非最新」并发请求，状态停在旧数据 | 改为每响应按自身 id 自检（fetch Promise 本就一一对应） | 静态门禁 + 逻辑审查 |

### 边界与未采纳项

- **SQLite 账本尾部截断检测**：能直接删 DB 行的攻击者同样能篡改独立锚点表，威胁模型不对等；哈希链已防内容篡改，WAL/事务防正常截断，故不引入锚点表。
- **P2P 握手私钥持有证明**：投毒仅致消息发错地址（丢消息，非泄露），消息级签名+去重已保证真实性；加签名挑战属纵深防御，本轮不引入（依赖变动）。
- **Nostr Schnorr/x-only、file ledger fsync 批量化**：沿用 v0.3 边界说明，不引入。
- **向后兼容**：`structuredContent`/`_meta`/`resultType` 为新增字段，旧客户端忽略即可；消息签名格式仍为 v1（channel 不签名）；`initialize` 版本协商回显客户端声明值。

**验收**：`scripts/verify.sh` 全绿（fmt、workspace 全量测试、WASM 24,900B、Lean 20 jobs、GUI/移动端门禁）；bridge 17/17、ledger 14/14、unifychat 25/25、mesh 单元+e2e 全绿。

---

## 18.23 v0.6.0：工具投毒/审计加固 + MRTR 多轮交互 + 三路审查

本轮第二轮联网调研 MCP `2026-07-28` 的 **Elicitation/MRTR（InputRequiredResult）**、**工具定义漂移（rug pull / tool poisoning）**、**OAuth 2.1 audience binding / 无 token passthrough**、**OWASP Agentic 2026 excessive agency（限流/成本）**、**审计日志字段规范**，并并行三路严格审查（协议/鉴权/限流、工具目录/审计账本、前端/CLI/HITL），按 TDD 逐项修复。

### 调研结论（规范/最佳实践 → 落地）

| 规范/实践 | 要求 | 落地 |
| --- | --- | --- |
| MRTR（多轮请求） | 需要用户输入时 `tools/call` 返回 `resultType:input_required` + `inputRequests`(elicitation/create) + 可选 `requestState`；客户端带 `inputResponses` 重试，id 不同；`requestState` 不可作认证 | `pexus/mode` 进入高权限模式缺确认时返回 MRTR 响应，重试带 `inputResponses` 即确认；`requestState` opaque 回显、服务端仍以会话真实模式为准 |
| Elicitation 安全 | 敏感输入禁止 form mode、必须 URL mode | 本网关不收集密码/令牌输入（仅布尔确认），form mode 合规 |
| 工具定义漂移 | 客户端须检测工具 schema 在会话间是否被静默替换（rug pull）；annotations 不可信 | `CapabilitySnapshot` 增加 `definition_hash`；`tools/list` 暴露 `definitionsHash`、`listChanged:true`；guard 调用前 `verify_definitions`，漂移即拒绝并要求显式刷新 |
| 自声明注解不可信 | `read_only` 等自声明不能作安全决策依据 | `SideEffect::stricter()`：副作用取 catalog 真实声明与 registry 自声明的严格者，杜绝降级绕过审批/账本 |
| 审计日志字段 | 记录 outcome/status/caller；**不得存原始参数值**（密钥/PII） | 拒绝事件入账（新增 `PolicyDenied`，含 outcome/status_code/caller）；账本落盘前 `ledger_safe_view` 把 arguments/result 替换为键名+类型+12 位短哈希 |
| 值级脱敏 | 键名无害的值也可能是密钥 | `assert_no_secrets` 增加值级模式扫描（sk-/ghp_/Bearer/PEM 等），原始实参在执行前检测 |
| 审计留痕 | 拒绝也要留痕 | `Core::authorize` 的 Deny 分支写 `PolicyDenied` 事件 |

### 三路审查修复（真实缺陷）

| 级别 | 缺陷 | 修复 | 验证 |
| --- | --- | --- | --- |
| High | 账本把 `arguments`（含密钥值）与 `result`（含 fs.read 文件内容）明文落盘，`assert_no_secrets` 只查键名 | 值级扫描 + 落盘前 `ledger_safe_view` 哈希摘要 | `secret_guard_scans_values_not_only_keys` / `ledger_safe_view_never_leaks_plaintext` |
| High | genome 自声明 `read_only:true` + 空权限即可执行写/外联，跳过审批与高风险账本 | `SideEffect::stricter()` 取权威严格者 | `self_declared_read_only_cannot_downgrade_side_effect` |
| High | 工具定义无完整性基线，会话间静默替换 schema/description 客户端无感（rug pull） | 定义哈希基线 + 调用前校验 + tools/list 暴露 | `definition_drift_is_detected` |
| High | GUI 副作用工具零确认即执行 | `callTool` 对 write/external/irreversible 弹结构化确认（工具名+副作用+参数摘要） | JS 语法门禁 + 逻辑审查 |
| Medium | GUI 模式切换先改本地、rpc 不检查 isError，确认失败仍显示已切换 | 改为先 rpc 确认成功再同步本地，失败回滚并提示 | JS 语法门禁 + 逻辑审查 |
| Medium | SSH 私钥 `std::fs::write` 用默认 umask 0644，窗口期同机用户可读 | `create_new` + `0600` + `sync_all` | remote 单测 |
| Medium | CLI `--key` 明文进 argv（shell 历史 / ps 可见） | 帮助文案改为不推荐 + 运行时 stderr 警告引导 `--stdin` | cli 单测 |
| Medium | 拒绝授权无审计、`PolicyDenied` 事件缺失 | `Core::authorize` Deny 分支写账（outcome/status/caller） | `denied_authorization_is_audited` |
| Medium | MRTR 契约缺失，确认仅靠客户端自带布尔 | `pexus/mode` 支持 `input_required` + `inputResponses` 重试 | `mode_confirm_uses_mrtr_input_required` |

### 边界与未采纳项

- **请求限流 / 成本预算（OWASP excessive agency）**：Bridge 已有连接数上限(64)、头 8KB / body 1MB / WS 帧 1MB、读超时、急停；本轮未加令牌桶——误伤风险高且默认部署为 loopback 单用户，收益有限。列为后续纵深防御项。
- **OAuth 2.1 audience binding / RFC 8707 resource indicator**：本网关为本地 stdio/loopback + token header 模型，无 HTTP 远程 OAuth 授权服务器；无 token passthrough（审查确认无 query-string token、无转发）。远程 OAuth 属独立部署形态，本轮不引入。
- **P2P 握手私钥挑战 / Nostr Schnorr/x-only / 账本批量 fsync**：沿用 v0.3~v0.5 边界说明。
- **完整 Elicitation URL mode**：本网关仅收集布尔确认（无密码/令牌采集），form mode 合规，不引入 URL mode 审批流。
- **向后兼容**：MRTR 响应保留原 `content`/`error`/`isError`，旧客户端忽略新字段即可；`ledger_safe_view` 只改变落盘表示，不影响工具返回值；`PolicyDenied` 为新增事件类型（追加，非重命名）。

**验收**：`scripts/verify.sh` 全绿（fmt、workspace 全量测试、WASM、Lean、GUI/移动端门禁）；bridge 18/18、core 34/34、types 31/31、runtime 25/25、unifychat 25/25、ledger 14/14、mesh 单元+e2e 全绿；发布前密钥扫描无泄露。

---

## §18.24 v0.7.0 — MCP 发现协议强制方法 + 路由头镜像校验 + Trace 净化

> 轮次：网络调研 + 三路审查 + 加固（2026-11-30）。调研源：MCP Roadmap（下一版 2027-03-30）、MCP 2026-07-28 `server/discover` 规范、Vorp Labs MCP 运行时安全指南（2026-11-26，含 CISA KEV CVE-2026-59822）、NIST Agent Identity 十原则（2026-10-27）、OWASP Agentic Top 10、Anthropic/AAIF agent 工具设计统计。

### 调研结论（规范/最佳实践 → 落地）

| 规范/实践 | 要求 | 落地 |
| --- | --- | --- |
| `server/discover`（MCP 2026-07-28 MUST） | 服务器**必须**实现无状态发现：返回 `supportedVersions`/`capabilities`/`_meta['io.modelcontextprotocol/serverInfo']`/`instructions`，并支持缓存 | Bridge 新增 `server/discover` 方法：`resultType:complete`、`supportedVersions:["2026-07-28"]`、`capabilities`（含 `listChanged:true` + 扩展声明）、`serverInfo`、`instructions` 中英双语、`ttlMs:3_600_000`/`cacheScope:public`；加入控制面白名单（急停后仍可探测） |
| SEP-2243 路由头镜像校验 | 服务端处理 body 前须校验 `Mcp-Method`（所有 POST）/`Mcp-Name`（tools/call 等）与 JSON-RPC body 一致；网关据此路由无需解析 body。头/体拆分可绕过策略路由（CVE-2026-59822 伪造头认证绕过同类） | HTTP `/mcp` 分支新增 `validate_mirror_headers`：头存在但与 body 不一致 → `-32600 Invalid Request`；`Mcp-Name` 仅允许 tools/call/resources/read/prompts/get；GUI rpc 自动发送镜像头 |
| SEP-414 Trace 净化 | 审计只记录服务端验证过的字段，不把 caller-supplied baggage 原样落不可变日志 | `trace_meta` 只回显校验通过的 `traceparent`（`trace_id_from_traceparent` 严格格式校验）与限长 `tracestate`；**不再解析/回显 baggage**，避免反射无完整性、可含敏感 kv 的内容 |
| Server Instructions（官方 2026-11 实践） | 服务端应在发现响应中提供 LLM 使用手册，降低工具误用 | `server/discover.instructions` 中英双语说明调用顺序、副作用确认、MRTR 与 trace 传递 |
| stdio 兼容探测 | 同时支持新旧版客户端应先发 `server/discover` | GUI `boot()` 启动时调用 discover，记录协议版本到状态栏（`protocol-info`） |

### 变更清单

- `crates/pexus-bridge/src/lib.rs`：`server/discover` 方法 + 控制面白名单；`validate_mirror_headers` + HTTP 分支接入；`trace_meta` 净化（丢弃 baggage、校验 traceparent、限长 tracestate）；移除 `baggage` 解析；3 个新单测。
- `crates/pexus-types/src/events.rs`：`ledger_safe_view` 中 `Bool(b)` → `Bool(_)` 消除未使用变量警告。
- `scripts/ui-verify/transport_http.py`：`rpc_raw` 分离 + discover 检查 + 镜像头一致放行/不一致拒绝端到端验证。
- `ui/src/app.js`、`ui/index.html`：rpc 发送 `Mcp-Method`/`Mcp-Name`；boot 做 discover 探测；新增 `protocol-info` 状态栏元素。

### 边界与未采纳项

- **强制要求头存在**：规范在 Streamable HTTP POST 上声明 `Mcp-Method`，但为兼容本地旧客户端与 stdio 迁移期，本实现采取「头存在则严格校验、缺失则放行」策略；头/体不一致一律拒绝，保留防绕过的核心安全属性。后续可在明确客户端基线后升级为强制。
- **错误码分区**：JSON-RPC `-32020..-32099` 为 MCP 规范保留段；本实现新错误沿用标准 `-32600 Invalid Request`（语义最贴切），急停 `-32000` 为 JSON-RPC 通用 server error 段（合法），不改动以避免回归。
- **NIST 十原则其余项**（独立 agent 身份、scope 衰减、短期可撤销令牌、签名委托）：本网关为 loopback 单用户本地模型，无远程 OAuth 授权服务器；沿用 v0.6 边界，不引入独立身份体系。
- **Progressive discovery / Tools 结果形状重设计**：属 MCP 路线图（2027-03-30）在研项，尚未进入正式规范；本轮不前瞻实现。

**验收**：`scripts/verify.sh` 全绿；bridge 21/21（新增 discover/头镜像/trace 净化 3 项）；HTTP 承载脚本新增 3 项端到端检查；JS/Python 语法门禁通过。

---

## §18.25 v0.8.0 — tools/list 缓存作用域修正 + 失控循环检测 + 依赖最小面

> 轮次：网络调研 + 审查 + 加固（2026-11-30）。调研源：MCP Roadmap（Agentic Messaging：Tasks SEP-2663 / subscriptions-listen；下一版 2027-03-30）、MCP 工具发现规范（pagination / cacheScope public-vs-private）、OWASP Agentic Top 10（ASI08 级联失败、ASI03 身份特权滥用、ASI04 供应链）、NIST Agent Identity 十原则、agent 成本控制实践（repeated-signature 检测 / 预算 / kill switch，含 $6531 真实失控账单案例）、渐进式发现（<20 工具无需强上）。

### 调研结论（规范/实践 → 落地）

| 规范/实践 | 要求 | 落地 |
| --- | --- | --- |
| `cacheScope` 语义（MCP 工具发现规范） | `public` 仅当列表对所有调用者相同；依赖请求者（如按 scope/mode 过滤）必须 `private`，共享网关不得跨授权上下文复用 | **修正真实缺陷**：`tools/list` 按 mode/session 过滤（PTC 15→6）却声明 `public`，存在跨上下文旁路风险；新增 `RpcHandler::tools_cache_scope()` 默认 `private`，ttl 5min→60s；`server/discover` 保持 `public`（对所有调用者一致） |
| OWASP ASI08 级联失败 + runaway loop | 对重复工具签名检测并熔断；防止注入诱导的无限重试放大副作用/成本 | Bridge 层新增循环检测：`session+correlation+name+args` 签名计数，超阈值（默认 8，可配置/可关闭）返回 `LOOP_DETECTED` 结构化错误，在执行/guard 之前阻断；按 correlation 分组避免跨任务误伤 |
| OWASP ASI04 供应链最小面 | 移除未使用依赖，缩小攻击面 | 移除 bridge 未使用的 `pexus-core` 依赖（消除 `unused dependency` 警告） |
| Agent 循环检测最佳实践 | 签名**不得包含 volatile 字段**（如 trace/correlation）否则掩盖循环；但需按任务分组 | 签名排除 correlation（用 args 内容），计数 key 含 correlation 做任务隔离——兼顾「归并语义重复」与「不跨任务误伤」 |
| 渐进式发现 / Tasks / subscriptions-listen | 官方路线图在研（SEP-2663 Tasks、分页 nextCursor、listChanged 通知流）；<20 工具无需强上 | 本轮不前瞻实现：当前 15 工具 <20，全量注册开销可接受；Tasks/订阅推送属 2027-03-30 路线图，记录待跟进 |

### 变更清单

- `crates/pexus-bridge/src/lib.rs`：新增 `tools_cache_scope()` trait 方法（默认 private）；`tools/list` 修正缓存语义；Bridge 新增 `loop_counts`/`loop_threshold` 与 `note_tool_call`/`clear_loop_counts`/`with_loop_threshold`；`tools/call` 入 guard 前做循环检测；`actionable_error` 加 `LOOP_DETECTED`；2 个新单测。
- `crates/pexus-bridge/Cargo.toml`：移除未使用 `pexus-core`。
- `scripts/ui-verify/transport_http.py`：新增 `cacheScope=private` 端到端检查。
- `docs/implementation-status.md`：追加本轮记录。

### 边界与未采纳项

- **循环检测 vs 网络层限流**：v0.6 未采纳的是「网络层请求限流」（loopback 单用户误伤风险高）；本轮采纳的是「应用层重复签名检测」——针对 agent 失控循环，语义不同。阈值默认 8 宽松、可通过 `with_loop_threshold(0)` 关闭，避免误伤批量处理。
- **签名 args 归一化**：当前用 `serde_json::Value` 的默认序列化（无 `preserve_order` feature 时对象键有序），语义等价的调用可归并；未做深度规范化（如数组顺序无关），属后续增强。
- **Tasks(SEP-2663) / subscriptions-listen / nextCursor 分页**：属 MCP 路线图在研项，当前 15 工具规模无需；记录待跟进，不在本轮过度设计。
- **per-run token/cost 预算**：预算字段存在于 `SubagentSpec.budget`，但运行时未强制执行 token/cost 累计（本地 stdio/loopback 模型成本由宿主侧控制）；本轮不引入内部计价。

**验收**：`scripts/verify.sh` 全绿；bridge 23/23（新增 cacheScope/循环检测 2 项）；HTTP 承载新增 1 项（共 16 项）；依赖警告消除。

---

## §18.26 v0.9.0 — 循环计数器有界化 + token 常量时间比较

> 轮次：网络调研 + 审查 + 加固（2026-11-30）。调研源：MCP 2026-07-28 Elicitation 双模式（Form/URL）安全红线与 Roots/Sampling 弃用（SEP-2577）、提示注入参数投毒研究（FactAuthBench / CapLite / multi-CaMeL，2026-10/11）、长生命周期运行时状态边界与回收（marmot-protocol runtime-state-bounds）、Rust 后端无界 HashMap OOM 防护实践、Cooklang 轮询客户端内存泄漏修复（含两等待者竞态 code review）。

### 调研结论（规范/实践 → 落地）

| 规范/实践 | 要求 | 落地 |
| --- | --- | --- |
| 长生命周期状态必须有界（marmot-protocol / Rust 后端实践） | "Every long-lived collection must have a defined lifecycle: creation, accounting, eviction/expiry, reclamation, with an enforced bound. Unbounded growth is a contract violation, not a latent leak." | **修复真实缺陷**：v0.8 的 `loop_counts` 只增不减，`clear_loop_counts` 无任何调用者——长运行服务必然 OOM。引入容量上限（4096）+ TTL（15min）双保险，写入路径摊还淘汰，容量打满且全新鲜时硬截断。 |
| 句柄/状态精确匹配（非子串） | 状态句柄须不可猜测、绑定上下文、精确比对；子串匹配会造成跨上下文串扰 | **修复真实缺陷**：旧 `clear_loop_counts` 用 `k.contains(correlation)`，"run-1" 会误删 "run-10"；改为 `session\x1fcorrelation\x1f` 完整前缀等值匹配。 |
| 大输入不得直接驻留为缓存 key（无界缓存防护） | 缓存 key 应对大 payload 取摘要；"如果只增不减，即使单个条目很小，长时间运行也会耗尽内存" | **修复真实缺陷**：旧签名把完整 `args`（可达 1MB body）拼进 key；改为 `DefaultHasher` 生成 16 位十六进制摘要（定长、键序无关），内存放大消除。 |
| token 认证抗时序侧信道（MCP 安全清单） | 凭据比对应常量时间，避免逐字节 early-exit 泄露 | `authenticated()` 改用 `constant_time_eq`：长度不等仍逐字节累积差异，不短路。 |
| Elicitation 安全红线（Form 禁收凭据 / 敏感交互走 URL） | 服务器 MUST NOT 用 Form 模式请求密码/API key/token；敏感交互 MUST 走 URL 模式 | **已符合，无需改**：本实现 MRTR 的 `elicitation/create` 仅收集布尔确认（`confirm: true`），不收集任何凭据；`requestState` 为 opaque 回显、不作认证依据。 |
| Roots/Sampling 弃用（SEP-2577，2026-07-28） | Roots/Sampling 已弃用，改走 InputRequiredResult + 工具 schema 显式参数 | **已符合，无需改**：本实现从未声明 roots/sampling 能力；路径/目录通过工具 schema 参数传入并独立校验。 |
| 参数投毒防御（FactAuthBench ASR 93%，CaMeL/CapLite） | "动作完整 ≠ 参数完整"，动作正确但参数被换能绕过动作级防御 | 记录边界：本网关在 guard 层做值级密钥扫描 + 副作用分级 + MRTR 确认，但**不追踪参数来源**（属 LLM/宿主层职责）；不引入 CaMeL 双 LLM 解释器（2.8× token 开销、本地 loopback 场景不适用）。 |

### 变更清单

- `crates/pexus-bridge/src/lib.rs`：
  - `loop_counts` 值类型 `usize` → `LoopEntry { count, last_seen: Instant }`；新增 `LOOP_MAX_ENTRIES=4096`/`LOOP_TTL=15min` 常量。
  - 新增 `evict_expired_counts()`（高水位摊还淘汰 + 硬截断）、`call_signature()`（u64 摘要定长）。
  - `clear_loop_counts(session, correlation)` 改完整前缀精确匹配（新增 session 参数）。
  - `note_tool_call()` 写入前摊还淘汰，key 用 `\x1f` 分隔 + 摘要。
  - `authenticated()` 改用 `constant_time_eq`；新增该函数。
  - 4 个新单测（精确清理/摘要定长键序无关/有界 TTL 淘汰/常量时间比较）。
- `crates/pexus-bridge/Cargo.toml`：`parking_lot` 移入 dev-dependencies（仅测试用），消除警告、缩小生产依赖面。
- `docs/implementation-status.md`：追加本轮记录。

### 边界与未采纳项

- **淘汰时机**：`evict_expired_counts` 在写入路径调用，长度 < 高水位（4096）时立即返回，正常负载近乎零开销；仅在高频不同签名刷屏触发 O(n) 扫描。未引入后台清理线程（避免额外并发复杂度）。
- **CaMeL / multi-CaMeL 参数来源追踪**：属系统级架构（特权 LLM + 隔离 LLM + 能力策略解释器），token 开销 2.8×、正常效用下降明显；本地 loopback 单用户网关场景不适用，记录待评估。
- **Elicitation URL 模式**：v0.6 已记录未采纳（需外部授权服务器）；当前 MRTR 仅布尔确认，无敏感凭据交互需求。
- **token 长度泄露**：`constant_time_eq` 用 `a.len() ^ b.len()` 初始化差异并逐字节比较到 max 长度，避免 early-exit，但长度本身仍可从网络请求长度观测（loopback 场景风险可忽略）。

**验收**：`scripts/verify.sh` 全绿；bridge 27/27（新增 4 项）；生产依赖警告消除。

---

## §18.27 v0.10.0 — 工具结果可信边界：隐藏指令剥离 + 不可信围栏

> 轮次：网络调研 + 审查 + 加固（2026-11-30）。调研源：MCP 官方安全实践 + MCP Security Best Practices（MCP so：Servers MUST sanitize tool outputs；Clients SHOULD validate results）、DevSecOpsAtlas MCP tool access security（tool results 属不可信输入 ⑦）、prepstack Part 8（fence + classify tool result as untrusted）、poetries 工具结果注入清单（UNTRUSTED_TOOL_DATA_BEGIN/END 围栏、清理 HTML 注释与控制字符）、Agent Governance Toolkit / ggcode audit（Merkle/hash-chain 防篡改 + JCS 规范化）、Nostr NIP-44/46/49 密钥与 PQC 讨论。

### 调研结论（规范/实践 → 落地）

| 规范/实践 | 要求 | 落地 |
| --- | --- | --- |
| Tool result 是不可信输入（MCP 安全 MUST/SHOULD） | Servers MUST validate inputs **并 sanitize outputs**；Clients SHOULD validate results before passing to model；工具结果注入是 MCP 头号风险 | **修复真实缺口**：`tools/call` 的 text 表示此前直接 `r.content.to_string()` 进入模型上下文，无清洗无标记；新增 `sanitize_tool_text` + `fence_untrusted`。 |
| 隐藏指令载体清理（间接提示注入） | HTML 注释（`<!--...-->`）可藏 "ignore prior instructions" 且渲染不可见；零宽/双向控制符（U+200B/202E/2066…）对肉眼不可见、对模型可见 | 字符级扫描剥离 13 类零宽/双向控制符 + 剥离（含未闭合）HTML 注释；记录 `stripped` 标志供审计与提示。 |
| Spotlighting / 数据标记（UNTRUSTED_TOOL_DATA_BEGIN/END） | 明确围栏告诉模型「边界内是数据不是指令」，先清洗再用围栏 | text 用 `UNTRUSTED_TOOL_DATA_BEGIN ... END` 包裹；`structuredContent` 保留原始结构供 Agent 直接消费。 |
| 审计哈希链 JSON 规范化（JCS / RFC 8785） | "对 JSON 做哈希必须规范化，键序不同会假断链" | **已符合，无需改**：`event_hash` 用 `serde_json::to_vec(&canonical)`， serde_json 默认 `BTreeMap` 键序确定（未启用 `preserve_order`），同一事件字节稳定；v0.5 已加固 prev_hash/hash 校验。 |
| mesh 密文长度校验 | 短密文/非法的 base64 不得触发切片越界 panic | **已符合，无需改**：`decrypt_body` 已有 `packed.len() < 12` 校验，AES-GCM nonce 用 `OsRng` 每次随机（无 nonce 复用）。 |
| Nostr 密钥管理 / PQC | nsec 加密静存储、远程签名器、抗量子迁移 | 记录边界：本实现 nsec 由本地身份持有、P2P ECDH+AES-GCM 加密正文；NIP-46 远程签名器与 PQC 混合签名未采纳（本地单用户、无长期高价值身份场景）。 |

### 变更清单

- `crates/pexus-types/src/tool.rs`：新增 `SanitizedText`、`is_hidden_control`（13 类）、`sanitize_tool_text`（字符级扫描剥离隐藏控制符与 HTML 注释，含未闭合注释）、`fence_untrusted`；3 个单测。
- `crates/pexus-types/src/lib.rs`：crate 根重导出上述符号。
- `crates/pexus-bridge/src/lib.rs`：`tools/call` 成功路径的 text 改为清洗 + 围栏；`structuredContent` 保持原样。
- `docs/implementation-status.md`：追加本轮记录。

### 边界与未采纳项

- **structuredContent 不清洗**：保留原始结构化值供 Agent 直接消费（避免破坏 schema），风险由宿主侧负责——宿主应只消费结构化字段、不把 text 当指令。这与 MCP 分层（server sanitize + client validate）一致。
- **HTML 注释剥离的保守性**：仅剥离明确的 `<!--...-->` 与 13 类隐藏控制符；不重写/转义可见文本，避免破坏合法输出（如代码中的 `< !` 字面）。`stripped` 标志供上层审计提示。
- **Merkle 树审计**：调研提及 Merkle inclusion proof（O(log n) 证明）；本实现为线性 hash chain（v0.5 已严格校验），本地单用户规模无需 Merkle 树，记录待评估。
- **外部锚点（Sigstore Rekor / RFC 3161）**：hash chain 仅 tamper-evident 非 tamper-proof，防「重算全链 + 换链头」需外部锚定；本地 loopback 场景无 SIEM/WORM，记录为运维侧职责。
- **Nostr PQC / NIP-46 bunker**：见上表，未采纳。

**验收**：`scripts/verify.sh` 全绿；types 28/28（新增 3 项）、bridge 27/27；HTTP/stdio 承载子串断言兼容围栏。

---

## §18.28 v0.11.0 — 三路子代理深审：脱敏绕过 / panic 终止 / SSH 校验 / 资源边界 / 并发竞态

> 轮次：网络调研 + 3 路并行子代理审查 + 加固（2026-12-01）。子代理分工：①网络调研（MCP 2026-07-28 changelog、MCP 安全最佳实践、CHI 2026 确认 UI 研究、供应链 CVE）；②深审 runtime/model/cli/keyring/remote/subagent；③深审 unifychat/formats/compat/mirror/external。所有缺陷均由子代理在独立临时工程复现后提交。

### 调研结论（规范/实践 → 落地）

| 信号 | 判断 | 落地 |
| --- | --- | --- |
| MCP 2026-07-28 changelog（SEP-2575） | `logging/setLevel`、`notifications/initialized`、`ping` 已移除；Logging/Roots/Sampling 弃用，日志走每请求 `_meta.logLevel` | 记录：本实现保留 `ping` 作兼容探测（承载脚本依赖），不新增已弃用原语 |
| 错误码分区 / 进度 / completion | `-32020..-32099` 规范保留；progress 仅由 `_meta.progressToken` 触发；completion 未实现应回 -32601 | 记录待评估，本轮聚焦已复现缺陷 |
| CHI 2026 确认 UI 研究 | 中间确认点比末端确认更受偏好（-13.54% 耗时） | 记录；本实现 MRTR 已在不可逆副作用前确认 |
| 供应链 CVE（CVE-2026-111091/55580/75130） | 配置文件加载前须信任校验、安全策略默认须开启、指令须清洗 | 记录；本地 loopback 场景沿用既有 token/host 校验边界 |

### 审查确认并修复的真实缺陷（9 项）

| # | 严重度 | 位置 | 缺陷 | 修复 |
| --- | --- | --- | --- | --- |
| 1 | High | `pexus-model` redact | marker `api_key":` 吞掉左引号后 skip=0，明文值绕过脱敏进日志 | 重写扫描：跳前导引号/空白后整体吞到值边界 |
| 2 | High | `pexus-unifychat` import | 只脱敏 `content`，title/project_name/tool_calls.input/attachments 明文落盘 | 新增 `redact_conversation` + 递归 `redact_value`（含敏感 key 名整体抹除） |
| 3 | Medium | `pexus-unifychat` match_api_key | marker 大小写敏感，API_KEY= / Api-Key: 漏脱敏 | ASCII 不敏感匹配 + 补 token=/password:/access_token= 变体 |
| 4 | High | `pexus-compat` invoke | crash 后 `get_mut().unwrap()` 必 panic（release panic=abort 终止网关） | 重新查表，缺失则返回 NotFound |
| 5 | High | `pexus-mirror` glob_match | 递归实现：`pattern="*"` + 20 万字符栈溢出，`*a*a*a...` 多项式回溯 | 迭代 DP + 4096 长度上限 |
| 6 | High | `pexus-remote` host key | `format!("{key:?}")` Debug 串与 known_hosts blob 比对永不匹配，严格模式全失败且无法防 MITM | 用 `PublicKey::to_openssh()` 提取 blob 精确比对 |
| 7 | High | `pexus-remote` exec | wait 循环无超时（软约束失效）+ 输出循环结束后才截断（期间可 OOM） | `tokio::time::timeout` 包裹 + 循环内上限检查 |
| 8 | Medium | `pexus-remote` ensure_connected | read/write 两次加锁间并发移除 → unwrap panic | 单 write 临界区内检查+更新 |
| 9 | Medium | `pexus-subagent` finish | 阻塞执行期间并发 cancel 被 Completed 覆盖，误报成功 | 仅 Running/Spawning 才落终态，Cancelled 保留 |
| 10 | Medium | `pexus-unifychat` normalize_epoch | `i64::MIN.abs()` 溢出 | `unsigned_abs()` + `checked_mul` |
| 11 | Low | `pexus-model` add_provider | 非幂等重复 push | 按 id 去重更新 |

### 变更清单

- `crates/pexus-model/src/lib.rs`：redact 重写 + 单测；add_provider 幂等。
- `crates/pexus-unifychat/src/lib.rs`：match_api_key 大小写不敏感 + 变体；`redact_conversation`/`redact_value` 全字段递归脱敏 + 2 单测；导入路径改调 redact_conversation。
- `crates/pexus-unifychat/src/formats.rs`：normalize_epoch 溢出修复 + 测试补充。
- `crates/pexus-compat/src/lib.rs`：invoke 重新查表 + panic 回归测试。
- `crates/pexus-mirror/src/lib.rs`：glob_match 迭代 DP + 边界测试。
- `crates/pexus-remote/src/{lib.rs,russh_transport.rs}`：host key 结构化比对、exec 超时+输出上限、ensure_connected 单临界区。
- `crates/pexus-subagent/src/lib.rs`：终态竞态修复。
- `docs/implementation-status.md`：追加本轮。

### 边界与未采纳项

- **remote exec 证书 host key**：`PublicKeyOrCertificate::Certificate` 场景 fail-closed 返回 false（证书由 kex 层单独校验），本地部署以普通公钥为主，可接受。
- **mirror glob 4096 上限**：超过上限的 pattern/text 直接返回 false（fail-closed），镜像 API 名与工具名远低于此阈值。
- **MCP 错误码/进度/completion**：本轮先修已复现缺陷，协议增强记录待跟进。

**验收**：`scripts/verify.sh` 全绿；新增 7 个单测（redact 引号绕过/大小写/嵌套脱敏/glob 边界/compat crash/epoch MIN 等）；全部修改 crate 测试通过。

## §18.29 v0.12.0 — 规范再对齐：SEP 错误码分区 / resultType 全覆盖 / 确定性排序 / 输出有界

### 调研结论（2026-12-01）

- **依赖安全**：tokio 1.54.0 `Interval::poll_tick` UAF（RUSTSEC-2026-0384，已 yanked，修复 1.54.1）与 russh 客户端 EXT_INFO 无界累积（CVE-2026-116773，修复见 0.61+）、russh agent 帧无界分配（RUSTSEC-2026-0154，修复 0.60.3）。核对本仓 `Cargo.lock`：tokio 1.54.1、russh 0.65.4，**均已在修复版本之上，无需动作**。
- **MCP 2026-07-28 错误码分区**（changelog Minor #12）：`-32000..-32019` 实现自定义，`-32020..-32099` MCP 保留；`HeaderMismatchError` 正式分配 **-32020**（此前草案 -32001）。
- **SEP-2322**：所有 result 必带 `resultType`（客户端对旧服务器省略时按 complete 处理，但我们自己就是新协议服务器，必须发）。
- **SEP-2575**：`_meta` 声明的 protocolVersion 不受支持 → `UnsupportedProtocolVersionError` **-32022**（此前仅 initialize 回显声明值，未校验）。
- **tools/list 确定性排序（SHOULD）**：供客户端缓存、提升 LLM prompt cache 命中率。
- **结果 `_meta` 携带 `io.modelcontextprotocol/serverInfo`（SHOULD）**。
- **Agent 工具趋势**（Claude Code/Codex CLI 等）：每工具输出限额（Codex `output_token_limit`）成为标配——单次工具输出过大撑爆宿主上下文是常见成本事故。

### 变更清单（TDD：先红后绿）

- `crates/pexus-bridge/src/lib.rs`：
  1. `validate_mirror_headers` 三处 `-32600` → **`-32020 HeaderMismatchError`**（SEP 错误码分区）。
  2. 新增 protocolVersion 校验：`_meta.io.modelcontextprotocol/protocolVersion` 不支持 → `-32022`（`server/discover` 例外，它本身是版本探测入口）。
  3. 最终 wrap 统一为漏标 `resultType` 的分支补 `"complete"`（SEP-2322 全覆盖；`input_required` 分支不受影响）。
  4. 新增 `MAX_TOOL_OUTPUT_BYTES = 256 KiB` + `truncate_tool_text()`：tools/call 文本输出超限按 UTF-8 字符边界截断并附双语 TRUNCATED 标记（含丢弃字节数）；`structuredContent` 不截断。
  5. tools/call 结果 `_meta` 增加 `io.modelcontextprotocol/serverInfo`。
- `crates/pexus-core/src/catalog.rs`：`visible_tools` 输出按工具名确定性排序（修复 HashMap 迭代序漂移）。
- `scripts/ui-verify/transport_http.py`：镜像头不一致期望改 `-32020`。
- `ui/src/app.js`：注释同步。
- `Cargo.toml`：workspace 版本 0.11.0 → 0.12.0。

### 测试

- bridge 27→**32/32**（新增：`header_mismatch_uses_dedicated_error_code`、`unsupported_protocol_version_returns_32022`、`tools_call_error_result_carries_result_type`、`large_tool_output_is_truncated`、`tools_call_result_meta_carries_server_info`）。
- core 34→**35/35**（新增：`visible_tools_are_deterministically_sorted`）。
- 全 workspace 51 个套件 0 失败；stdio 端到端 **11/11**；HTTP 端到端 **16/16**。

### 未采纳项

- **`x-mcp-header`（SEP-2243 自定义头透传）**：允许工具参数注入任意 HTTP 头，与"工具结果不可信"边界冲突，供应链最小面原则下不实现。
- **`-32002`→`-32602` resource not found 重编**：本服务器未实现 resources 端点，无适用场景。
- **`subscriptions/listen`**：无服务端到客户端变更通知需求（tools/list 已有 definitionsHash 漂移检测替代），暂缓。
- **tasks 扩展（SEP-2663）**：subagents 已用自有句柄模型，迁移收益低。

**验收**：clippy 除既有 pty.c 环境警告外无新告警；`cargo fmt` 通过；密钥扫描通过；commit + tag v0.12.0 + GitHub Release。

## §18.30 v0.13.0 — 三路并行审查：SSH 命令注入 / 跨主机 key / 递归脱敏 / 有界化

### 审查方式

用户授权最多 3 个 subagent，并行三路独立深审（协议层 / 安全边界 / 并发状态机），
主会话逐条核实（subagent 报告仅代表意图，需读代码验证），TDD 先红后绿。
外部调研：OWASP ASI 2026 / CSA MCP Security / agentic-security review guide —
确认「工具结果不可信」「schema 完整性」「权限最小化」「有界化」为共识防御方向。

### 核实后确认并修复（11 项）

| 严重性 | 问题 | 修复 |
|---|---|---|
| **Critical** | `RemoteTarget::command_allowed` 只比首 token：`git status; id` 绕过白名单 | 拒绝 shell 元字符/换行/控制符（fail-closed） |
| **Critical** | `exec` 的 cwd 裸拼 `cd {cwd} && {command}`：`/tmp; id #` 注入 | cwd 同拒绝元字符 |
| High | `sync` 只查顶层 `secrets`：嵌套 `{"a":{"secrets":...}}` 原文写远端 | 递归扫描整棵 JSON（键名+值模式，深度 64 上限） |
| High | known_hosts 忽略 hosts 列：任一已登记 key 可用于另一主机（DNS 劫持 MITM） | 按目标 host 匹配，支持别名/端口/通配符，hashed 条目 fail-closed |
| High | `tools/call` Err 分支直回显 `e.to_string()`，绕过 v0.10 围栏/清洗/截断 | Err 复用 Ok 出口：sanitize + truncate + fence |
| Medium | `initialize` 的 `params.protocolVersion` 回显任意版本，与 `_meta` 的 -32022 校验双轨 | 统一校验，不支持版本返回 -32022 |
| High | `LedgerWriter::append` → `append_inner` 不调 `enforce_retention`：内存索引无界 | 追加后执行留存策略 |
| High | `close_session` 只 shrink，sessions/snapshots 表项永不删 | 新增 `remove_session` 彻底清理 |
| High | mesh inbox/pending 无容量上限：内存与 inbox.json 无限增长 | `MAX_MESSAGES=10_000`，FIFO 淘汰 |
| High | subagent 终态 handle（含 result）永不回收 | `MAX_TERMINAL_HANDLES=1000`，按创建时间淘汰终态，运行中不淘汰 |
| Medium | `redact` 缺 `"token":` / `"secret":` 等 JSON 键名 marker | 补 5 类键名 marker（与 v0.11 敏感 key 逻辑呼应） |

### 核实后未采纳（附理由）

- **MRTR `confirm_mode` 直接 accept 绕过**：`requestState` 是 opaque 回显、不是认证依据（v0.6 已明确）；
  高权限模式确认由 `handler.set_mode(session, t, confirm)` 的服务端会话状态决定，
  且 `confirm=true` 是调用方显式声明（本地桥接无远程认证边界），无需绑定 state。
- **session 参数伪造读他人账本**：本地单用户运行时，session 是逻辑隔离而非认证边界；
  网络入口（HTTP/WS）由 loopback 绑定 + 调用方进程信任模型约束。
- **file_read 路径穿越**：SFTP 需服务端 realpath 才能安全规范化（本地 symlink 无法判定），
  误伤合法符号链接风险高于收益；file_write 已有审批。
- **FileLock stale 判定非原子**：改用 flock 需引入 libc 依赖，当前单进程 + 5s 租约 + 重读链尾
  已覆盖主要场景，列为后续。
- **initialize 回显请求版本**：已在本次统一为 -32022 校验。

### 测试与验收

- 新增 11 个回归测试：命令元字符拒绝（types）、exec cwd 注入（remote）、嵌套密钥拒绝（remote）、
  host key 主机绑定（russh_transport）、Err 围栏（bridge）、initialize 版本（bridge）、
  会话清理（core）、writer 留存（ledger）、inbox 有界（mesh）、终态 handle 有界（subagent）、
  JSON 键名脱敏（model）。
- 全 workspace **260 个测试 0 失败**（v0.12: 249 → +11）；`verify.sh` 全部通过（含 Lean/WASM 门禁）。
- stdio 端到端 **11/11**、HTTP 端到端 **16/16**。

**发布**：commit + tag v0.13.0 + GitHub Release。

## §18.31 v0.14.0 — 三路新角度审查：失败模式 / 前端边界 / 反序列化边界

### 审查方式

用户再次授权最多 3 个 subagent。本轮刻意指定**前几轮未覆盖的新角度**：
① 前端 UI 与移动端 P2P/Nostr；② 错误路径/fail-open/部分失败；③ 反序列化与整数语义。
主会话逐条读代码核实，12 条 finding 中 7 条确认修复，2 条未采纳（理由如下），
其余与主路径重叠。外部调研：OWASP Agentic ASI 2026 落地清单进一步印证
「外部内容不可信」「失败必须上抛」「工具边界参数校验」「有界化」为共识。

### 修复项（TDD 先红后绿）

| 严重性 | 问题 | 修复 |
|---|---|---|
| High | `Runtime::halt` 中 `core.halt()?` 失败会跳过 `remote.halt`，远端 SSH 未断却报成功 | 两阶段都执行并聚合错误；bridge `/halt` HTTP 不再吞错，失败回 500 |
| Medium | `policy::glob_match` 递归无上限（mirror 同款已修、此处遗漏），长串指数回溯/栈溢出 | 迭代 DP + 4096 上限 fail-closed |
| Medium | unifychat `timestamp` 中 `u64 as i64` 回绕、`f64 as i64` 对 NaN/Inf/1e300 饱和转换 | `i64::try_from` + `is_finite()` + 范围检查，越界返回 None |
| Medium | mesh `conversations` 无上限（上轮只修 inbox/pending）：恶意 relay 推不同新公钥撑爆索引与 inbox.json | `MAX_CONVERSATIONS=1000`，按 last_ts 淘汰最旧 |
| Medium | P2P Hello 仅校验 hex 长度就登记路由，无私钥所有权证明，断线不清理 | `remember_peer` 去重+256 上限，连接结束 `forget_peer_addr` 清理 |
| Medium | mesh 后台启动失败仅 eprintln 仍返回 Ok，P2P/Nostr 全挂却报正常 | `mesh_degraded: AtomicBool`，失败置位并经 `system_status` 暴露 |
| Low | 前端 `Number(ts)||Date.now()` 把 ts=0/非法值误显示为「现在」 | `Number.isFinite` 判定，缺失显示 `—` |

### 未采纳（附理由）

- **CLI `--output-json` 仅 3 处命令用 `emit_info`**：信息型命令输出结构统一化涉及全部 CLI 子命令与
  Agent 侧解析契约变更，属独立重构，本轮不混入安全修复；记录为后续。
- **`tools/call` 不校验 session 已 init**：本地单用户运行时，session 是逻辑隔离非认证边界；
  无快照时 `verify_definitions` 放行是 v0.4 起明确向后兼容约定，测试/内部调用依赖之。

### 核实为误报/已覆盖

- 前端 XSS：动态渲染均走 textContent/esc，无 eval/new Function；API Key 不明文存 localStorage。
- mesh 签名：覆盖 from/to/ts/body/id，Nostr 事件与内层消息双重验签，5min 新鲜度+有界去重有效。
- 批量操作部分失败：现有 import/sync 路径均返回明确错误，不静默吞错。

### 测试与验收

- 新增 6 个回归测试：halt 远端断开、glob 有界、时间戳溢出、conversations 有界、P2P 路由清理、前端静态门禁（现有门禁覆盖）。
- 全 workspace **266 个测试 0 失败**（v0.13: 260 → +6）；verify.sh 全部通过（含 Lean/WASM 24,900 字节）。
- stdio 11/11、HTTP 16/16 端到端通过。

**发布**：commit + tag v0.14.0 + GitHub Release。

## §18.32 v0.15.0 — 三路指定模型审查：数据链完整性与成功性

### 审查方式

用户指定模型路由（HY4 Free / GLM 5.3 Flash ×2），先查本地路由名确认
`hy4flash-free` / `glm-5.3-flash`，三个 subagent 并行深审（账本哈希链 / mesh 投递 / 运行时状态机），
本轮**不联网调研**，主会话逐条读代码核实。15 条 finding 中 13 条确认修复，2 条未采纳。
指定模型路由全部按预期工作，无自动降级。

### 修复项（TDD 先红后绿，13 项）

**账本数据链（pexus-ledger）**

1. **[High] ts_ms 补齐在 hash 之后**：`ts_ms=0` 事件落盘 hash 基于旧值，重载重算不一致 →
   账本拒载、全链不可用。**修复**：先补 ts_ms 再算 hash。
2. **[Medium] open 不执行留存**：历史超限文件加载后 stats/query 暴露全部事件，直到下次写入才收缩。
   **修复**：构造后立刻 `enforce_retention()`。
3. **[Medium] 畸形尾行零容忍**：断电留半条记录使 open 与 append 全盘失败。
   **修复**：仅容忍文件末尾无换行的残缺行（告警跳过），中间行仍严格报错。
4. **[Low] fsync 失败内存/磁盘撕裂**：磁盘已写完整行但内存未推进，运行期 replay 缺事件。
   **修复**：fsync 失败时按写前长度回滚尾行。
5. **[Low] 淘汰只重建 by_causation**：tombstones/redactions 残留，stats 虚高且 stale 规则堆积。
   **修复**：按保留 id 同步过滤两个集合。

**mesh 投递与持久化（pexus-mesh）**

6. **[High] restore 静默丢弃畸形 JSON**：磁盘满半截文件被清空且下次 persist 直接覆盖。
   **修复**：重命名为 `.json.corrupt.bak` 保留证据 + 告警后从空载入。
7. **[Medium] flush_pending 队首阻塞**：不可达队首永远重试，后续可达消息饿死。
   **修复**：失败消息轮转到队尾（真实 P2P 监听测试验证 m2 确被投递）。
8. **[Medium] 去重依赖 inbox 本身**：容量淘汰后新鲜度窗口内重放重复入库。
   **修复**：独立有界（20,000）去重集合 `SeenIds`，序列化进 MeshStore，重启后仍生效。
9. **[Low] persist 三次独立读锁**：并发写入产生撕裂快照。
   **修复**：同一临界区持有全部读锁构造一致快照。
10. **[Low] last_ts 被发送方时钟直接覆盖**：偏慢时钟令会话排序倒退、淘汰误删。
    **修复**：`c.last_ts = c.last_ts.max(msg.ts)`（两处）。

**运行时与 RPC 数据链（pexus-runtime / pexus-core / pexus-bridge）**

11. **[High] 执行器 panic 未捕获**：穿透 handle() 杀死 stdio 服务，correlation 账本零痕迹。
    **修复**：`catch_unwind` 转失败 ToolResult 并照常落账。
12. **[High] commit 失败丢结果**：工具已执行（副作用已发生）却整体返回 Err，客户端重试→重复副作用。
    **修复**：结果照常返回并标注「账本审计降级」，日志告警补救。
13. **[Medium] drift 无恢复入口**：`refresh_snapshot` 仅内部可见，错误文案要求「显式刷新」却无路径。
    **修复**：`core.refresh_session` → `runtime.refresh_session` → RPC `session/refresh`
    （与 init_session 共用 registry epoch 权威源）；`subagents/spawn` 纳入循环检测防重复副作用。

### 未采纳（附理由）

- **definitionsHash 不覆盖 registry 权限声明**：guard 在每次调用时实时从 registry 读取权限/enabled
  （权威源），收紧立即生效、放宽仍受 catalog 可见性/schema 双重约束；把 registry 快照并入
  defs hash 会与「rug pull 检测只看工具定义」语义混淆，列为后续独立设计。
- **P2P 路由表重启后不持久化**：relay 兜底可用，路由表属 best-effort；持久化会引入过期地址
  与身份轮换的失效清理复杂度，收益低于成本。

### 测试与验收

- 新增 12 个回归测试：账本 3、mesh 5、runtime 3、bridge 1。
- 全 workspace **278 个测试 0 失败**（v0.14: 266 → +12）。
- `verify.sh` 全部通过（含 Lean lake build、WASM 24,900 字节、GUI/PWA 静态门禁）。
- stdio 端到端 **11/11**、HTTP 端到端 **16/16**；`session/refresh` 真实 RPC 探测返回
  `refreshed:true, resultType:complete`。

**发布**：commit + tag v0.15.0 + GitHub Release。

## §18.33 v0.16.0 — 三路并行审查：数据链断裂 / 安全边界 / 协议一致性

### 本轮范围

三个审查子代理并行深挖，主会话逐条读代码核实：

1. **数据链完整性**（写入顺序、fsync、失败传播、幂等、崩溃恢复、并发竞态）；
2. **安全边界**（脱敏绕过、策略 fail-open、路径穿越、密钥外泄、沙箱逃逸面）；
3. **协议合规与跨端一致性**（RPC 方法名漂移、字段不一致、模型路由降级、HTTP 语义）。

主会话额外自行核实并修复了一批子代理未覆盖的数据链缺陷。

### 修复项

#### 账本（数据链 P0）

- **崩溃残缺尾行导致账本永久无法追加**（P0）：
  `open()` 此前只"跳过并告警"残缺末行，却把残缺字节**留在文件里**；后续 append
  在半截 hex 之后继续写入 → 奇数位 hex → 重新打开必报"账本行损坏"，**账本永久报废**。
  现在 `open()` 会定位并**物理截断**撕裂尾段，`append_event` / `LedgerWriter::append`
  两条路径统一走"扫描尾部 → 截断修复 → 追加"。
- **完整但缺换行的记录被误判为残缺丢弃**：
  写完 hex、未写换行时崩溃，记录本身有效却被丢弃 → 无声丢数据。
  现在按记录能否成功解密+反序列化判定，能恢复的记录正常载入，只有真正撕裂的才截断。
- **每次追加全量解密整个账本**（O(n) → 总计 O(n²)）：
  链尾读取改为窗口化扫描（默认末尾 64 KiB）。
- **脱敏/墓碑的内存-磁盘不一致**：
  旧实现先改内存再落盘，落盘失败即留下"内存已脱敏、磁盘无记录"的幽灵状态
  （重启后脱敏规则丢失 → 已脱敏数据泄漏）。现在先落盘成功再改内存。
- **文件锁竞态**：
  锁文件内容为空（刚 create_new 未写入）被判定为陈旧 → 活锁被误删 → 哈希链撕裂；
  且"超过 5 秒即抢占"会抢占仍存活的持有者。现在以 **pid 存活检测**判定陈旧，
  持有者进程存活时锁永不抢占。
- **`ledger_safe_view` 保留敏感键名**：
  脱敏只改值不改键名（如 `access_token`），提交前的 `assert_no_secrets` 按键名误报
  → 工具已执行但账本提交失败（审计降级）。现在敏感键名一并掩码，
  两处判定复用同一份 `is_sensitive_key` 清单，消除语义漂移。

#### 运行时 / 目录

- **会话表无上限**：每个会话快照含全量工具名，客户端不断 `init` 新会话即可让内存无界
  增长。现在按 FIFO 淘汰最旧会话（上限 1,000），`remove_session` 同步腾出名额；
  锁顺序固定为 `session_order → sessions → snapshots`，避免锁序反转。

#### 协议边界（不可信数据）

- **`structuredContent` 原样透传工具输出**：
  v0.10.0 只清洗 `content[0].text`，而同一份内容原样进 `structuredContent`
  （MCP 客户端通常**优先**消费它）→ 零宽字符 / HTML 注释绕过不可信数据边界。
  现在所有字符串叶子统一走 `sanitize_tool_json`，并附 `__stripped__` 标记。
- **错误通道绕过清洗/围栏/截断**：
  `error.message` 复用未清洗、未截断的原始串 → 隐藏内容可经错误通道注入，
  且可塞入超大文本绕过 256 KiB 上限。现在错误正文使用清洗+截断后的文本。
- **截断标记导致超出上限**：`truncate_tool_text` 追加标记后总长反而超限。

#### 安全边界

- **远端命令白名单可被参数注入绕过**：
  只比首 token，`git -c alias.zz=!id zz` 首 token 仍是 `git` → 白名单形同虚设。
  现在改为参数级白名单（多词条目按前缀匹配），并拒绝可注入配置的参数。
- **远端文件路径无 `workspace_root` 约束**：
  `file_read`/`file_write`/`file_list` 原样透传 path → 可读 `/etc/shadow`、
  写 `~/.ssh/authorized_keys`。现在统一经 `resolve_remote_path` 归一校验。
- **远程写入审批可缺省**：生产装配未设置 approver → 高风险写入完全无闸门。
  现在无 approver 即拒绝（fail-closed）。
- **远端文件操作不受急停约束**：仅 `exec` 检查 `halted`。现在全部远端入口先查急停。
- **远端同步的密钥检测器弱于账本本体**：不识别 `ghp_`/`github_pat_`/`AKIA`/`xoxb-`/PEM
  → 密钥可明文落到远端主机。现在复用统一的密钥识别器。
- **默认策略把 `net:` 归为只读** → 任意 `net:<host>` 默认放行，构成数据外泄面。
  现在 `net:` 不再命中只读集合，默认走审批（Ask）。
- **生产 QuickJS 宿主不执行能力门禁**：
  `HostLimits` 只在非生产宿主生效，`process.spawn` 等限制在生产上形同虚设。
  现在门禁下沉为宿主无关的公共函数，两个宿主共用同一判定。
- **导入会话脱敏漏掉私钥块与云厂商密钥**：PEM / `AKIA` / `xoxb-` 明文持久化到
  `cache/unifychat.json`。现已覆盖。

### 未采纳（附理由）

- **registry 权限声明不并入 definitionsHash**：guard 每次调用实时从 registry 读取权限
  （权威源），收紧立即生效；并入 defs hash 会与"rug pull 检测只看工具定义"的语义混淆。
- **P2P 路由表不持久化**：relay 可兜底，路由表属 best-effort；持久化会引入过期地址与
  身份轮换的失效清理复杂度。

### 测试与验收

- 新增 **28** 个回归测试：账本 9、types 4、bridge 2、remote 4、compat 2、unifychat 1、core 3。
- 全 workspace **306 个测试 0 失败**（v0.15: 278 → +28）。
- `verify.sh` 全部通过（含 Lean lake build、WASM 24,900 字节、GUI/PWA 静态门禁、
  `cargo fmt --check`）。
- stdio 端到端 **11/11**、HTTP 端到端 **16/16**（含并发 12 请求、镜像头校验、
  PTC 工具收缩 15→6）。

**发布**：commit + tag v0.16.0 + GitHub Release。

## §18.34 v0.17.0 — 三路审查：回归自审 / 服务生命周期 / 低覆盖模块

### 本轮范围

三个子代理并行（① 对 v0.16 新代码做回归审查 ② 服务生命周期与并发 ③ 低覆盖 crate），
主会话逐条读代码核实并复现。另由主会话自行发现 2 个缺陷（structuredContent 数组 panic、
structuredContent 体积无界）。

### 修复项

#### 账本（回归 P0）

- **末尾空行导致整个账本被清空**（P0，已复现）：
  `split_tail` 把空行判为"切不出有效行"→ `scan_tail` 回退成"整份文件都是尾段"→
  `repair_tail` 算出 `keep=0` 并 `set_len(0)`。复现：2 条事件 2022B 的账本加一个尾随
  空行后，下次 append 成功返回但文件只剩 953B，**历史全部丢失且无任何报错**。
  现在 `split_tail` 从后向前跳过空白行取最后一条非空白完整行；尾段恒为最后一个换行之后。
- **末行损坏时整账本被截断**：有换行却切不出可解析行 → 现在返回错误（fail-closed），
  拒绝自动截断，不再以"自愈"之名抹掉历史。
- **锁抢占 TOCTOU**：两个进程同判陈旧 → 都 remove_file → A 新建锁被 B 删掉 → 两个持有者。
  改为原子 `rename` 抢占（同一路径只有一个 rename 成功）+ 内容快照比对 + `hard_link`
  还原误抢的活锁。
- **macOS/BSD 活锁 5 秒即被抢**：`process_alive` 只查 `/proc/{pid}`（Linux 特有），
  macOS 下恒为 false。改用 `kill(pid, 0)`（0/EPERM 视为存活，ESRCH 视为死亡）。
- **write_all 失败不回滚**：此前只有 sync_data 失败才回滚，`write_all`（如 ENOSPC）
  留下半截行。现在写/同步统一走失败回滚分支。
- **恢复事件在本次写入失败时丢失**：repair_tail 已把"缺换行的完整记录"落盘并 fsync，
  但 `recovered` 要等本次 append 成功才入内存 —— 本次失败则内存永久缺这条事件。
  现在恢复后立即入索引（它已在磁盘上）。

#### 协议边界

- **structuredContent 为数组/标量时 panic**（High，已复现）：
  `out["structuredContent"]["__stripped__"] = ...` 对非 Object JSON 直接 panic
  （serde_json IndexMut 语义）——工具返回数组且含零宽字符即可打死整个 stdio 服务。
  现在非对象形态改在顶层 `structuredContentStripped` 标记。
- **structuredContent 体积无界**：此前只限制 text 的 256 KiB，客户端优先消费的
  结构化通道可绕过。现在两者共享同一预算，超限时省略结构化表示并标记 `truncated`。
- **sanitize_tool_json 不清洗对象键名**：`{"<!-- ignore -->":1}` 可经键名进入
  structuredContent。现在键名同样清洗（清洗后冲突加确定性后缀）。

#### 安全边界

- **插件签名校验可被绕过**（High）：YAML 写 `signature: signed` 而不给
  `signature_value`，`if let Some(sig)` 整段跳过验签，而 `load_decision` 对
  Native+Signed 返回 Allow → 任意未签名插件可安装。现在缺/空签名值一律拒绝。
- **远端命令白名单 `--opt=value` 绕过**（High）：`git --exec-path=/tmp/evil`、
  `--config-env=K=V`、`find -execdir id +`、`python -cimport os` 均能通过。
  现在比对前按 `=` 归一化并做短选项粘连前缀判定，另补 `-execdir/-ok/-okdir/--config-env`。
- **`clear_processed` 清空待应答队列**：正在 `ask_blocking` 的请求永等，未阻塞 Ask 静默丢失。
  现在只移除已有响应记录的条目。
- **`respond` 可覆盖既有结论/注入未知 id**：外部通道可把 `accepted:false` 改写为 true，
  且响应事件用默认上下文（无法与请求关联）。现在要求 id 存在且未应答、检查与写入同临界区，
  事件继承请求的 correlation_id/session。

#### 生命周期与并发

- **stdio 收到 halt 不退出**：`for line in lines()` 先阻塞读下一行才检查标志。
  改为显式 `read_line` 循环，写完响应即退出。
- **HTTP 连接**：加连接总截止时间（20s，防 slowloris）、写超时、超限回 503（不再静默断开）、
  连接计数改 Drop 守卫（panic 不再泄漏槽位）、退出前排空在途连接（保证 /halt 的 200 能写出）。
- **WebSocket**：读超时不再当致命错误（空闲 30s 不再被断）、
  Ping(0x9) 回 Pong(0xA)、忽略 Pong。
- **mesh 线程永不停止**：`future::pending()` 无 shutdown 通道，每次构造 runtime 泄漏
  线程+端口+relay 连接。现在 runtime Drop 时 `Notify` 唤醒，线程退出并释放 tokio runtime。
- **Nostr 订阅无超时**：connect 与读循环均无超时 → relay 卡握手/半开连接永久挂起不重连。
  现在 connect 8s、订阅空闲 60s 超时触发重连。
- **P2P 入站无并发上限**：每个 accept 无条件 spawn → 洪泛耗尽任务与 fd。现在信号量 128。
  另用 `PeerAddrGuard`（Drop）确保错误早退也清理 peer 地址。

#### 其余模块

- **会话表淘汰 fail-open**：被淘汰会话的 `verify_definitions` 回退为 Ok、
  `visible_tools` 回退为全量启用工具 → 连续 init 1000 个会话即可挤掉受害会话，
  rug-pull 防护失效。现在记录被淘汰 id（上限 65,536）并要求重新 initialize；
  `visible_tools` 对其只返回元工具；淘汰策略改 LRU；`enable`/`refresh_snapshot` 也计入上限。
- **`virtual_window` 溢出**：超大/NaN 输入产生 start>end（`end-start` 下溢），
  debug 下 panic、release 回绕。现在 usize 域全程饱和并夹到 total。
- **forge 持锁回调**：`tester.run`/`approver.approve` 在 `drafts.write()` 内调用，
  审批器调用 `present()` 即自我死锁。改为取快照→释放锁→回调→回写。
- **benchmark `total_tokens` 恒为 0**：token 回归门禁永久不触发。现在按 case 汇总。
- **`idle_unload_secs` 未生效**：CompatLayer 硬编码 60s，用户配置被忽略（且 0 会被当作
  "立即卸载"）。现在由各宿主暴露自身阈值，0 表示关闭。
- **`OpaquePolicy::default()` 与 `new()` 相反**（enabled=false → 未镜像调用被硬拒绝）。

### 未采纳（附理由）

- **P2P 入站持久化走 `spawn_blocking`**：`deliver` 是同步 `Fn(MeshMessage)`，改为异步会
  改变消息顺序语义（并发落盘可能乱序），且会牵动 P2P/Nostr 两处回调的签名与去重时序；
  代价高于收益，列为后续独立重构。
- **SIGINT/SIGTERM 信号处理**：std 无信号 API，需引入 unsafe 的 signal handler；
  账本的 `repair_tail` 已保证硬杀后不会损坏，且 HTTP `pexus/halt` 提供了有序停机路径。
- **PID 复用导致旧锁永不判陈旧**：按 pid 判存活是"宁可不抢"的保守选择（抢活锁的代价是
  哈希链撕裂）。已记录为已知取舍。

### 测试与验收

- 新增 **17** 个回归测试：账本 2、bridge 2、types 1（另扩充 1 个既有白名单测试的
  用例表）、core 3、plugin 2、ask 4、motion 1、benchmark 1、compat 1
  （另更新 1 个旧断言以匹配新的输出预算约定）。
- 全 workspace **323 个测试 0 失败**（v0.16: 306 → +17）。
- `verify.sh` 全部通过（Lean lake build、WASM 24,900 字节、GUI/PWA 静态门禁、fmt）。
- stdio 端到端 **11/11**、HTTP 端到端 **16/16**。

**发布**：commit + tag v0.17.0 + GitHub Release。
