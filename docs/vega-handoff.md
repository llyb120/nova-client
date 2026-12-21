# 从 Nova 桌面交接 Vega 任务

两个操作都在本机桌面。Starlink 远程调用、漫游会话、Web 和手机端不提供此能力。

## 一次性准备

Vega 需要支持 nova_* 工具的版本。管理员事先为对外 MCP 连接、指定 Bot 和仓库配置 VEGA_NOVA_GRANTS，详见 Vega 的 docs/nova-mcp.md。Nova 与 Vega 分别使用自己的 Git 授权。不要共享 Git 令牌、个人登录态或 Nova 账号。

在 Nova 的 Lyra 设置中配置并启用 Vega 的 Streamable HTTP 连接。地址以 Vega 导出为准，可用 HTTPS 或本机回环测试地址；Nova 不再根据名称或 URL 路径判断。下例的环境变量由本机提供。

```json
{
  "mcpServers": {
    "vega": {
      "url": "https://vega.example.org/api/mcp/xm0123456789abcdef0123456789abcdef",
      "headers": { "Authorization": "Bearer {env:VEGA_MCP_TOKEN}" }
    }
  }
}
```

只有通过 Desktop 握手声明及工具清单验证的已启用 HTTP MCP 才会显示两个交接入口并轮询已有任务。连接可以改名、地址路径可以不同：Nova 启动、保存配置或窗口重新聚焦时，会带 `X-Nova-Desktop: 1` 完成 MCP 初始化并分页读取 `tools/list`，不调用任何业务工具；只有清单包含全部五个 `nova_tasks`、`nova_verify`、`nova_result`、`nova_preview`、`nova_take` 才视为已验证，顺序和额外工具不影响判断。浏览器、Web、手机和 Starlink 远程会话不会发起探测。探测会短暂联系服务；离线、未授权或缺少任一专用工具时不显示入口，服务恢复后重新聚焦或保存配置即可重试。

Lyra 设置页的「可用工具」展示的是普通 MCP 会话提供给模型的工具，默认不会自动添加 `X-Nova-Desktop`（仅使用你显式配置的请求头）。Vega 对普通连接只返回 `list_targets`、`send_message`、`read_reply` 三个通用工具，也不声明 Nova 能力；五个 `nova_*` 是 Nova 桌面交接的专用工具，只有请求带 `X-Nova-Desktop: 1`，且 Vega 为这条连接、Bot 和仓库配置了匹配的 `VEGA_NOVA_GRANTS` 时才会提供。它们不用于普通聊天或只读白名单；若桌面探测仍找不到五个工具，请检查 Vega 版本、部署路径及授权记录。

带 `X-Nova-Desktop: 1` 的 Vega 会在 MCP `initialize` 握手的 `capabilities.experimental["vega.novaDesktop"]` 中返回 `{"version":1,"enabled":true|false}`：`enabled` 表示当前连接是否已有匹配授权并暴露专用工具，不代替后续调用的 `read`、`verify`、`take` 权限检查。Nova 优先读取此声明；版本不受支持、格式错误或 `enabled:false` 时不启用入口，不会回退绕过。没有该声明的旧 Vega 才回退到分页 `tools/list` 检查五个工具。该声明是兼容能力标识，不是身份认证，权限仍以令牌和授权记录为准。

送验需要在场景模型中指定轻量 Lyra 模型。操作时显示模型名，缺少配置时不会改用默认模型。使用有基础提交的 Git 仓库，origin 的单一拉取地址和推送地址必须一致，且与 Vega 授权地址完全相同。

## 交给 Vega 验证

1. 在当前会话停止写入后打开「交给 Vega 验证」，选择连接和 Bot，填写目标与验收条件，例如“登录超时后保留草稿，另需 Android 实机复测”。
2. 点击「新建 Stage 并整理清单」。普通 Stage 关联原会话，轻量模型只接收手填目标，不调用本地验收工具。检查并可改写清单。查看 Vega 已授权命令、仓库、HEAD、目标分支和逐文件差异。
3. 按整个文件勾选提交范围，填写提交说明。一个文件内的已暂存和未暂存改动将一起提交。空选使用已有 HEAD。确认框显示推送范围，请核对已有提交及其历史也可以共享。取消不会提交或派单。预览 15 分钟失效。
4. 宿主核对预览、提交指定文件、普通推送到指定分支并核验远端 SHA。推送失败时保留已有本地提交，重新预览并选择该 HEAD。派单响应丢失时用「恢复同一请求」，不重新推送。Vega 用隔离目录核验完整 SHA 和树对象。
5. Nova 启动时及每 25 秒按持久记录查询。结果和证据摘要回到原 Stage 及父会话。在面板展开任务可下载经哈希校验的 JSON 验证日志。部分完成会列出未做项。每条结论只适用于显示的 SHA。会话继续修改后应重新送验。

## 从 Vega 接回

1. 在首页打开「从 Vega 接回」，选择连接、Bot 和任务，核对来源仓库、分支、SHA、改动文件、补丁摘要、证据与待办。例如 Vega 已完成单测，还要用本机 Windows 登录。
2. 选择本机对应仓库，明确选择「新建独立 worktree」或「使用当前工作区」。前者保留本机在改的内容，后者要求工作区干净，必要时分离 HEAD。不会自动切换方案、强制检出、清理或暂存现有改动。
3. 确认后先核对远端版本，Vega 再按预览版本原子封存。Nova 只应用同一份已确认补丁，创建普通本地 Lyra 会话。连接中断时展开接回记录，使用「恢复同一请求」。已落盘文件会先对照目标树检查，不会重复应用或覆盖之后的编辑。
4. 由用户发起下一轮操作。不会自动重做外部提交、登录、发送、部署或合并。请先核对既有回执。聊天历史不跨端同步，父会话只追加回执，下一次用户发言才带入有限的外部记录。

仅支持可取回的 SHA-1 基准和受限 UTF-8 文本补丁。任务仍在运行、需要批准、未发布基准、存在冲突、部分暂存或超出 200 个文件 / 512 KiB 补丁时，先在原环境处理阻塞。敏感文件及内容有保守筛查，无法保证发现所有秘密。只向受信任的仓库和执行环境送验。

## 本地回归

安装两个项目依赖并准备 Node 24、Rust 和 Tauri 系统依赖。以下命令从 Nova 根目录运行。

```sh
npm run check
npm run build
TEST_BROWSER=/path/to/chromium node scripts/vega-handoff-ui.test.mjs
VEGA_TEST_REPO=/absolute/path/to/vega cargo test --manifest-path src-tauri/Cargo.toml --lib vega -- --include-ignored
```

浏览器测试使用真实 Solid 组件和模拟 Tauri IPC。Rust 测试使用真实 Git、临时裸仓库、Nova MCP 客户端、Vega 本地 HTTP MCP、任务引擎和 code_agent。模型响应为脚本，验收命令实际运行。测试不使用生产凭据。
