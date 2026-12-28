# Dee 目录与模块重组方案

本次重组基于 `dev` 的 `2a5f18b`。运行入口见[应用与模块](ARCHITECTURE.md)。

HTTP 和 WebSocket 共用 [API 路由](../crates/dee-server/src/api/routes.rs)。修改邮件路由可从[通道分发](../crates/dee-server/src/channels/mod.rs)和[邮件模块](../crates/dee-server/src/channels/mail/mod.rs)入手。聊天队列和恢复测试见 [queue.rs](../crates/dee-server/src/runtime/queue.rs)。

## 仓库入口

保留现有 7 个 Cargo 包。Rust 源码按包查找，前端按页面和功能查找。部署、构建和历史资料各有固定位置。

```text
dee-agent/
├── crates/
│   ├── dee-server/       API、会话、服务端执行、任务与业务集成
│   ├── dee-desktop/      原生窗口、本机 Agent、设备协作客户端
│   ├── dee-web/          静态资源库和独立 HTTP/WebSocket 网关
│   ├── dee-wechat/       wx-bot 进程、iLink 登录、轮询和出站回执
│   ├── dee-core/         跨端复用的运行状态、状态转换和任务摘要
│   ├── dee-protocol/     对外数据结构、序列化和 TypeScript 生成器
│   └── dee-cli/          cargo dee 命令分发
├── apps/web/             React 页面、浏览器请求、资源和组件测试
├── packages/contracts/   @assistant/contracts 的公开类型入口
├── scripts/              前端构建、平台打包、已有运维脚本入口
├── deploy/               微信、数据库和反向代理部署配置
├── docs/                 当前架构、操作说明与设计记录
└── artifacts/            历史验收材料
```

- `dee-server` 使用 `dee-web` 的 `serve_static`，独立网关同时使用相同的静态文件实现。`apps/web` 负责生成这两处消费的页面。
- `dee-core` 只接收有复用方的业务规则。`dee-protocol` 描述线上字段、枚举及缺省值。两者独立于 WebView、HTTP 框架和数据库。
- `dee-cli` 调用各程序。备份继续由 `dee-server/src/bin/dee-backup.rs` 提供，和数据库格式、恢复测试一起维护。
- 每个包的单元测试跟随实现，跨进程用例和专属样本放在该包的 `tests/`。服务器与网关各自负责启动和关闭自己的测试进程。

## 服务端

基线中，`dee-server/src` 有 127 个 Rust 文件，共 32,995 行，含内嵌测试和备份程序。其中 `channels` 有 10,346 行，`tasks` 有 6,363 行。原先的 `chat.rs` 同时定义了共享状态、公共响应和聊天执行流程。`transport.rs` 同时负责鉴权、网络请求、离线导入和后台任务启动。下表列出各部分的去向。

```text
crates/dee-server/src/
├── main.rs                选择服务、导入或 Teams 自聊命令
├── bootstrap.rs           装配配置、数据库、监听器与后台任务
├── state.rs               共享状态、数据库锁和变更信号
├── config.rs              服务配置与模型目录
├── clock.rs               统一时间戳格式和精度
├── auth.rs                会话、设备凭据与委派权限判断
├── api/                   HTTP、WebSocket、SSE、凭据提取、同源校验与路由
├── conversations/         会话、消息、附件、搜索、分叉、归档与快照
├── runtime/               领取会话、执行一轮、工具权限与 Codex 调用
├── tasks/                 计划、目标、后台任务、调查和执行结果回写
├── business/              Daylight、笔记、日报及 SQLite/PostgreSQL 实现
├── channels/              graph/、teams/、mail/、wechat/
├── peers/                 服务端配对、授权、委派、回执与文件
├── history/               历史检索、情景摘要和来源撤回
├── personal/              个人记忆、技能与知识库
├── materials/             资料检索、草稿和写入确认
├── notifications/         通知偏好、队列与投递
├── legacy/                旧数据读取、导入与兼容验证
└── bin/dee-backup.rs      备份、校验和隔离恢复
```

### 文件去向

| 原位置 | 现位置 | 拆分时要保留的行为 |
| --- | --- | --- |
| `chat.rs` 的 `App`、`locked`、`notify` | `state.rs` | 普通变更和设备协作变更仍使用各自的订阅信号。鉴权配置与 HTTP 中间件分开，状态层无需导入路由。 |
| `transport.rs` 的 `Auth`、`authorize` 和 `same_origin` | `auth.rs` 管凭据和权限，`api/auth.rs` 管请求头、同源与中间件 | 区分普通会话、设备配对和微信 Webhook 三种凭据，分别验证错误凭据和跨接口访问。 |
| `chat.rs` 的 `Reply`、`error`、`failure`、`now` | `api/reply.rs`、`clock.rs` | 固定错误码、错误文案及时间精度。其他业务模块逐步改用自己的错误类型，由接口入口转换。 |
| `transport.rs` 的 `serve` | `bootstrap.rs`、`api/mod.rs` | 离线导入单独退出。普通启动保留两个聊天循环、一个后台任务循环和各通道的启动条件。 |
| `transport.rs` 的请求处理与 `App::request` | `api/{auth,http,socket,sse,routes}.rs` | HTTP 和 WebSocket 复用业务分发。保留同源、请求体上限、设备令牌范围及微信独立鉴权。 |
| `chat.rs` 的建表、查询、提交、视图和分派，`attachments.rs`、`search.rs` | `conversations/{store,submit,view,routes,attachments,search}.rs` | 会话更新和提交去重共享原事务。归档、移除、分叉后重检访问权限。 |
| `chat.rs` 的 `turn`、`claim_chat`、`next_chat`、`work` | `runtime/{turn,queue}.rs`、`runtime/tools/policy.rs`、`tasks/worker.rs` | 领取与状态变更原子提交，模型调用在数据库锁外执行。重启时区分排队中和已经开始的工作。 |
| `codex.rs`、`codex/stream.rs`、`utility.rs` | `runtime/codex/`、`runtime/tools/utility.rs` | 模型适配器负责进程、流和取消。交互聊天、子任务、目标和微信机主任务分别校验工具权限。 |
| `execution.rs`、`business/pg_execution.rs` | `tasks/execution.rs`、`business/pg_execution.rs` | 任务模块负责入队和结果确认，业务模块负责落库。重试复用原请求标识。 |
| `channels.rs` 及其子模块、顶层 `wechat.rs` 和 `wechat/` | `channels/{graph,teams,mail,wechat}/` | Graph 共用令牌续期与请求校验。Teams 负责分流、回复、自聊和投递核查。微信服务端负责身份、会话和分段回复，桥进程负责 iLink。 |

