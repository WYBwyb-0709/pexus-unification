# 真实模型接入测试（Pollinations / OpenAI 兼容端点）

本文件记录用真实 API key 对 Pexus 模型接入链路做的外网验证，区别于纯 mock 的冒烟测试。

## 运行方式

key 只从环境变量读取，**不写入源码、配置、账本或测试快照**：

```bash
POLLINATIONS_API_KEY=sk_xxx \
  cargo test -p pexus-runtime --test live_pollinations -- --ignored --nocapture
```

三个用例默认 `#[ignore]`，普通 `cargo test --workspace` 不会联网。
`scripts/verify.sh` 在检测到该环境变量时会自动执行这组用例。

## 测试项

| 用例 | 验证内容 |
| --- | --- |
| `live_openai_large_probe_default_chat_and_ledger` | 真实探测 → 探测成功才允许设为默认 → 白名单选择 → 真实推理输出 `PONG` → `model_probe` / `model_chat` 事件落账本 |
| `live_gpt_oss_20b_reasoning_chat` | GPT-OSS 20B 探测与真实推理，兼容 `reasoning` / `reasoning_content` 字段 |
| `live_gpt_oss_120b_soft_failure_is_classified` | HTTP 200 欠费正文必须判为 `ProbeFailure::Quota`，禁止设为默认，真实推理也要被拦下 |

## 实测结果（2026-11-27）

```
[probe]  status=200 ok=true tokens=11 latency≈1.1s
[chat]   served_model=gpt-5.5-2026-04-24 finish=stop content="PONG" total_units=51
[oss20b] probe ok=true；chat content="PONG" 且带 reasoning，total_units=114
[120b]   probe status=200 ok=false failure=Quota；chat 被拒绝并分类为 Quota
test result: ok. 3 passed; 0 failed
```

### 关键事实

1. **`openai-large` ≠ GPT-OSS 120B**。它在 Pollinations 模型目录中是 `openai/gpt-5.5` 的别名，实测服务端返回 `gpt-5.5-2026-04-24`。
2. 目录中唯一的 120B 是 `community/ZapGaming/gpt-oss-120b-ultrafast`，当前 key 余额不足。网关对欠费返回 **HTTP 200 + 正文提示**，旧逻辑会误判成功并把不可用模型设为默认。
3. GPT-OSS 20B 的真实推理路径已完整验证；120B 的成功推理路径需用已充值 key 复测。

## 本次真实测试驱动的修复

| # | 问题 | 修复 |
| --- | --- | --- |
| 1 | Probe 只发 `X-Pexus-Key-Ref` 头，服务端不认 | 新增 `KeyResolver`，由 Runtime 从 keyring 解析后注入真实 `Authorization: Bearer` |
| 2 | 只看 HTTP 状态码，把 200 欠费响应判为成功 | `ProbeFailure::from_body`：结构化错误字段 + 关键词兜底；非 2xx 与空响应也必须有明确失败分类 |
| 3 | `max_tokens=1` 被 azure-openai 上游拒绝（400） | 改为可配置，默认 8 |
| 4 | `tools: []` 让 gpt-oss-20b 探测耗尽 token 返回 400 | 不传 tools 字段（默认无工具即禁用） |
| 5 | 正常响应的 `content_filter_results` 字段被误判为内容过滤 | 只认实际 `"filtered": true` / `"flagged": true` 或明确错误描述 |
| 6 | 账本 `assert_no_secrets` 拒绝含 `token` 的字段名，事件被静默丢弃 | 账本摘要改用 `units` 字段；Runtime sink 不再静默忽略写入失败 |
| 7 | 模型评审发现的敏感信息回显风险 | 错误文本统一 `redact()`（Bearer / sk_ / api_key / token / password）；`x-billing` 头只留脱敏占位 |
| 8 | 模型评审发现的结构化错误漏判 | 解析 `error.code/type/message`、`detail`、`message` 数组后再做关键词兜底 |
| 9 | 模型评审发现的异常响应被当成功 | probe 要求可解析 message 且 content/reasoning 非空、未被拒答；chat 兼容字符串与多模态数组 content，空响应/拒答显式报错 |

第 7–9 项由 `openai-large`（gpt-5.5）对接入代码做的一次真实评审提出，并已全部落实为单元测试。

---

## Agnes 2.5 Flash 接入与真实测试（2026-11-28）

用户提供了 Agnes API key，指定使用 **Agnes 2.5 Flash** 作为新的可用模型源。该模型 OpenAI 兼容，
服务端返回 `model = agnes-2.5-flash`，思考链放在 `reasoning_content` 字段。

### 接入参数

