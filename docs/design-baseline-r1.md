# Pexus Unification · 完整设计基线 R1（实现对齐版）

- **文档状态**：完整设计基线 · 实现对齐 v1
- **版本**：R1 = Rust-first
- **定位**：一个可反身扩展的本地 Agent 运行时（简称 PEXUS）
- **范围**：不含企业版、多租户控制面、云端计费、市场运营后台
- **关系**：不是 DeepSeek Harness 的 fork/换壳/衍生品。兼容 DSH、OpenCode 插件生态，但内核、模式模型、插件格式、兼容机制、可观测模型均为独立设计。兼容层是可选 Edge 模块，不是 Core 依赖。

> 本文件在原始 R1 基线上补充**实现落点**（括注 crate/模块）。设计语义不变。

---

## 0. 一句话定义

跑在用户电脑上的本地 Agent 运行时。不包含模型、不负责推理，只做七件事：

1. 把电脑能力统一成模型可调用的工具 → `pexus-runtime` 内置工具 + `pexus-plugin`
2. 把插件和 skill 变成可持久、可扩展、可自我生长的一等公民 → `pexus-plugin` / `pexus-forge`
3. 把每次操作变成可审计、可回放、可归因的因果记录 → `pexus-ledger`
4. 让工具按需渐进暴露 → `pexus-core::catalog`（PTC）
5. 让子 agent 在受控权限、预算与因果链下并行 → `pexus-subagent`
6. 让运行时可被基准测试、连通性探测、用户目录约束 → `pexus-benchmark` / `pexus-model` / `pexus-types::config`
7. 让历史聊天、远端主机与多生态插件统一接入 → `pexus-unifychat` / `pexus-remote` / `pexus-compat`

---

## 1. 设计哲学

### 1.1 三个第一性原理

| 原理 | 含义 | 实现落点 |
| --- | --- | --- |
| Core 语义不可变，Edge 可生长 | 内核只定义契约，不定义能力；演化发生在边缘 | `pexus-core` 只含强制点；Edge crate 独立 |
| 扩展自身是一等操作 | 模型能给自己写工具、skill、插件并持久存在 | `pexus-forge` 反身扩展流水线 |
| 一切操作都有因果 | 不是日志/trace，是因果图；无因果则无归因与信任 | `pexus-ledger` 三层账本 |

### 1.2 与 DSH 的根本差异

| 维度 | DSH | Pexus Unification R1 |
| --- | --- | --- |
| 内核 | Cordis 微内核 | 自研 PEXUS Core；Cordis 经可选兼容层接入 |
| 模式 | 标准/PTC/极简/创造 | 标准/PTC/创造/基准测试 |
| 工具暴露 | 全量或静态 PTC | PTC 渐进暴露 + Tool Catalog |
| 插件 | 一切皆插件 | 插件是基因组，可反身生成 |
| 子 agent | 有限 Subagent | 可指定模型、工具子集、预算、期限、隔离级别 |
| 交互 | 审批为主 | Ask 提问 + Policy 审批双通道 |
| 兼容 | 原生 | 多源语义镜像（Cordis/OpenCode），可移除 |
| 可观测 | append-only 会话日志 | 分层因果账本 |
| 设计系统 | 无强绑定 | 深紫等离子语义系统，模式即色彩 |
| 维护模型 | 核心团队维护 | 冻结核心 + 社区边缘 |
| 实现语言 | JS/TS 为主 | Rust 主栈；Lean 形式化；C 系统层；HTML 视图；CSS/Canvas/WASM 动效 |

### 1.3 技术栈与职责

| 层 | 语言 | 职责 | 约束 |
| --- | --- | --- | --- |
| Core 语义形式化 | Lean 4 | Core 契约、安全不变量、Registry 事务、Policy 决策、因果图一致性 | 不参与运行时 |
| 系统层 | C | PTY、进程管理、文件监控、行追加、OS API | 不承载业务逻辑；不解析不可信输入 |
| 运行时主栈 | Rust | Core、Registry、Policy、Ledger、Mirror、Subagent、Bridge、Forge、Benchmark、Model Router、UnifyChat、Remote、CLI | 不直接渲染视图 |
| 视图结构 | HTML | 语义化结构、可访问性、设计 token | 不写业务逻辑 |
| 动效与样式 | CSS | 模式色彩过渡、地平线、呼吸灯、PTC 细线、列表过渡 | 仅合成器友好属性 |
| 动效计算与渲染 | Rust→WASM + Canvas 2D | 粒子、数据可视化、复杂缓动 | WASM 只计算，Canvas 只绘制 |
| 视图交互 | Rust→WASM，极少 JS 桥接 | 事件绑定、状态同步、虚拟列表 | 禁止前端框架 |
| 兼容宿主 | JS/TS（隔离） | OpenCode/DSH 插件运行 | 不进入 Core 进程 |

