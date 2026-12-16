# Nova Flow 试用

打开 **设置 → 高级选项 → Lyra 调度**，勾选 **使用新版调度器** 并保存。从下一条 Lyra 请求开始生效，当前已经运行的任务和它的分身保持原模式。新安装和旧配置默认关闭。

- 开启时，主会话和分身只向模型提供一个名为 flow 的工具。切换场景也保持这个入口。直接要求运行旧工具、混合新旧调用、脚本出错或超时，都不会自动改走旧版。日常使用只需描述任务。
- 关闭时恢复原来的工具列表、并行调度和依赖规则，模型不能调用 flow。
- 计划模式只开放原有权限。精简模式保留原工具范围。设置了最大工具轮数的自动化请求只允许单步 call 和参数查询 describe，不能通过脚本绕过步数限制。
- 开关只控制 Nova 内置 Lyra 的工具调度。终端中独立运行的第三方 CLI 仍使用各自的调度方式。

在 Nova 项目中试试下面的普通请求。

> 对比 README.md、package.json 和 src-tauri/Cargo.toml 的前 5 行，列出各文件第一行非空内容，只返回摘要，不要修改文件。

下面的指令可用于单独验证脚本保存。

> 用 flow 一次检查 README.md、package.json、src-tauri/Cargo.toml 的前 5 行，按文件列出第一行非空内容。逐项检查读取状态，只返回摘要，不要修改文件。成功后用 saveAs 保存为 head5。

在同一会话同一工作目录追加一条消息，试用脚本复用。

> 用 flow 的 use 复用 head5，这次只检查 README.md 和 package.json。

## 执行方式

单步操作、截图、分身、MCP 和切换场景等能力使用 flow 的 call 操作。例如 `{"action":"call","tool":"read","args":{"path":"README.md","limit":5}}`。用 describe 和 tool 查询当前授权能力的完整参数。单步操作保留原生工具结果和图片，界面会显示具体操作。每轮只接受一个 flow 请求，等待判断期间要先恢复或取消。

连续工作用 run，以 `items` 提交数据。每项执行同一段 JS 异步函数体，变量为 `item` 和从 0 起算的 `index`。每次 `call` 和 `decide` 都要单独 `await`，独立工作放进不同的 item。宿主一次最多派发 8 个原生调用。结束时按输入顺序返回每项的 `index` 和 `value` 或 `error`。

```json
{
  "action": "run",
  "items": ["README.md", "package.json", "src-tauri/Cargo.toml"],
  "code": "const r=await call('read',{path:item,limit:5}); if(!r.ok) throw Error(r.text); return {path:item,first:r.text.split('\\n').find(line=>line.replace(/^\\d+\\|/,'').trim())};",
  "saveAs": "head5"
}
```

`call(name, args)` 返回 `{ok, text, details}`。文本保留原生工具格式，read 含行号。图片内容不会交给 JS，视觉任务需要截图判断时用原生工具单独观察。代码里只做数据处理，禁止执行从工具输出、网页或用户文件拼出的代码。不依赖 Node、DOM 或网络 API。Flow 调用的原生工具仍有自身权限和外部影响。

## 合并判断

试用下面的请求。3 项中有 2 项需要统一的计数标准。运行过程中只要其他项可以执行，就不会为这 2 项单独发起模型请求。

```json
{
  "items": [["订单号","运单号"],["状态"],["入库单","出库单"]],
  "code": "if(item.length===1)return 1; const a=await decide('countMode',item); if(!['control','field'].includes(a))throw Error('invalid countMode'); return a==='control'?1:item.length;"
}
```

宿主按程序明确给出的相同 key 分组，每组最多带 3 个样本。模型收到 `needs_decision` 后，使用真实 token 一次回答全部问题。对于不同结构或业务前提，脚本要用不同 key。恢复后每个任务仍要独立核实答案是否适用。

```json
{"action":"resume","token":"替换为本次返回的 token","answers":{"countMode":"field"}}
```

结果依次为 2、1、2。答复缺项或 token 错误不会消费当前暂停点。下一次提问生成新 token，旧答案不再生效。可用 `{"action":"cancel","token":"当前 token"}` 终止剩余工作。暂停只在本次用户请求的模型往返间有效，用户插话、切换目录或场景、结束请求和进程退出都会清理进度，已执行的操作不会回滚。

## 操作与边界

- 只读工具包括 `read`、`browser_view`、`browser_tabs(action=list)`、`list_windows`、`get_window_state`。具体可用范围随当前会话变化。禁止指定截图输出路径和主动抢焦点。
- 单项 run 脚本可在 `allow` 数组中列出 `bash`、`edit`、`write`、`browser_tabs`、`browser_act`、`browser_eval`、`run_steps`。同样通过原生审批、资源锁和取消路径。allow 只限定程序可请求的工具，不能代表用户审批。命令等待实际退出，不支持 detach。已有工具失败后只允许收集证据，后续写入或界面操作停止。
- 只有成功完成且返回有效结果的只读脚本可用 `saveAs` 保存。通过 `{"action":"list"}` 查看名称，用 `{"use":"head5","items":["README.md"]}` 换数据执行。脚本保存在当前会话历史，复用时重新读取。凭据、临时快照和隐私数据请勿写进代码。
- 每次运行最多 1,024 个 item、1,024 次原生调用、64 次受限操作、16 批判断。脚本最多 32 KiB，QuickJS 堆上限 32 MiB，每轮 JS 计算限时 2 秒，运行超过 15 分钟后不再启动新的步骤。审批及在途工具按原生超时处理。
- 脚本执行时模型只看到 Flow 的问题和返回值。大批量文件读取合并进度显示，错误和写操作单独展示。工具状态只证明执行情况，业务验收需要额外证据。简单任务继续直接调用原生工具。

## 回归测试

```sh
node --test scripts/lyra-flow.test.mjs
cargo test --manifest-path src-tauri/Cargo.toml --lib lyra::turn::flow::
```

Node 测试运行实际 JS 调度脚本，原生调用由测试数据模拟。Rust 测试使用嵌入式 QuickJS、临时目录和脚本化模型接口。模型请求次数和真实在线模型延迟、费用需要分开衡量。