| 项 | 值 |
| --- | --- |
| Base URL | `https://apihub.agnes-ai.com/v1` |
| 模型 | `agnes-2.5-flash` |
| 凭证引用 | `keyring://pexus/agnes`（真实 key 仅从 `AGNES_API_KEY` 环境变量注入） |
| 端点 | `POST /v1/chat/completions` |

### 运行方式

```bash
AGNES_API_KEY=sk-... \
  cargo test -p pexus-runtime --test live_agnes -- --ignored --nocapture
```

`scripts/verify.sh` 在检测到 `AGNES_API_KEY` 时会自动执行该用例。

### 实测结果

```
[probe] status=Some(200) ok=true tokens=321 latency≈3.7s failure=None
[chat]  served_model=agnes-2.5-flash finish=stop reasoning=Some("...") content="\n\nPONG" total_tokens=366
test result: ok. 1 passed; 0 failed
```

验证链路：真实探测 → 探测成功才设为默认 → 白名单选择 → 真实推理输出 `PONG`
（并确认 `reasoning_content` 被正确捕获）→ `model_probe` / `model_chat` 摘要落账本
（断言账本不含正文与 key 原文）。

### 本次真实测试驱动的修复

| # | 问题 | 修复 | 来源 |
| --- | --- | --- | --- |
| 10 | `redact()` 只识别 `sk_` 前缀，Agnes 等网关用 `sk-`（连字符）前缀，错误回显时 key 会明文进日志/账本 | 脱敏 marker 增加 `sk-`，并补 `sk_hyphen_key_is_redacted` 回归 | 真实 key 接入时发现 |
| 11 | `HttpProbeTransport` 只认 `reasoning` 字段，Agnes 的思考链在 `reasoning_content`，可能被误判为空响应 | 抽取 `message_signals()` 统一兼容两种字段与多模态 content，并补回归 | 真实 key 接入时发现 |
| 12 | `validate_arguments` 在 `expand_symbols` 之前，校验对象与执行对象不一致（当前校验器只查类型/必填，展开不改变二者，故属纵深防御加固） | 改为先展开后校验 | agnes-2.5-flash 代码审查发现 |
| 13 | 工具声明空 `permissions` 时 `decisions` 为空、`fold` 从 `Allow` 起算，策略器从不调用——有副作用的插件工具可绕过 Policy | 有副作用的非 core 工具空权限则拒绝；core 元工具/只读 informational 工具保留空权限 | agnes-2.5-flash 代码审查发现 |

第 12、13 项由 **agnes-2.5-flash** 对 `guard.rs` 的真实审查提出并复审确认（复审返回 `[]`）。
第 13 项未采纳"空权限一刀切拒绝"的原始建议——那会误伤 `guide.get`/`ask`/`tool.*` 元工具与
`echo`/`time.now` 等只读 builtins，故改为按副作用精准拦截，并补三条回归测试确认 core 元工具不被误伤。

---

## 第二轮严格审查（2026-11-29）

继续用 **agnes-2.5-flash** 对尚未深挖的 `bridge`（MCP 承载层）与 `unifychat`（导入同步层）
做严格审查。模型给出多条发现，逐条交叉验证后落实如下：

| # | 模块 | 问题 | 处理 |
| --- | --- | --- | --- |
| 14 | unifychat | `find_numeric_pattern` 用 byte 偏移切片 `&s[i..i+n]`，中文/emoji 消息触发 char boundary panic | **成立并修复**：重写为 `char_indices()` + `windows()` 边界安全扫描 |
| 15 | unifychat | 每类脱敏 pattern 只替换首个匹配，一条消息多个手机号/邮箱/token 时后续泄露 | **成立并修复**：`replace_all()` 循环替换全部匹配（含安全上限防死循环） |
| 16 | unifychat | 手机号只校验首位 `1`，未校验第二位 `[3-9]`，订单号被误脱敏 | **成立并修复**：`find_phone` 增加第二位范围校验 |
| 17 | unifychat | `import` 先 `preview()` 再 `parse_path_compat()` 二次读文件，存在 TOCTOU | **成立并修复**：抽 `preview_from()`，解析一次共用快照 |
| 18 | bridge | `pexus/halt` 只置 AtomicBool，stdio/loopback 循环不检查，返回 `halted:true` 但服务不退 | **成立并修复**：非阻塞 accept + 100ms 轮询检查 halt，stdio 每轮检查；加 `is_halted()` |
| 19 | bridge | 非法 JSON 行 `Err(_) => continue` 静默丢弃，不符合 JSON-RPC | **成立并修复**：返回标准 `-32700` parse error |
| 20 | bridge | 每连接无条件 spawn 线程、无上限 | **部分采纳**：loopback 场景加并发上限 64，未改线程池架构 |

