# 澜汐桌面端 P1 · 项目同步状态与冲突视图（C1 候选）

本目录是 C1 的 Vue 3 + TypeScript 前端包。它消费 B0 定版前的固定夹具
`refactor/docs/protocol-draft/fixtures.json`，展示项目同步等待、写盘失败、
冲突双方、快照对账和恢复状态。

## 复验命令

在 `refactor/desktop` 目录执行：

```powershell
npm ci
npm run build
npm test
```

- `npm ci` 按 `package-lock.json` 安装锁定依赖（Node.js ^20.19 或 >=22.12）。
- `npm run build` 依次执行 `vue-tsc` 类型检查、Vite 生产构建和共享模型编译。
- `npm test` 先编译共享模型，再运行 `refactor/tests/desktop/` 的固定样例检查与
  双客户端夹具验收。

开发预览：`npm run dev`（默认 `http://127.0.0.1:5173`）。

## 目录

| 路径 | 内容 |
|---|---|
| `src/sync/` | 与 Node 验收脚本共用的纯 TypeScript 状态模型：摘要、调度、阶段、冲突、恢复、客户端会话、传输与代理契约 |
| `src/components/` | 同步状态卡、冲突双方卡、恢复/对账面板、四档策略选择、状态徽标 |
| `src/demoStore.ts` | 从 B0 夹具生成固定样例并处理界面内的解决/重试/策略切换 |
| `src/App.vue` | 固定样例浏览入口 |
| `tsconfig.lib.json` | 将 `src/sync/` 编译到 `dist-lib/`，供 Node 验收脚本导入 |

## 状态与语义

- 主状态：已同步、等待、同步中、离线、写盘失败、冲突待解决、恢复中、已暂停、空间不足。
- 等待与冲突是不同状态：等待保留待传队列并显示原因（调度时间/写入权/防抖/进入项目）；
  冲突并列展示本机与远端内容、哈希、大小和冲突副本路径。
- 写盘失败时游标停在最后完整事件，目标事件禁止 ACK；重试成功后才补记并推进游标。
- 冲突双方与记录持久化后允许 ACK，但不自动覆盖任何一侧。解决动作使用最新远端版本为基线
  和新操作 ID；冲突副本排除在自动上传之外；远端再次变化会重新打开冲突。
- 快照对账期间禁止 ACK，全部路径核对完成并 ACK `snapshot_seq` 后才接入增量事件。
- 四档策略按架构 4.1：高优先级、每 12 小时、每 24 小时、进入后同步（约 5 秒后台刷新）。
  手动合流可提前调度，但不能绕过分支与写入权检查。

## 真实 A/B 接入

桌面端最终由 Tauri 容器与 A1 Rust 本机核心驱动；本目录只交付前端与共享状态模型。
参数化双客户端验收入口位于 `refactor/tests/desktop/run_dual_client_acceptance.mjs`，
真实模式使用 `--agent-a` / `--agent-b` 指向 A1 客户端适配器。代理契约见
`src/sync/agentClient.ts` 与 `refactor/tests/desktop/README.md`。

A1、B1 尚未交付到本隔离副本，真实联调单列待验；固定样例不依赖网络、服务或真实项目数据。
