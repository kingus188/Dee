# Dee 微信桥

Compose 的 `wechat` profile 从工作区的 `dee-wechat` 构建 Rust 二进制 `wx-bot`。保留原服务名、回环端口、状态卷和 Alpine 运行用户。镜像构建不再拉取 Go 源码。协议基线为 [wx-bot 57ed5f5](https://github.com/lawrencewzen/wx-bot/tree/57ed5f56eedce782e378483f762c7565c45ade5d) 和 Dee 的二维码 POST、引用分离、成功后提交游标补丁。

## 切换

后端启用 `WECHAT_ENABLED=1`。两端配置一致的 `WECHAT_WEBHOOK_KEY` 与 `WECHAT_SEND_TOKEN`，两值必须不同。后端已有持久配置时以实际生效的值为准。`PI_OFFLINE=1` 禁止登录和常驻轮询。

先停止旧桥并备份状态卷，避免两个进程同时消费。旧卷已有有效会话时跳过登录。登录会独占绑定目录，重新扫码前也要停桥。不同账号使用不同绑定名。

```sh
docker compose --profile wechat build wx-bot
docker compose --profile wechat stop wx-bot
docker compose up -d pi-durable-assistant
docker compose --profile wechat run --rm wx-bot status
# 仅首次登录或会话过期时，在私密终端扫码
docker compose --profile wechat run --rm wx-bot login primary
docker compose --profile wechat up -d wx-bot
docker compose --profile wechat exec wx-bot wx-bot status
```

每个绑定沿用 `session.json`、`context_tokens.json`、`cursor`、`expired`，新增 `receipts.sqlite` 和进程锁。二维码支持最多 271 字节，可通过 `WX_BOT_QR_PNG` 指定私有 PNG 路径。不要公开二维码、状态卷或登录日志。

## 接口和重试

- 默认仅允许扫码本人。入站向 `127.0.0.1:3000/channels/wechat/incoming` 发 Bearer 请求。引用单列为 `quote`，文字、语音转写及附件类型按 Dee 协议传递，桥不下载或上传附件。
- 每条入站取得 2xx 后记回执，整批成功后推进游标。若崩溃发生在后端接受和桥写回执之间，Dee 仍按绑定、发件人和消息编号去重。
- 发送使用 `POST http://127.0.0.1:18790/v1/send`、Bearer 鉴权和 JSON 字段 `binding`、`to`、`text`。每条出站任务应提供唯一且重试不变的 `X-Pi-Event-ID`。同绑定、同收件人、同编号按 2000 字符分段记录进度。明确拒绝后可从失败段继续。编号冲突或已发起但结果不明返回 409，须人工核对。无编号请求独立发送，重试可能重复。
- 会话过期 `-14` 停止对应绑定轮询并写入过期标记。重新登录后启动桥，已被后端标记为阻止的消息不会自动补发。

离线验证使用 `cargo test --locked --offline -p dee-wechat`。测试仅使用临时目录、模拟账号与回环 HTTP 服务。
