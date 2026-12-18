# Starlink 手机与浏览器接入

## 连接

1. 在电脑 Nova 的「设置 → 团队」保存团队 Token 和中转站地址。在「设置 → Starlink」启用本机服务，等待显示已就绪。
2. 点击「手机扫码接入」，用自己的设备扫码。也可以从手机打开中转站的 `/starlink/`，手动输入 Token。二维码含有团队 Token，拥有它的人可以操作目标机的会话、文件和终端。不要转发截图。
3. 点击手机顶栏的会话名或搜索图标打开全部会话。右上角可新建会话或打开当前工作区。点击左侧菜单中的主机名进入连接详情，可断开连接。手机输入框回车换行，点发送提交。
4. 在支持安装的浏览器中，可添加到主屏幕。需要联网，手机断网时不缓存或重放发送操作。主机重启或升级后若出现资源版本不一致，刷新页面。

现有团队远控入口 `/remote/` 和桌面端 Nova 到 Nova 的连接继续保留。手机布局只作用于窄屏浏览器，桌面客户端小窗不启用。宽屏浏览器沿用桌面分屏。断线恢复后会重订阅事件、上报可见会话、刷新快照，并重新附着运行中的终端。

## 中转站要求

客户端升级不会自动更新独立中转站。已提供 Web 入口的中转站可直接使用。只支持 Bearer 鉴权的旧站可先走下方固定上游代理。

- 推荐在专用 HTTPS 域名部署，HTTPS 和 WSS 同源。反向代理保留 Host、X-Forwarded-Proto 和 WebSocket Upgrade 头。浏览器不应信任任意第三方提供的同源脚本。参考服务只接受预配置的一个可信主机，默认仅监听回环地址。
- 桌面 Host 用 Bearer 接入 `/v2/starlink/host`。未登录的 `GET /starlink/` 返回登录表单。新二维码把凭据放在 URL 片段中，登录页清掉片段并 POST 到相对路径 `./login`，服务写入 HttpOnly Cookie 并跳转回入口。保留旧的 query 登录兼容，避免记录查询串。退出调用 `POST ./logout`。反向代理带前缀时必须同时转发 Web 和 WebSocket 路径。
- 中转站向 Host 发送 `{"op":"web.asset","id":"req-1","path":"index.html"}`，接收 `web.asset.res`。成功时包含 `ok`、`mime`、`immutable`、`dataBase64`，失败时含 `status` 和 `error`。参考服务按目标机、版本及路径缓存，合并同资源并发请求。HTML 注入 `<meta name="nova-starlink-auth" content="cookie">`，浏览器端禁止缓存入口。仅缓存构建资源，不缓存会话和图片响应。
- 浏览器通过 `/v2/starlink/client` 连接。中转站绑定 clientId，转发 invoke、subscribe、unsubscribe、emit、asset 和回包。默认兼容文本和 gzip JSON。支持批量 Channel 的客户端可协商 `batch`。只有支持二进制封包及分片组装的中转站才可声明 `binaryEnvelope`，参考服务使用兼容格式。
- 发布包读取内嵌资源。开发时先执行 `npm run build`，再运行桌面客户端。开发模式仅读取预构建的 dist，不会因远端请求启动本地构建。

## 本地联调

在测试进程的环境变量 `NOVA_STARLINK_TOKEN` 中配置测试主机的团队 Token，再运行 `npm run starlink:web -- --port 8321`。把测试主机的中转站设为该服务。它仅实现 Starlink 协议，不包含完整团队服务。请在可信网络和隔离的测试配置中使用。

已有旧站可改为 `npm run build` 后运行 `npm run starlink:web -- --upstream https://relay.example.com`。在代理根路径打开登录页并手动输入 Token。代理只连接预设上游。此模式的浏览器 WebSocket 查询串包含凭据，请关闭相应的访问日志。不要将本地代理直接暴露到公网。

## 验证

执行 `npm run check`、`npm run build`、`npm run test:starlink-web`。可通过 TEST_BROWSER 指定本机 Chrome 或 Edge。浏览器回归使用真实构建和参考中转站，桌面端用测试 Host 模拟。Rust 端执行 `cargo test --manifest-path src-tauri/Cargo.toml --lib starlink::`。