**动效分层**：低计算声明式动效由 CSS 承担；粒子、每帧状态、图表由 Canvas + WASM 承担；WASM 只做计算，Canvas 只做绘制，JS 只做桥接。所有动效支持 `prefers-reduced-motion`。

**WASM 预编译**：构建期 `wasm32-unknown-unknown` → `wasm-opt -Oz` → Brotli 预压缩 → base64 内联（<40KB 模块）；单线程默认；按需加载；每模块独立线性内存。实测动效核心 24.9KB（Brotli 9KB）。

---

## 2. 核心概念

### 2.1 Capability Horizon

| 模式 | 地平线 | 含义 |
| --- | --- | --- |
| 标准 | 当下 | 会话能力快照内，已装即可见 |
| PTC | 按需展开 | 初始只暴露核心工具集，模型按需搜索、描述、展开 |
| 创造 | 未来 | 可生成新插件并推移持久能力集 |
| 基准测试 | 冻结 | 固定快照、种子、工具版本，不推移 |

区分：持久能力集（全局已装/已批/已启用）、会话能力快照（会话锁定）、可见工具集（模型当前实际可见）。标准模式可见工具集 = 快照；PTC 为快照子集按需增长。

### 2.2 Plugin Genome

插件是**可执行的自描述**。权威格式 YAML；`defineGenome` 是 TypeScript 构建器，不是第二套格式。Rust 对应 `GenomeBuilder`。

```yaml
genome: 1
id: pexus.tool.git_summary
version: 0.3.1
origin: forged          # native | ported | forged
signature: unsigned     # signed | unsigned
risk: normal            # normal | opaque | high
allowed_modes: [standard, creative]
capabilities:
  tools: [{ name: git_summary, schema: ./schema/git_summary.json }]
  skills: [{ name: review_pr, path: ./skills/review_pr.yaml }]
permissions: [shell:git, "fs:read:${workspace_root}"]
dependencies: { pexus: ">=0.1.0", plugins: [] }
tests:
  functional: [./tests/git_summary.test.ts]
  permission_boundary: [./tests/git_summary.permission.test.ts]
migration: { from: "0.2.x", script: ./migrate/0.2_to_0.3.ts }
lineage: { parent: null, forged_by: "model:local/agent-7", forged_at: "2026-10-09T12:00:00Z" }
```

关键维度：origin、signature、risk、allowed_modes、permissions、tests、lineage。PEXUS 可以运行基因组来验证它自己。

### 2.3 Semantic Mirror（多源）

不映射 API，映射**语义空间**。R1 source：`cordis`（DSH）、`opencode`（OpenCode）。

```yaml
mirror: 1
source: cordis | opencode
security_sensitive: true
version_lock: "cordis@x.y.z" | "opencode@x.y.z"
dimensions:
  inject:   { pexus: CapabilityRequest, semantics: request-response, reversibility: none,  match: ["ctx.inject", "ctx.using"] }
  effect:   { pexus: ReversibleEffect,  semantics: register-dispose, reversibility: full,  match: ["ctx.effect", "ctx.onCleanup"] }
  event:    { pexus: LifecycleSignal,   semantics: pub-sub,          reversibility: full,  match: ["ctx.on", "ctx.emit"] }
  registry: { pexus: RegistryCommit,    semantics: commit-rollback,  reversibility: full,  match: ["ctx.tools.register"] }
```

无法映射时降级为 **OpaqueCall**：记录、透传给 Host Adapter、标记 `opaque_causation`、整体审批、可全局禁用。镜像定义是安全敏感配置，必须签名、版本锁定、可回滚。

### 2.4 Reflexive Extension

```
意图 → 影子工作区生成基因组草案 → 静态检查 → 隔离测试
→ 展示 diff/权限/风险/血缘 → 用户批准 → 签名安装热挂载 → 写 Ledger
```

