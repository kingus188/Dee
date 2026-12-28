# Dee 桌面程序

从仓库根目录运行 `cargo dee desktop` 连接已有服务器，或运行 `cargo dee desktop --local` 启动独立的本机服务。首次构建前执行 `pnpm install --frozen-lockfile`。macOS 上运行 `cargo dee package` 生成临时签名的 `dist/desktop/Dee.app`。

## macOS 连接设置

- 按 `Cmd+,` 切换服务器或本机模式。远程服务器使用 HTTPS 根地址，证书须通过校验。显式设置的 `ASSISTANT_SERVER_URL` 优先于保存的地址。
- 连接受口令保护的 HTTPS 服务器后，选择 Dee 菜单中的“登录当前服务器…”。程序使用 `demo` 账号换取短期会话。口令只用于本次登录。会话过期或服务器重启后重新登录。
- 桌面端与网页共用邮件投递队列。macOS 通知中心确认展示后，客户端向服务器确认送达。连接设置显示提醒状态。

本机模式可选择 Codex、Claude Code、Pi、OMP 和 ACP，可切换工作目录、处理审批和管理本机技能。会话保存在 `~/Library/Application Support/Dee/native-agent`。旧版 Electron 的账号、证书例外和历史记录不会自动导入。

[运行与迁移](../../docs/RUST.md) · [设备协作](../../docs/RUST.md#设备协作) · [本机技能](../../docs/LOCAL_SKILLS_MANAGEMENT.md)
