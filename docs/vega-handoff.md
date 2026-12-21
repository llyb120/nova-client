# 从 Nova 桌面交接 Vega 任务

两个操作都在本机桌面。Starlink 远程调用、漫游会话、Web 和手机端不提供此能力。

## 一次性准备

在 Nova 的 Lyra 设置中配置并启用 Vega 的 Streamable HTTP 对外 MCP 连接（无需额外配置 `VEGA_NOVA_GRANTS` 或专属请求头）。Nova 桌面启动、保存配置或窗口重新聚焦时，会用普通 MCP 读取 `tools/list`；当同一连接列出 `nova_tasks`、`nova_verify`、`nova_result`、`nova_preview`、`nova_take` 时，自动显示「交给 Vega」与「从 Vega 接回」入口。

交接本质上是**带上下文的文本信息**，不要求本地或 Vega 端必须有 Git 仓库：
- 本地目录或 Vega 任务恰好是 Git 仓库时，自动附带脱敏后的**仓库地址**与**分支名**（可编辑或清空）。
- 非 Git 目录、无远端或普通通用 Bot / 群聊直接按正常任务处理，不强制 commit、push、origin 匹配、worktree 或补丁还原。

## 交给 Vega

1. 在本地会话停止写入后打开「交给 Vega」，选择任意已绑定的 Bot 或群组。
2. 如当前目录是 Git 仓库，界面会自动填入可选的仓库地址与分支名；非 Git 目录留空即可。
3. 填写任务说明与交接内容（可选点「用轻量模型整理」先用场景模型里的轻量 Lyra 模型整理成清晰清单），点击「发送给 Vega」。
4. Nova 创建关联 Stage 记录交接，并通过 `nova_verify` 发送到 Vega（Bot 作为普通任务执行，群组直接发进群聊）。后台每 25 秒通过 `nova_result` 轮询，任务结束后将结论、待办与证据摘要写回原 Stage 和父会话，并可下载经哈希校验的 JSON 回执日志。

## 从 Vega 接回

1. 在首页输入框工具栏打开「从 Vega 接回」，搜索或浏览 Vega 中的 Bot / 群聊任务（含已完成、待处理与进行中任务）。
2. 点击任务预览其标题、状态、可选仓库与分支名、原任务说明、结论、待办与执行详情。
3. 如任务带有仓库信息且本地有唯一匹配的克隆项目，会自动预选该目录；否则默认当前工作目录，也可点「选择目录」任选本地目录。
4. 点击「确认接回」，Nova 通过 `nova_take` 获取交接文本快照并新建本地 Lyra 会话带入上下文（不改动本地文件或 Git 状态）。

## 本地回归

```sh
npm run check
npm run build
TEST_BROWSER=/path/to/chromium node scripts/vega-handoff-ui.test.mjs
VEGA_TEST_REPO=/absolute/path/to/vega cargo test --manifest-path src-tauri/Cargo.toml --lib vega -- --include-ignored
```