模型不能修改 PEXUS Core——Core 语义不可变性是反身扩展的安全边界。

### 2.5 Causal Ledger

三层：原始事件层（append-only、本地 AES-256-GCM 加密、哈希链、不可静默篡改）→ 因果图索引层（可重建）→ 视图层（脱敏、保留、分叉、导出）。

节点字段：`caused_by`、`preceded_by`、`causation_id`、`correlation_id`、`parent_span`、`session`、`horizon`、`plugin`、`remote_host`、`imported`、`agent_id`。

事件类型（格式永续，只增不改）：`tool_call`、`plugin_mount`、`skill_invoke`、`forge_draft`、`approval`、`mode_switch`、`opaque_call`、`redaction`、`tombstone`、`merge`、`guide_load`、`tool_catalog_search`、`tool_enable`、`subagent_spawn/result/cancel`、`ask_request/response`、`model_probe`、`benchmark_run/result`、`unifychat_import/sync`、`remote_connect/exec/disconnect/sync`、`config_change`、`plugin_crash`、`halt`。

删除以 tombstone 表达，脱敏以 redaction 表达；原始层不静默重写。

### 2.6 Pexus Unification Guide

`pexus.unification.guide` 是每个 agent（含 subagent）必须触发的 Core 签名 Skill。会话启动自动注入摘要；Contract Guard 在工具调用前检查 `guide_loaded`，未加载则拒绝并自动加载。Guide 失败时仅允许 `guide.get` 与 `ask`。

目录符号：`${workspace_root}`、`${plugin_root}`、`${ledger_root}`、`${cache_root}`、`${shadow_root}`、`${log_root}`、`${model_config_root}`。工具调用必须用符号路径或绝对路径；Core 展开，插件不得自行拼接。

### 2.7 Subagent

父 agent 派生子 agent：独立会话、上下文、模型、工具子集、权限子集、预算。

```typescript
subagent.spawn({ task, model?, tools?, permissions?,
  budget?: { tokens?, wall_clock_ms?, tool_calls?, cost_usd? },
  deadline?, isolation?: 'session' | 'process' | 'container' }): Promise<SubagentHandle>
subagent.send(handle, message); subagent.wait(handle, { timeout_ms? });
subagent.cancel(handle, reason?); subagent.list()
```

约束：权限子集不可提权；`max_depth` 默认 2；`max_concurrent` 默认 4；模型白名单；超预算中止；因果继承父 `correlation_id`；默认 process 隔离，高风险 container。

### 2.8 Ask

```typescript
ask({ question, kind: 'clarify' | 'choose' | 'confirm' | 'input' | 'approve',
      options?, timeout_ms?, default?, blocking? })
```

`confirm` 不替代 Policy 审批；`approve` 与 Policy 共用决策点；超时默认 cancel，不得默认允许高风险；问答写入 Ledger；Shell/Tray/CLI/MCP 可响应。

---

## 3. 架构总览

```
AI Client (Claude / GPT / DeepSeek / Local)
   │ MCP / HTTP / WebSocket
PEXUS Bridge (Rust) — 协议适配 / 会话 / 认证 / 因果字段传递
   │
PEXUS Core (Rust + Lean 规范)
   ├─ Event Bus / Registry / Horizon / Tool Catalog / Guide Provider
   └─ Causation Context / Contract Guard（强制调用点、审批、注册事务、guide 检查）
   │
Edge（可替换）：
Policy · Ledger · Mirror · Subagent · Ask · Benchmark · UnifyChat
Tools(C/Rust) · Plugin Runtime · Forge · Model Router · Remote SSH
   │
Shell(HTML+WASM/CSS/Canvas) · CLI · Tray · MCP Server · Compat Host(QuickJS) · Motion Runtime
```

核心原则：

- Core **不执行工具**，但强制契约、注册、事件、因果、guide 加载。
- Policy、Ledger、Mirror、Forge、Remote SSH、Motion Runtime 是 Edge；缺失时高风险操作默认拒绝。
- 标准工具集是官方插件，不是 Core 的一部分。
- Cordis/OpenCode 兼容层不是 Core 依赖，可移除。
- UI 是 HTML + WASM 交互 + CSS/Canvas 动效，无前端框架。

---

## 4. 模式

