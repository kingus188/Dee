# Rust 运行与迁移

默认运行入口使用 Rust，包括 API、任务执行、Web 网关、macOS 桌面壳和可选微信桥。网页与桌面共用 `apps/web` 的 React 界面。API 服务端源码统一在 `crates/dee-server`。Node.js 用于前端构建、类型检查和界面测试。原生程序和运维工具由 Cargo 构建。

## 本机启动

从仓库根目录运行，使用稳定版 Rust、Node.js ≥ 22.19 和 pnpm 12.9.1。Linux 构建桌面壳还需要 GTK 3 和 WebKitGTK 4.1 开发包。

```sh
pnpm install --frozen-lockfile
pnpm run build
target/debug/dee-server
```

默认访问 http://127.0.0.1:3000 。只需部署编译好的服务和 `apps/web/dist`。从其他目录运行时通过 `DEE_WEB_DIST` 指向界面资源。可另起 `target/debug/dee-web`，默认监听 127.0.0.1:8080，使用 `API_ORIGIN` 选择后台。

- 服务读取进程环境。设置 `LLM_BASE_URL`、`LLM_MODEL`、`LLM_API_KEY` 或单独设置 `LLM_MODELS_FILE`。使用能处理 Responses 流和严格结构化输出的服务。只接受 `codex`，目录切换重启后生效。不复用个人 Codex 登录态。
- Rust 直接执行 `codex exec --json`。桌面安装包和服务器镜像使用 [OpenAI Codex SDK](https://developers.openai.com/codex/sdk/) 依赖中的原生程序。源码运行时使用 `DEE_CODEX_BIN` 指定原生程序，或从 PATH 查找。普通聊天使用隔离临时目录，Dee 根据本轮允许的工具列表处理请求。
- 未配置模型可以查阅会话。未配置 `DATABASE_URL` 时，Daylight、备忘和日报不可用。`DATABASE_URL=sqlite` 使用 `DATA_DIR/business.sqlite`。PostgreSQL 模式使用 `assistant` schema，目前支持可信网络中的非 TLS 连接。
- 默认开发模式无口令时只监听回环地址。生产环境设置 `NODE_ENV=production` 并配置服务口令。显式免登录会放开监听地址，只适合受控网络。对外入口使用 HTTPS。
- PDF 提取需要 `pdftotext`，DOCX 提取需要 `unzip` 和 `xsltproc`。

## 桌面

`pnpm run desktop` 连接已有后台。可用 `ASSISTANT_SERVER_URL` 指定服务器根地址，远端要求 HTTPS。`pnpm run desktop --local` 使用单独的本机数据目录和临时回环端口，退出应用时一并关闭服务。本机模式不继承业务数据库和知识目录，并停用外部消息通道。

macOS 运行 `pnpm run desktop:package` 生成临时签名的 `dist/desktop/Dee.app`。打开应用时，若未配置服务器地址则启动包内服务，使用 `~/Library/Application Support/Dee/local-server`。从 Finder 打开时不会自动加载终端设置的模型环境变量。要复用既有服务或其业务数据，显式选择该服务地址。

macOS 本机模式通过 Codex app-server、Claude Code、OMP、Pi 或通用 ACP 程序运行会话。客户端按本机安装与登录情况提供选项，支持工作目录、模型配置、过程记录、交互审批、停止与原生会话恢复。外部程序的协议和可用权限各不相同。只在本机回环首页提供原生 Agent 与技能目录接口。会话保存在 `~/Library/Application Support/Dee/native-agent`。

在 Dee 菜单按 `Cmd+,` 可打开连接设置。确认后在新窗口启动，保留原窗口；下次默认地址保存在 `~/Library/Application Support/Dee/server-url`。选择本机模式可清除记录。显式命令行 `--local` 或进程环境中的服务器地址优先。

连接 HTTPS 服务时，在 Dee 菜单选择“登录当前服务器…”。口令用于向当前服务器换取一小时有效的会话，服务器重启或会话过期后重新登录。macOS 桌面端会领取邮件提醒，确认系统已展示后再回执。旧版 Electron 的口令、证书例外和设备配对设置需要重新配置。

### 设备协作

服务端和 macOS 本机客户端均设置同一个 `PEER_TOKEN`，取 32 个随机字节的无填充 base64url 编码。只在本机客户端设置 `DEE_PEER_URL`，指向已配对的服务根地址，远端必须使用 HTTPS。客户端主动轮询，不需要对外开放端口。该地址用于协作，不会将本机工作台的其他数据切换到远程服务器。凭据只供同一用户的受信设备使用，可读取该用户允许协作访问的会话和任务。设备 ID 仅用于路由，不能隔离不同用户。撤销配对时应更换令牌并重启服务。

- 本机会话默认不上传。可手写摘要或用独立的受限 Codex 生成草稿。确认分享时会核对草稿是否仍对应当前会话。选择全文同步会包含以后新增的消息。切回本机不会撤回已上传的记录。服务器上的桌面副本只读，不上传原生线程 ID 和工作目录。
- 本机交互式 Codex 通过每轮专用的 MCP 套接字查询服务器会话、提交文本任务、查询进度或取消。回执按来源会话和任务编号去重。切到其他会话时等待，回到原 Codex 或 Claude 会话空闲后受限续跑，回执不能触发新的工具调用。
- 服务器委派的独立文本任务须在本机批准。执行前、执行期间及成功回传前会核对来源、任务内容和 15 分钟有效期。使用独立临时目录和新的 Codex 会话，不接入本机原会话、指定目录或工具。重启时中断的任务不会再次执行。未确认的结果最多尝试提交 5 次。
- 完成后可手动选择普通文件分享，单个文件不超过 1 MiB，每个任务最多 5 个。下载校验任务、设备、长度和 SHA-256，不覆盖已有文件。分享前请检查内容，文件不会自动脱敏。

## 旧版数据

1. 停止全部写入者，先执行[双存储备份与隔离恢复](DEPLOYMENT.md#手动双存储备份与隔离恢复)。保留完整旧库、日志和 PostgreSQL 快照。
2. 在隔离目录准备已完成检查点的 `agent.sqlite`，保留原件。不要手动删除 WAL 文件。目标库不得已有会话或个人记录。先导入，再打开新界面。
3. 使用 `DATA_DIR=/path/to/copy target/debug/dee-server --import-legacy`。该命令不启动网络服务。核对数量后使用同一 `DATA_DIR` 启动服务，再抽查内容、来源、归档状态和审批记录。
4. 仍保存于旧 `agent.sqlite` 或 `daylight.sqlite` 的待办、备忘和日报可单独导入。先将 `DATABASE_URL` 指向已备份的目标 PostgreSQL，再执行 `DATA_DIR=/path/to/copy target/debug/dee-server --import-business`。该命令只读源文件，在 PostgreSQL 中记录导入状态。遇到冲突将回滚，重复运行不会复制已导入的记录。已有 PostgreSQL 业务表无需重复迁移。
5. 需要回退时停止 Rust 进程，保留新库并在独立目录恢复旧程序及备份。先核对 PostgreSQL 的新增写入。两个 SQLite 库不会双向同步。

会话迁移的目标为 `dee.sqlite`，源库保持只读。成功后重复运行不会叠加记录。只导入可确认归属且已完成的私有网页纯文本会话，以及可确认由用户直接创建的已批准记忆和技能。撤权、来源不明、工具混合内容、附件、历史任务、旧通道和未完成的工作都可能被跳过。模型密钥和 Electron 本机历史不会自动迁入。

## 能力范围

- 可用的主流程包括 HTTP、WebSocket、SSE、对话及检索、附件、分叉、归档、消息去重、任务和提醒、目标、通知队列、待办、日报、备忘、技能、记忆和只读知识库。聊天支持排队，在工具已开始时等待该轮结束。服务重启后，已开始但结果未知的聊天标为未答复，避免自动重放。后台生成限于读取工具。
- 私人网页历史支持来源核对、原文回读、持久情景摘要、周合并及未完成事项。离线模式或缺少模型时不运行摘要生成。工具返回的原文和参数不随下一轮请求自动发送。人员撤回来源后，已生成的普通对话文本可能仍然包含此前回复的引用。
- 持续委托按轮提交 `goal_checkpoint`，使用模型返回的用量限制执行，完成后进入待验收状态。普通后台任务和同步子任务只提供受限读取工具。生产资料默认位于 `DATA_DIR/materials`，写入现行版本需要在同一会话完整展示并确认草稿。
- `INVESTIGATE_REPOS` 支持按白名单检查源码。inspect 模式只读，develop 模式要求原网页会话明确表达修改意图，然后在隔离副本中使用 Codex 编辑并生成本地分支。可选的 `#测试命令` 只在白名单和受限沙箱中运行。合并必须由同一用户发送精确的 `确认合并 <任务 ID>`，服务不会自动推送或部署。旧调查报告可在归属和撤权检查通过后只读导入。
- Teams 支持只读工具、历史归档、重要消息分流、明确确认后建待办、人工回复、草稿审核与授权代回。摘要分批、免打扰和发送前的来源复核由 Rust 执行。要转发摘要，请启用微信桥并明确配置已绑定的 `TEAMS_WECHAT_RECIPIENT`。当前自动代回依赖摘要消费者，关闭转发时不会触发。
- Outlook 支持设备码登录、令牌续期、增量同步、摘要投递和确认。列表只返回摘要，`outlook_read` 按 ID 读取最多 20,000 字的缓存纯文本，不改已读状态。邮件及新登录信息保存在本机 SQLite，请保护数据库与备份。
- 参考 [Rust 微信桥](../deploy/wechat/README.md) 启用 iLink。微信对话独立存储，按绑定及发件人隔离，不授予工具权限。消息重试复用同一发送编号。结果不明时请核实送达，勿直接重发。当前仅处理文本和引用，附件仅上报类型。
- 真实外部服务、企业租户权限、第三方 Agent 版本、旧数据和已安装客户端需要在目标环境另行验收。旧版协议回归通过不能证明上述能力与历史实现逐项等价。

## 验证

### 2026-12-20 本地验收记录

在 macOS arm64 上通过以下检查。使用临时 HOME、SQLite、独立 PostgreSQL 集群和本机模拟服务。未在用户数据库上运行导入。

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all --check` 和全工作区 Clippy，警告视为错误 | 通过 |
| `npm run check`、`npm run build`、`npm run desktop:package` | 通过 |
| `npm test` | 默认 Rust 测试及 1,517 项历史兼容测试通过 |
| `cargo test --workspace --locked -- --include-ignored` | 255 项通过，0 项失败，包含默认 Rust 测试、隔离 PostgreSQL、原生 Codex CLI 和桌面协作测试 |
| 包内程序 | 临时签名校验通过。重新启动包内服务器并读取首页、信息、会话、个人资料、通知、Teams 分流和送达接口，均返回 HTTP 200 |
| Codex 0.179.0 | 真实 CLI 和 app-server 接本机模拟 Responses，覆盖工具调用、只读子任务、开发分支、确认合并、目标检查点、用量、切换模型和恢复原线程 |
| 业务数据导入 | 临时 PostgreSQL 验证并发、重复导入、冲突回滚、修正重试与源文件只读 |
| 微信 | 发布版 `wx-bot` 在临时目录核对未登录状态，收发测试使用本地模拟接口 |

未做真实模型计费请求、第三方账号登录、真实消息投递、GUI 操作、Docker 构建或生产部署。非 Codex 本机 Agent 使用模拟协议。应用为临时签名构建，未公证。

### 复核方式

`npm run check` 检查 Rust、TypeScript 与依赖边界。`npm test` 运行 Rust 单元测试、进程级集成测试和网页测试。集成用例直接启动 Rust 二进制，业务数据使用临时 SQLite。`cargo test --workspace --locked -- --include-ignored` 还会启动隔离 PostgreSQL 和原生 Codex CLI，需提供 PostgreSQL 命令行工具和原生 Codex。模型回环测试只使用本机模拟的 Responses 服务。