未采纳的发现：close 帧检测 `frame.len()==1 && frame[0]==0x8` 被模型判为"永远不匹配"，
但 `read_ws_frame` 对 opcode 0x8 正是返回 `vec![0x8]` 哨兵，现有逻辑可工作且已被
`websocket_masked_frame_roundtrip` 测试覆盖，属模型只读片段的误判，未改。

新增回归测试：unifychat 4 条（UTF-8 安全 / 全部替换 / 手机号规则 / sk- 多 token）、
bridge 2 条（halt 终止服务 / parse error）。`redact_text` 的 token 规则同时补上 `sk-`
连字符前缀（与 pexus-model 的脱敏保持一致）。

### 人性化与简洁性改进

- CLI `unifychat import` 默认只显示**可读预览**（会话/消息数、敏感字段、已导入数），
  加 `--yes` 才写入，纠正了此前"非 dry-run 即静默确认"绕过 preview 确认的问题。
- GUI 点击工具自动**按 schema 生成参数模板**填入控制台，不必手写 JSON；
  工具搜索改为匹配 `schema.description`（修复此前描述搜索失效的小 bug）；
  调用失败给出可读提示而非纯原始 JSON。

### 持久化改进（CLI 跨进程）

实测发现 CLI `unifychat import --yes` 提示"导入完成"，但下一次 `unifychat status`
显示 `conversations: 0`——根因是 UnifyChat 为纯内存 store，CLI 一次性进程退出即丢失。
已给 UnifyChat 增加 `with_persistence(path)`：构造时加载、import/sync 后原子落盘
（`cache/unifychat.json`，tmp+rename），Runtime 生产构造自动启用。实测跨进程导入后
`conversations: 1`、重复导入正确去重；补 `persistence_survives_new_instance` 回归。

## API Key 配置体验改造（2026-11-29）

结合对「用户希望 Agent 工具具备哪些特点」的公开调研（SlashData 2025 开发者报告、
CoderPlan/CC Switch 一键导入、Claude Code `/status`、llm-keys-ui 密钥卫生实践、
GitCode 密钥管理指南），归纳出六项与 key 配置直接相关的期望，并逐项落地：

| 用户期望 | 本轮落地 |
| --- | --- |
| 设置便捷性 / 低入门门槛 | `auth setup <provider> --stdin` 一条命令完成「写入→探测→设默认→白名单」 |
| 一键配置 / 免手工拼接 | 内置 provider 预设（agnes/pollinations/deepseek），端点/模型集中管理，按名字选 |
| 密钥卫生（不进会话/明文） | key 从 stdin 读不进 shell 历史；状态只显示来源+脱敏指纹，账本/日志零明文 |
| 状态可观测（像 `/status`） | `auth list` + RPC `auth/status` + GUI 凭证面板，显示 keyring/environment/missing |
| 环境变量 + keyring 组合 | `LayeredKeyProvider`：keyring 优先、`<ID>_API_KEY` 环境变量兜底、精确来源判定 |
| 优先级清晰 | 会话缓存 > keyring > 环境变量；`auth env` 打印约定变量名，避免「以为在用哪个」的困惑 |

**改造前的关键缺陷**：CLI 用的是 `PexusRuntime::new()`（Mock 探测 + 内存 keyring），
用户根本没有任何途径配置真实 key；内置 provider 端点散落在测试文件中。本轮把 CLI
切到生产后端 + `LayeredKeyProvider`，并预载内置 provider，实测：

- `auth setup agnes --stdin`（管道传真实 key）→ 写入 → 真实探测 200 → 设默认 → 白名单，全部通过；
- `auth list` 输出 `source=environment/keyring`、`fingerprint=sk-…goEn(len=51)`，
  明文出现次数 **0**；
- 设 `AGNES_API_KEY` 后 `model probe` 走真实网络返回 `ok=true, http_status=200`；
- 发现并修复「来源误判」：分层 provider 的 `get()` 会回退环境变量，曾把环境变量凭证
  误标为 keyring；给 `KeyProvider` trait 加 `credential_source()` 精确判定，由分层实现覆写。
- 发现并修复「setup→probe 读不到」：无头容器 OS keyring set 成功但 get 读不回；
  加会话缓存保证同一流程写入即生效（7/7 keyring 单测，含 WriteOnly 坏 keyring 回归）。

**边界如实记录**：CLI 每次是独立进程，无头容器没有可用的系统 keyring 后台服务时，
持久保存的凭证在下次进程读不回（会话缓存随进程退出消失）。因此环境变量路径
（`auth env` / `AGNES_API_KEY`）是跨进程可靠方式；有桌面会话的机器上 keyring 持久保存正常。