| 模式 | 地平线 | 行为 |
| --- | --- | --- |
| 标准 | 当下 | 全量暴露会话快照；危险操作触发审批；文件操作有备份可回滚 |
| PTC | 按需展开 | 初始只暴露 guide/ask/tool.search/tool.describe/tool.enable/tool.disable + 只读工具；会话结束收缩 |
| 创造 | 未来 | 标准内容 + Forge + 基因组编辑器 + 隔离测试 + 血缘查看器；会话默认 60 分钟；写 forge 分支 |
| 基准测试 | 冻结 | 固定种子/快照/版本/模型参数；网络 mock；影子工作区；写 benchmark 分支 |

切换语义：Standard↔PTC 用户显式切换、快照不变、可见工具集重算、PTC 展开清空；Standard/PTC→Creative 显式确认、创建 forge 分支；Creative→Standard/PTC 自动、未批准草案销毁、已批准插件保留并追加 merge；任意→Benchmark 显式确认；Benchmark→原模式自动销毁影子环境并写 `benchmark_result`。

---

## 5. 插件系统

生命周期：`Draft → Reviewed → Signed → Installed → Active → Deprecated → Archived`。

信任维度：origin、signature、risk、allowed_modes、permission_scope。

| 组合 | 标准模式 | 创造模式 |
| --- | --- | --- |
| native + signed + normal | ✅ | ✅ |
| native + unsigned + normal | ⚠️ 显式白名单 | ✅ |
| ported + unsigned + normal | ⚠️ 审批 | ✅ |
| forged + unsigned + normal | ❌ | ✅ 隔离加载 |
| 任意 + opaque | ⚠️ 整体审批 | ⚠️ 整体审批 |
| 任意 + high | ❌ 默认拒绝 | ⚠️ 强审批 + 沙箱 |

热挂载可逆：`ctx.effect` 返回 disposer；卸载按注册逆序清理；注册表提交事务化，部分失败回滚。disposer 只撤销注册，不撤销现实副作用；后者依赖操作前备份、补偿事务、不可逆操作审批与分类。

---

## 6. 兼容层（Cordis + OpenCode）

- 不将 Cordis/OpenCode 内嵌为 Core 依赖；兼容层是可选 Edge，通过 Host Adapter 连接外部运行时。
- OpenCode：隔离 JS 宿主（优先内嵌 QuickJS/rquickjs），单插件单 context，内存 ≤64MB、CPU ≤25%、墙钟 5s/调用；无 FS 直写、无网络直连；崩溃写 `plugin_crash` 并降级；空闲 60s 卸载。
- 版本漂移：启动时探测版本，加载对应镜像定义；未镜像调用降级 OpaqueCall。
- 移除兼容层后 DSH/OpenCode 插件与 OpaqueCall 不可用，**PEXUS 原生插件不受影响**。
- 镜像定义由社区维护但必须签名、版本锁定、可回滚。

---

## 7. 创造模式与沙箱

反身扩展：意图 → 生成 → 静态检查（AST + 能力比对 + 依赖检查，仅辅助）→ 隔离测试（功能 + 权限边界 + 冒烟 + 越权拒绝）→ 展示 → 批准 → 签名安装热挂载 → 写 Ledger forge 分支。

沙箱规格：影子工作区、只读系统目录、网络默认禁用（出口代理 + DNS 固定）、worker 无子进程、高风险容器/VM、30s 超时、256MB 内存、CPU 50%、副作用限制影子区。

自修复与镜像治理：检测 `mirror_gap` → 提示 → 进入创造模式 → 读 CHANGELOG/MIGRATION → 生成镜像草案 → 隔离回归测试 → 安全审核与用户审批 → 签名、版本锁定、可回滚。

---

## 8. 可观测性

因果传播：入口生成 `correlation_id`；每操作生成 `causation_id` 并继承 `parent_span`；MCP/HTTP/WS 通过 header/metadata 传递；跨进程 IPC 传递；跨主机 SSH 传递；OpaqueCall 标记 `opaque_causation`；缺失记录 `causation_unknown`，不得静默推断。

回放只读；非幂等/不可重放工具只展示记录。归因向上追溯根因。分叉分只读与沙箱；网络、支付、邮件等外部副作用必须 mock/代理/禁止。隐私：字段级脱敏、本地加密、访问控制、保留策略、导出审查、tombstone/redaction。

