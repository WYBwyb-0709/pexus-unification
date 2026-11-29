# API 参考

## Rust API

### Core

```rust
let core = Core::new(config)?;
core.set_policy(Arc::new(PolicyEngine::new()));
core.set_ledger(ledger.clone());
core.init_session("s1")?;

let auth = core.authorize(&ToolCall { .. }, &CausationContext::root("s1", Mode::Standard))?;
match auth {
    Authorization::Ready { tool, arguments, event } => { core.commit_event(event)?; }
    Authorization::GuideLoaded(_) => { /* 自动加载后重试 */ }
    Authorization::Denied(reason) => { /* 拒绝 */ }
}
core.switch_mode("s1", Mode::Ptc, false)?;
core.halt("reason")?;
```

### Runtime（端到端）

```rust
let rt = PexusRuntime::new(RuntimeConfig::new("./.pexus"))?;
rt.init_session("s1")?;
let ctx = CausationContext::root("s1", Mode::Standard);
let result = rt.call_tool("echo", json!({"text":"hi"}), &ctx, Mode::Standard)?;
```

### Policy

```rust
policy.set_rule(PolicyRule { id: "r1", permission_pattern: "fs:write:*",
    decision: Decision::Deny, .. })?;
let evaluation = policy.evaluate(&Permission::new("fs:write:/x")?, &ctx);
policy.revoke("r1")?;
```

### Ledger

```rust
let ledger = Ledger::open("./.pexus/ledger")?;
ledger.append_event(event)?;
let nodes = ledger.query(&CausalQuery { session: Some("s1".into()), ..Default::default() });
let root = ledger.root_cause(&causation_id);
ledger.tombstone(&event_id, "reason")?;
ledger.redact(&event_id, vec![RedactionRule { .. }])?;
```

### Subagent / Ask / Model / Benchmark

```rust
let h = subagents.spawn(spec, &parent_ctx, &parent_permissions)?;
let resp = ask.ask_blocking(AskRequest::new(..), 1)?;
let probe = model.probe("deepseek", "deepseek-chat")?;
model.set_default("deepseek", "deepseek-chat")?;
let suite = benchmark.run("core", &BenchmarkConfig::default())?;
benchmark.set_baseline("core", suite.clone());
let comparison = benchmark.compare("core")?;
```

### Plugin / Forge / Compat

```rust
let mut genome = GenomeBuilder::new("pexus.tool.demo", "0.1.0")
    .tool("demo", "./schema.json")
    .permission("fs:read:${workspace_root}")
    .build();
genome.signature = Signature::Signed;
genome.signature_value = Some(plugin.sign(&genome)?);
plugin.install(genome, Mode::Standard)?;

let draft = forge.draft("summarize changes", "model:local/agent-7")?;
let draft = forge.test(&draft.id)?;
forge.present(&draft.id)?;
forge.approve_and_install(&draft.id)?;

compat.register(adapter);
compat.translate(MirrorSource::Cordis, "cordis@r1", "ctx.effect", &json!({}))?;
compat.remove(); // 原生插件不受影响
```

### UnifyChat / Remote

```rust
unifychat.detect(Path::new("./export"))?;
let preview = unifychat.import(ChatSource::Trae, path, true, false)?; // dry-run
unifychat.import(ChatSource::Trae, path, false, true)?;               // 需确认
unifychat.sync(ChatSource::Cloud, None)?;

remote.add_target(target)?;
let r = remote.exec("dev-box", "git status", None, 5000, &ctx)?;
remote.file_write("dev-box", "/w/a", "x", &ctx)?; // 需审批
remote.halt(&ctx)?;
```

## JSON-RPC / MCP 方法

| 方法 | 说明 |
| --- | --- |
| `initialize` | 协议信息与能力声明 |
| `ping` | 存活探测 |
| `tools/list` | 当前模式可见工具集（标准全量 / PTC 核心+元工具） |
| `tools/call` | 调用工具；params 支持 `session`、`mode`、`correlation_id` |
| `pexus/guide` | 返回 Guide 摘要 |
| `pexus/mode` | 查询或切换模式（`target`） |
| `pexus/halt` | 急停 |

请求带 `correlation_id` 时沿用，否则由 Bridge 生成并回传。

## CLI

```bash
pexus status
pexus call echo --args '{"text":"hi"}' --session cli --mode standard
pexus tools --mode ptc
pexus guide
pexus mode --set ptc
pexus ledger query --session cli --limit 50
pexus policy list
pexus model list | probe --provider deepseek --model deepseek-chat | set-default ... | allow ...
pexus benchmark list | run core | compare core | export core
pexus unifychat detect --path ./export | import --source trae --path ./export --dry-run | sync --source cloud | status
pexus remote list | exec dev-box "git status" | disconnect dev-box
pexus forge draft "..." | test <id> | present <id> | install <id>
pexus mcp stdio | http --port 8787
pexus halt
```
