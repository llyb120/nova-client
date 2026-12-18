# Starlink 手机与浏览器接入

## 连接

1. 在电脑 Nova 的「设置 → 团队」保存团队 Token 和中转站地址。在「设置 → Starlink」启用本机服务，等待显示已就绪。新配置默认关闭。从带旧远控开关的版本升级后需重新开启一次。
2. 点击「手机扫码接入」，用自己的设备扫码。也可以在中转站的 `/starlink/` 或另一台 Nova 的 Starlink 设置里手动输入弹窗中的配对码。持有码的人有权操作目标机的会话、文件、终端和设置，请勿分享二维码或截图。只有团队 Token 不能配对。
3. 点击手机顶栏的会话名或搜索图标打开全部会话。右上角可新建会话或打开当前工作区。手机输入框回车换行，点发送提交。宽屏浏览器保留桌面分屏。
4. 无头模式执行 `Nova server config set starlink-host-enabled true`，从本机 Nova 数据目录的 `starlink-pairing` 文件读取 `code`。用同一命令设为 `false` 关闭，执行 `Nova server pairing regenerate` 重新生成。

## 断开与撤销

- 在手机左侧菜单的连接详情点击「断开连接」，通过 `POST ./logout` 注销当前浏览器。其他设备的独立登录仍然有效。
- 网络中断时保留配对。重连后重新订阅事件、上报可见会话、刷新快照，并重新附着运行中的终端。不缓存或重放操作。
- 手机扫码、网页手动登录和另一台 Nova 的 Starlink 共用长期配对码。配对码保存在本机独立文件中。关闭本机服务会断开现有接入，重启或重新开启仍可用原码。
- 在「手机扫码接入」点击「重新生成」并确认，会更新二维码和配对码，断开所有接入。新码在中转站登记后旧码和旧登录全部失效。切换团队身份或中转地址会自动换码。
- 旧版 `/remote/`、远控快照上传和辅助 SSE 已移除。关闭也会暂停常驻团队连接、漫游、目录上报和中转模型的后台刷新。主动验证团队 Token、使用模型服务、作为接入端连接其他机器仍是独立操作。

## 中转站要求

需要支持独立配对的中转站。推荐在专用 HTTPS 域名部署，只接受可信主机提供的 Web 前端。反向代理保留 Host、X-Forwarded-Proto、WebSocket Upgrade 及配对头，转发 Web 和 WebSocket 两类路径。不记录凭据、登录请求体或查询串。

- Host 向 `/v2/starlink/host` 发送团队 Bearer 和 `X-Starlink-Pairing`（`sl1_` 加 32 位随机十六进制字符）。收到 `host.ready` 且 `pairing: true` 后才接受操作。接入端用配对码或登录 Cookie 连接 `/v2/starlink/client`。中转站必须按连接分配并覆盖 clientId，只转发 invoke、subscribe、unsubscribe、emit、asset，不能允许接入端伪造控制帧。
- 未登录的 `GET /starlink/` 返回登录表单。二维码把配对码放在 URL 片段中，登录页清除片段并 POST 到相对路径 `./login`，服务写入 HttpOnly Cookie 并跳转回入口。HTML 注入 `<meta name="nova-starlink-auth" content="cookie">`，浏览器禁止缓存入口。
- 通过 `{"op":"web.asset","id":"req-1","path":"index.html"}` 按需向 Host 请求前端构建。兼容 `web.asset.res` 的 dataBase64、gzip JSON 和协商后的二进制分片。只缓存构建资源，不缓存会话与远程图片。发布包读取内嵌资源，开发模式只读取预构建的 dist。
- `npm run starlink:web -- --port 8321` 启动本地单主机参考服务，使用测试环境变量 NOVA_STARLINK_TOKEN 指定允许登记的 Host。仅在隔离环境联调，参考服务的 Cookie 直接携带配对码，退出只清理本浏览器的登录，彻底撤销请重新生成配对码。固定上游桥接模式仍需上游支持独立配对，不能让旧站支持新版 Host。

## 验证

执行 `npm run check`、`npm run build`、`npm run test:starlink-web`。可通过 TEST_BROWSER 指定本机 Chrome 或 Edge。测试使用真实构建和模拟 Host。将 TEST_RELAY_PORT 设为回环地址的测试中转端口，白名单仅配置测试账号 mobile-test-token，可额外验证主题切换、断线恢复及退出。Rust 端执行 `cargo test --manifest-path src-tauri/Cargo.toml --lib starlink::`。