---

## 9. 安全模型

**Core 强制点**：所有工具调用经 Contract Guard 并检查 `guide_loaded`；Policy 可替换不可绕过；缺失默认拒绝高风险，仅允许只读白名单；Ledger 缺失高风险拒绝；Registry 事务化；Causation Context 注入每次操作；Subagent 经 Manager 校验；Ask approve 经 Policy；Model Probe 独立通道；Benchmark 隔离；Remote SSH 经 Remote Manager 与 Policy。

**权限维度**：`fs:read/write:${path}`、`shell:${command}`、`net:${domain}`、`screen:capture/control`、`keyboard`、`mouse`、`clipboard`、`process:spawn`、`opaque`、`subagent.spawn`、`model:select:${provider}:${model}`、`ask:approve`、`benchmark:run`、`probe:model`、`remote:ssh/exec/file:${host}`、`unifychat:import`。

规范化：路径绝对化、禁 `..`、符号链接检查、防 TOCTOU；shell 优先结构化 exec；网络域名+IP 双检、出口代理、固定 DNS；进程单独授权；远程主机必须 `known_hosts` 校验。

**紧急停止**：快捷键、托盘、`pexus halt`、`POST /halt`（loopback + 本地认证）。急停中断进行中调用、暂停插件、卸载 draft/opaque、冻结会话、断开远程会话、写 Ledger。

**签名**：用户本地密钥对；官方密钥签名；签名覆盖基因组与代码哈希；信任根可导入撤销；签名 ≠ 安全；镜像定义必须签名、版本锁定、可回滚。

---

## 10. 设计系统

| Token | 色值 | 用途 |
| --- | --- | --- |
| Plasma Violet | #5B0FCF | 主品牌色、默认主色 |
| Plasma Glow | #8B5CF6 | 发光高亮、创造模式渐变 |
| Deep Void | #12061F | 背景 |
| Horizon Light | #B69CFF | 高亮、地平线 |
| Night | #07030D | 深层背景 |
| Surface | #1A0F2E | 表面 |
| Text | #F1EAFE | 文字 |
| Danger | #EF4444 | 危险，永远红色 |
| PTC Violet | #4C1D95 | PTC 辅助 |
| Benchmark Gray | #4B5563 | 基准测试中性 |

模式即色彩：标准低亮度 2s 呼吸（CSS）；PTC 1.2s 细线脉冲（CSS）；创造 0.8s 渐变流动 + Canvas/WASM 粒子；基准测试静止中性 + Canvas 图表。模式切换 300ms；所有动效支持 reduced motion，Canvas 动效降级为静态图。颜色之外必须有图标与文字标签；WCAG AA；急停可键盘访问。

---

## 11. 扩展点 API

PTC：`tool.search/describe/enable/disable`；Subagent：`spawn/send/wait/cancel/list`；Ask：`ask({...})`；Model：`list/probe/setDefault/setAllowed`；Guide：`get/refresh/appendUserFragment`；Remote：`list/connect/exec/file/sync/disconnect`；UnifyChat：`detect/import/sync/status`；MCP：标准全量、PTC 核心+元工具、携带或生成 `correlation_id`。

统一插件模型：完整 Genome 为权威格式；`definePlugin` 是原生运行时 API；`defineGenome` 是 YAML 构建器——同一模型的不同入口。

---

## 12. 多会话与并发

持久能力集由 Registry 维护，变化以 epoch 表达；会话能力快照独立，标准模式默认不自动刷新；PTC 在快照上叠加可见工具集；Subagent 受全局与会话级并发上限约束（默认 4，深度 2）；Ask 队列按优先级与会话隔离，approve 与 Policy 共用队列；高风险审批不自动合并，同资源冲突串行；急停全局生效；Bridge 认证，本地 API 默认 loopback。

---

## 13. 模型接入与连通性探测

多 provider 配置；凭证只存 keyring 引用。探测规则：固定 `max_tokens=1~8`、固定 prompt、禁用工具、最小流式；不写用户会话、独立 `correlation_id`、写 `model_probe`；记录 HTTP 状态/延迟/返回结构/估算 token/计费头；失败分类（网络/DNS/TLS/鉴权/配额/模型不存在/协议/内容过滤/超时）；优先仅探测不扣费；缓存 10 分钟；失败禁止设为默认；回退备用模型需显式开启并写 Ledger。

