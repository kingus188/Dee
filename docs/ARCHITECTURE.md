# 应用与模块

`crates/dee-server` 是唯一的 API 服务。它通过 HTTP、WebSocket 和 SSE 向网页和桌面客户端提供接口，也可以直接提供构建后的网页。需要独立静态资源服务或反向代理时，启动 `dee-web`。

各模块职责、文件迁移对照和验收范围见[目录与模块重组方案](MODULE_PLAN.md)。

| 目录 | 职责 |
| --- | --- |
| `crates/dee-server` | 鉴权、会话、原生 Codex 调用、任务调度、通知、数据存储及 Teams、邮件、微信集成 |
| `crates/dee-core` | 任务状态、状态转换与设备协作协议的公共逻辑 |
| `crates/dee-web` | 静态资源、HTTP 流式代理与 WebSocket 转发 |
| `crates/dee-desktop` | 本机桌面壳、Agent 会话、设备协作及内置服务管理 |
| `crates/dee-wechat` | 可选的 iLink 桥接程序 `wx-bot` |
| `apps/web` | React 界面，由 esbuild 打包到 `apps/web/dist` |
| `crates/dee-protocol` | Rust 数据结构、序列化和 TypeScript 类型生成 |
| `packages/contracts` | 生成的协议类型及前端方法接口 |
| `crates/dee-cli` | 统一的构建、验证、启动和运维入口 |

```mermaid
flowchart LR
  Browser[浏览器] --> Gateway[dee-web]
  Gateway --> API[dee-server]
  Browser --> API
  Desktop[dee-desktop] --> API
  API --> CLI[原生 Codex CLI]
  API --> Data[(SQLite / PostgreSQL)]
  API <--> Bridge[wx-bot]
```

## 开发命令

从仓库根目录运行。依赖与平台要求见 [Rust 运行与迁移](RUST.md)。

```sh
pnpm install --frozen-lockfile
cargo dee check
cargo dee build
cargo dee test
```

运行 `cargo dee --help` 查看命令。根目录的 pnpm 脚本转发到同一入口。

- 修改 `crates/dee-protocol/src` 中的数据结构后执行 `cargo dee protocol`，将生成结果与 Rust 定义一起提交。`cargo dee protocol --check` 检查类型是否与源码一致。生成类型位于 `packages/contracts/src/generated/`，手写方法接口和公共入口 `index.ts` 位于上一级目录。
- `cargo dee backup verify <目录>` 调用 `dee-backup` 校验备份。`cargo dee wechat --config <文件> status` 检查微信桥状态。
- `cargo build --locked -p dee-server` 单独构建后端。运行 `target/debug/dee-server` 或 `pnpm run start:api` 启动。网页资源可通过 `DEE_WEB_DIST` 指定。
- `pnpm start` 先构建网页再启动 API。`pnpm run dev` 在进程退出后自动重启，修改源码后需重新构建。
- `pnpm run start:web` 构建网页并启动独立网关，通过 `API_ORIGIN` 选择后端。
- `pnpm run desktop` 启动原生桌面壳。macOS 上 `pnpm run desktop:package` 将桌面壳、服务端、Codex 和网页资源打包到 `dist/desktop/Dee.app`。

## 代码与数据边界

Rust 工作区由根目录 `Cargo.toml` 声明。服务端从 [bootstrap.rs](../crates/dee-server/src/bootstrap.rs) 装配数据库、共享状态和后台任务。`auth.rs` 校验凭据，`api/` 处理 HTTP、WebSocket 和 SSE。两种请求共用 [routes.rs](../crates/dee-server/src/api/routes.rs) 分发。`conversations/` 管理消息提交和快照，`runtime/` 负责聊天队列、模型调用和工具授权，`tasks/` 负责任务执行、恢复及回写。`channels/` 下的 `graph/`、`teams/`、`mail/` 和 `wechat/` 分别维护 Microsoft Graph 接入、Teams、邮件和微信。

桌面端的 `shell/` 管理窗口、菜单和 WebView 事件。`agent/bridge/` 校验页面来源和请求，`agent/actions.rs` 分发操作，`agent/providers/` 处理模型协议，`agent/peer/` 管理设备协作。网页由 `apps/web/src/app/` 装配页面与导航，通用控件放在 `ui/`。

会话保存在 `DATA_DIR/dee.sqlite`。待办、笔记与日报使用 `DATABASE_URL` 选择 PostgreSQL 或本地 SQLite。旧数据通过显式导入命令迁移，操作前先阅读[旧版数据说明](RUST.md#旧版数据)。

前端和协议包由 `pnpm-workspace.yaml` 和 TypeScript project references 管理。跨包通过 `@assistant/*` 公开入口导入，网页仅从 `contracts` 导入协议类型。`scripts/check-boundaries.ts` 检查包依赖方向、循环引用及浏览器与 Node 的边界。

## 验证与部署

`cargo dee check` 检查 Cargo 全部目标、生成的协议类型、TypeScript 和依赖边界。`cargo dee test` 运行 Rust 工作区测试和网页测试。`crates/dee-server/tests` 和 `crates/dee-web/tests` 直接启动原生程序，使用临时目录、SQLite、动态回环端口和本地模型模拟服务。涉及模型的用例需要安装工作区依赖提供的原生 Codex，也可通过 `DEE_CODEX_BIN` 指定。

Docker 的 `server` 和 `web` 目标分别运行 `dee-server` 和 `dee-web`。Node.js 用于构建网页和取得原生 Codex 程序。两个运行镜像都使用 Debian，网关只需静态资源及 API 地址。PDF 和 DOCX 解析在 API 镜像中使用 `pdftotext`、`unzip` 和 `xsltproc`。
