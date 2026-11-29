# Pexus Unification R1

一个可反身扩展的**本地 Agent 运行时**。不包含模型、不负责推理，只负责把电脑能力统一为模型可调用的工具，并让每一次操作可审计、可回放、可归因。

> 技术栈：Rust 主栈 · Lean 形式化 Core 契约 · C 系统层 · HTML 视图 · CSS/Canvas/WASM 分层动效 · WASM 构建期预编译。JS/Python 只出现在隔离宿主。

## 快速开始

```bash
# 编译与测试
cargo test --workspace

# 状态与工具
cargo run -p pexus-cli -- --home ./.pexus status
cargo run -p pexus-cli -- --home ./.pexus tools

# 配置模型 API key（一条命令：写入 keyring → 真实探测 → 设为默认 → 加白名单）
cargo run -p pexus-cli -- --home ./.pexus auth setup agnes --stdin   # 从 stdin 读，不进 shell 历史
cargo run -p pexus-cli -- --home ./.pexus auth list                  # 查看来源与脱敏指纹（无明文）
cargo run -p pexus-cli -- --home ./.pexus auth env                   # 无 keyring 时用环境变量方式
# 内置 provider：agnes / pollinations / deepseek
# 也可临时设环境变量（AGNES_API_KEY / POLLINATIONS_API_KEY / DEEPSEEK_API_KEY），无需写 keyring：
export AGNES_API_KEY='sk-...'
cargo run -p pexus-cli -- --home ./.pexus model probe agnes agnes-2.5-flash

# 调用工具
cargo run -p pexus-cli -- --home ./.pexus call echo --args '{"text":"hello"}'

# MCP stdio / HTTP
cargo run -p pexus-cli -- --home ./.pexus mcp stdio
cargo run -p pexus-cli -- --home ./.pexus mcp http --port 8787

# WASM 预编译（动效模块）
bash scripts/build_wasm.sh

# 验收门禁
bash scripts/verify.sh

# Lean 形式化契约（需 elan + Lean 4.36）
cd lean && lake build

# 真实生产后端运行时（russh + rquickjs + keyring）由代码调用：
#   PexusRuntime::new_production(config, key_provider)
```

## 目录结构

| 路径 | 内容 |
| --- | --- |
| `crates/pexus-types` | 全工程共享契约类型 |
| `crates/pexus-core` | Core：Contract Guard / Registry / Horizon / Catalog / Guide / Event Bus |
| `crates/pexus-policy` `pexus-ledger` `pexus-mirror` `pexus-subagent` `pexus-ask` `pexus-model` `pexus-benchmark` | 可替换 Edge 模块 |
| `crates/pexus-plugin` `pexus-forge` `pexus-compat` | 插件基因组、反身扩展、兼容层 |
| `crates/pexus-unifychat` `pexus-remote` | 六源聊天记录导入（含真实格式适配器）、russh + SFTP 远端 SSH |
| `crates/pexus-bridge` `pexus-runtime` `pexus-cli` | MCP/HTTP/WS、组装层、CLI |
| `crates/pexus-motion` `crates/pexus-sys` | WASM 动效计算、C 系统层 FFI |
| `crates/pexus-keyring` `crates/pexus-desktop` | OS keyring 凭证注入、系统托盘 + egui 原生渲染降级 |
| `crates/pexus-compat/src/quickjs_host.rs` | 真实 rquickjs 隔离宿主（内存/中断限制 + 能力代理） |
| `crates/pexus-ledger/src/sqlite_store.rs` | SQLite 可替换存储（WAL + 哈希链校验） |
| `lean/Pexus` | Core 不变量形式化 |
| `native/` | PTY / 进程 / 文件监控 / 行追加 C 实现 |
| `ui/` | HTML + CSS + Canvas + WASM 视图 |
| `docs/` | 设计基线、架构、API、实现状态、验收清单 |

## 设计基线

完整设计见 [docs/design-baseline-r1.md](docs/design-baseline-r1.md)，实现对照见 [docs/implementation-status.md](docs/implementation-status.md)。

## 关键约束

1. **Core 语义不可变**：Core 只修安全漏洞，不加功能；所有能力来自 Edge 与插件。
2. **扩展自身是一等操作**：模型可在创造模式为自己写工具，经检查/测试/批准后持久安装。
3. **一切操作都有因果**：RawEvent → CausalNode → 脱敏视图；删除用 tombstone，脱敏用 redaction。
4. **兼容层可移除**：Cordis/OpenCode 通过 Host Adapter 接入，移除后原生插件不受影响。
5. **预算超标即回归**：见 `docs/acceptance.md`。