---

## 14. 工作目录与 Guide

用户可选七个目录符号；固定目录（Core 安装、签名根、Guide 签名）不可配置。规范化绝对路径、禁 `..`、符号链接检查、可写性、磁盘配额；变更写 `config_change`；变更后 Guide 刷新，旧版标记 superseded。Guide 必须含实例信息、目录映射、工具详情、quickstart、审批规则、Ledger 命令、Subagent/Ask/PTC 规范、安全约束、模型状态、远程主机列表、UnifyChat 状态。

---

## 15. 聊天记录导入（UnifyChat）

Edge 模块，对接 `github.com/WYBwyb-0709/unifychat`。支持 DSH / WorkBuddy / CodeBuddy / Trae / OpenCode / 云端来源。流程：`detect → preview → user confirm → import → index → ledger`。去重键 `source + source_id + hash`；内容变更保留版本链；增量同步记录 `last_sync_at` 与游标。默认脱敏密钥/token/密码/邮箱/手机号/身份证/银行卡；凭证仅存 keyring；导入数据不自动注入 agent 上下文。10 万条消息流式解析峰值内存 <128MB。

---

## 16. 远端 SSH

配置：host/port/user、认证（默认 key）、`known_hosts`、严格 host key、命令白名单、禁 agent/端口/X11 转发、workspace_root、sync_ledger。能力：`connect/exec/file.read|write|list/sync/disconnect`。安全：默认仅密钥认证；命令白名单+参数解析；禁交互 shell 与 sudo；每次执行写 Ledger 带 `remote_host`；跨主机因果标记 `remote_span`；远程文件写入视为高风险需审批；断线期间不重放非幂等命令；急停立即断开。实现：优先 Russh，兼容旧算法可选 libssh2；SFTP 限制单文件大小与配额；连接池按 target 复用，空闲 5 分钟关闭。

---

## 17. 基准测试

套件：`core`、`tool`、`plugin`、`mirror`、`ptc`、`subagent`、`model`、`ledger`、`unifychat`、`remote`、`motion`。固定种子/快照/版本/模型参数/guide 版本；网络 mock 或录制回放；影子工作区；无持久副作用；结果写 benchmark 分支。回归门禁：P95 延迟 > 基线 20%、成功率下降 1%、token 上升 15%、帧率 <55fps 或掉帧率 >5% 报警。CLI：`benchmark list/run/compare/export`。

---

## 18. 冻结核心，活边界

1. Core 语义不可变：只修安全漏洞，不加功能。
2. 边缘可生长：新能力通过插件、skill、基因组进入。
3. 兼容层可替换：可移除、可替换、可降级。
4. 镜像定义社区化：语义维度稳定，定义必须签名与审核。
5. 因果账本格式永续：契约冻结、向后兼容；存储实现可替换；原始层不静默篡改。

**Core 稳定，边缘活着，兼容层可被接管，镜像定义可被续写。**

---

## 附录 A：术语表

| 术语 | 含义 |
| --- | --- |
| PEXUS | 产品简称，用于模块名 |
| R1 | 文档版本 + Rust-first 技术栈 |
| Core / Edge | 语义契约与最小运行时 / 可替换可移除可降级模块 |
| 强制点 | Core 不可绕过的调用点 |
| Capability Horizon | 能力地平线，按模式定义 |
| PTC | Progressive Tool Calling，渐进式工具调用 |
| Tool Catalog | PTC 模式的工具目录 |
| Guide | `pexus.unification.guide`，强制 Skill |
| Plugin Genome | 插件基因组 |
| Semantic Mirror / OpaqueCall | 多源语义镜像 / 未镜像调用 |
| Causal Ledger | 分层因果账本 |
| Reflexive Extension / Forge | 反身扩展 / 创造模式生成与验证模块 |
| Host Adapter | 外部运行时适配器（Cordis/OpenCode） |
| UnifyChat / Remote Target | 聊天导入 / 远端 SSH 配置 |
| remote_span | 跨主机因果边标记 |
| Motion Runtime | CSS + Canvas + WASM 分层动效运行时 |

---

*Pexus Unification · 完整设计基线 R1 · Rust-first · CSS/Canvas/WASM 分层动效 · WASM 预编译 · 单版本 · 不含企业版*