### 一条消息经过哪些模块

```mermaid
flowchart TD
  HTTP[HTTP] --> API[鉴权与共享路由]
  WS[WebSocket] --> API
  API --> Submit[会话提交与去重]
  Submit --> Queue[(会话队列)]
  Queue --> Turn[执行一轮]
  Tasks[后台任务] --> Turn
  Turn --> Model[Codex 适配器]
  Turn --> Tools[按本轮权限调用工具]
  Turn --> Save[会话结果写入并通知订阅者]
  Turn --> Finish[后台任务结果回写并通知订阅者]
  Save --> View[会话快照]
  View --> Client[SSE / WebSocket]
```

HTTP 和 WebSocket 向同一个提交入口写入消息。后台任务从自己的队列领取工作，复用单轮执行逻辑。会话和任务分别提交结果，事务成功后再通知订阅者。模块间按需传入数据库连接、模型或通知句柄，逐步缩小直接接收整个 `App` 的范围。

### 何时独立出运行时

先在 `dee-server/src/runtime/` 内整理。当前服务端执行依赖工具目录、任务状态和业务库，桌面端还要处理工作目录、原生线程和交互审批。等两端出现稳定复用的执行接口，且该接口能脱离 `App`、WebView 和业务数据库独立测试，再评估 `dee-runtime`。首选核对取消、流式事件和子进程生命周期。

## 桌面端与前端

| 路径 | 来源与职责 |
| --- | --- |
| `dee-desktop/src/shell/` | 从 `main.rs` 移出窗口、菜单和 WebView 事件。连接、凭据、导航策略、本地服务和邮件提醒沿用独立模块。 |
| `dee-desktop/src/agent/bridge/` | 负责页面来源校验、请求解析与响应，连同桥接脚本及测试一起维护。操作分发位于 `agent/actions.rs`。 |
| `dee-desktop/src/agent/providers/` | 收拢 `protocol.rs` 和 Codex、Claude、Pi、ACP 适配器。OMP 继续共用 ACP。审批、会话存储、知识库和技能仍由本机 Agent 管理。 |
| `dee-desktop/src/agent/peer/` | 本机任务确认、同步、文件和 MCP。与服务端 `peers/` 通过协议交互，共享任务摘要算法。 |
| `apps/web/src/app/` | 从 `ui/App.tsx` 及导航模块归拢页面装配、顶层状态与导航。通用控件留在 `ui/`，聊天、日历、编辑器等继续按功能分目录。 |
| `packages/contracts/src/generated/` | 集中生成的数据类型。三个手写方法接口放在外层，由 `index.ts` 统一导出。同步更新生成器的输出、导入和过期文件检查，验证所有 `@assistant/contracts` 调用方。 |

## 实施顺序与验收

按下列顺序迁移，涉及路径的调用方、构建脚本和测试在同一步更新。

| 步骤 | 范围 | 验收重点 |
| --- | --- | --- |
| 1 | 移出共享状态、响应和时钟 | 业务模块对 `chat` 中公共定义的导入清零，错误响应、归档及设备订阅测试通过。 |
| 2 | 分离启动、鉴权和请求分发 | HTTP 与 WebSocket 对同一请求返回一致结果。覆盖 SSE、跨域拒绝、微信入口和仅导入模式。 |
| 3 | 分离会话、执行循环和任务回写 | 同会话串行、重复请求去重、取消、重启恢复、目标权限和只读委派通过。 |
| 4 | 按通道归组 | 验证 Teams 审批、邮件领取与确认、微信引用隔离、机主授权、回复顺序和重复投递。 |
| 5 | 拆分桌面桥和 Agent 适配器 | 验证来源校验、审批、停止、恢复、设备回执及 macOS 打包。 |
| 6 | 整理生成协议和前端入口 | 连续两次生成无差异，公开类型兼容，网页构建和组件测试通过。实际检查网页与桌面导航、历史栏和原生窗口按钮。 |

每步运行 `cargo fmt --all --check`、`cargo clippy --workspace --locked --all-targets -- -D warnings`、`npm run check` 和 `npm test`。服务端和桌面端沿用已有二进制名称、配置项、数据目录和协议字段。需要改动这些约定时，单独评估迁移与回滚方式。
