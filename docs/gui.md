# 生产级 GUI（双语 / 双主题 / 五面板）

## 能力总览

| 能力 | 实现 | 落点 |
| --- | --- | --- |
| 中英文双语 | 完整字典 stdout 校验，静态文案 `data-i18n` / 占位符 `data-i18n-ph` / aria `data-i18n-aria`，动态 toast 与错误同样走 `t(key)`，语言持久化 | `ui/src/i18n.js` |
| 深浅主题 | 主题变量（背景/表面/文字/边框）与模式强调色**分层**，互不覆盖；持久化；Canvas 图表颜色从 CSS 变量读取 | `ui/styles/tokens.css`、`ui/src/motion.js` |
| 五种运行模式 | 标准 / PTC / 创造 / 基准，每种模式下强调色独立，深浅主题均保证对比度 | `tokens.css` 模式层 |
| 五面板 | 可见工具集、调用控制台、因果账本、**SubAgent**、**UnifyChat** | `ui/index.html` |
| 响应式 | 6 列栅格：宽屏 3+3+3+3+3 布局，中屏 3 列，窄屏单列 | `ui/styles/app.css` |
| 生产态 | 空态 / 加载态 / 离线态 / toast / skeleton；RPC requestId 防乱序 | `ui/src/app.js` |
| 快捷键 | ⌘/Ctrl+K 搜索、⌘/Ctrl+R 刷新、⌘/Ctrl+. 急停、Esc 关闭提示 | `app.js` |
| 可访问性 | skip-link、focus-visible、role/aria-label、reduced-motion 全量降级 | `index.html` + `app.css` |
| 性能 | WASM 虚拟列表 + Canvas 动效；`PexusPerf.report()` 采样 FPS/P95/掉帧/长任务/实例化耗时 | `ui/src/{bridge,motion,perf}.js` |

## 新增 RPC（`pexus-bridge`）

| 方法 | 返回 | 说明 |
| --- | --- | --- |
| `subagents/list` | `{subagents: [...]}` | 列出全部子 Agent 句柄 |
| `subagents/spawn` | `{subagent, correlation_id}` | 派生子 Agent，父权限为空（不得提权），深度并入因果链 |
| `unifychat/status` | status JSON | 会话数/消息数/按来源分布/水位线 |
| `unifychat/sync` | `{watermark}` | 按来源增量同步 |
| `model/providers` | `{providers, models, default, allowed}` | 已配置模型与白名单 |
| `system/status` | 系统总览 | 版本/急停/会话/账本统计/UnifyChat 统计 |

`RpcHandler` 为这些方法提供了默认实现，第三方实现无需改动即可兼容。

## 联调验证

1. **浏览器静态验证**（`playwright` + chromium）：初始/英文/浅色/持久化/快捷键/非法 JSON toast；五面板齐全，控制台零 JS 错误。
2. **真实后端联调**：`pexus-cli mcp http --port 8766` + 浏览器把 `/mcp` 代理到后端：
   - 工具列表 15 项、工具标签（Core/Read/Write）正确；
   - `echo` 调用返回 `{echo: "hello from UI"}` 与 correlation_id；
   - 账本事件图与列表更新；
   - SubAgent 派生后出现 `completed` 卡片；
   - UnifyChat 统计条与空态正确。
3. **RPC 契约测试**：`crates/pexus-runtime/tests/gui_rpc.rs`，2 项通过，走真实 `Bridge::handle`。

## 运行

```bash
# 仅前端预览（离线态可用，展示空态）
cd ui && python3 -m http.server 8765

# 完整后端 + 前端
./target/debug/pexus-cli mcp http --port 8766
# 将 ui 的 /mcp 指向 8766（反代或直接改 fetch 地址）
```
