# 性能预算与验收门禁

> 预算超标即视为回归，进入基准测试门禁。所有 P95 指标在目标机器、标准模式、无插件条件下测量。

## 硬预算

| 指标 | 预算 | 测量点 |
| --- | --- | --- |
| 冷启动到可接受 MCP 请求 | P95 < 300ms | 标准模式，无插件 |
| 空闲常驻内存 | < 80MB | 标准模式，无会话 |
| 工具调用调度开销（不含工具） | P95 < 5ms | Contract Guard + Policy + Ledger |
| Ledger 原始事件写入 | P95 < 2ms | 本地 SSD |
| 因果索引查询 | P95 < 10ms | 单会话 10k 节点 |
| UI 首帧 | < 100ms | WebView 预热后 |
| 模式切换视觉过渡 | 300ms | 不阻塞工具调用 |
| 动效帧率 | ≥ 55fps | 模式切换/地平线/PTC/粒子/数据波动 |
| 主线程长任务 | 无 > 16ms | Performance 面板 |
| 合成层数量 | ≤ 32 | 任意动效峰值 |
| Canvas 粒子 | ≤ 200 | 创造模式背景 |
| WASM 实例化 | P95 < 30ms | 首屏后并行实例化 |
| CSS 动画掉帧率 | < 5% | 30s 采样 |
| PTC 工具搜索 | P95 < 20ms | 10k 工具目录 |
| Subagent 派生开销 | P95 < 50ms | process 隔离，不含模型首 token |
| 模型探活 | P95 < 2s | 少量 token，不含网络抖动 |
| 兼容宿主冷启动 | < 200ms | 按需 |
| 兼容宿主空闲内存 | < 30MB | 单插件 |
| 兼容宿主空闲卸载 | 60s | 可配置 |

## 包体预算

| 项目 | 预算 | 当前实测 |
| --- | --- | --- |
| CSS gzip | < 90KB | 远低于（手写 CSS） |
| HTML 首屏 | < 40KB | 低于 |
| WASM 动效核心 gzip | < 60KB | 24.9KB 原始 / 9KB Brotli |
| 内联 WASM 阈值 | < 40KB base64 内联 | 24.9KB，已内联 |

## 回归门禁

`pexus-benchmark` 提供 `compare()`，判定以下任一即报警：

- 延迟 P95 超过基线 20%
- 成功率下降超过 1%
- token 上升超过 15%
- 动效帧率低于 55fps
- 动效掉帧率高于 5%

内置套件：`core`、`tool`、`plugin`、`mirror`、`ptc`、`subagent`、`model`、`ledger`、`unifychat`、`remote`、`motion`。

```bash
pexus benchmark run core
pexus benchmark compare core
bash scripts/verify.sh
```
