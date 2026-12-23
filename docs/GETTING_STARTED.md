# 快速开始：运行小 D

## 在本机体验长期记忆

使用 dev 分支的 Rust 服务。准备稳定版 Rust（含 Cargo）、Node.js ≥ 22.19、pnpm 12.9.1 和 Git。以下命令适用于 macOS 和 Linux 的新工作目录。

~~~bash
git clone --branch dev https://github.com/kingus188/Dee.git
cd Dee
pnpm install --frozen-lockfile
pnpm run build
DATA_DIR=./data/first-run target/debug/dee-server
~~~

打开 **http://127.0.0.1:3000**。如果端口已占用，在最后一行命令前加上 PORT=3001 并打开相应端口。服务会创建本机 SQLite 数据库。复查时用相同的数据目录。

1. 打开「更多 → 长期记忆」，选择「创建第一条记忆」或「新增记忆」。此处可以在「模型待配置」状态下操作。
2. 输入「检查合同时，如果缺少验收日期，请先列出缺项，等我补齐后再算付款截止日。」点击「保存记忆」。
3. 刷新页面，打开刚创建的记录，核对正文、来源和版本 1。
4. 点击「撤回记忆」，检查当前版本为 2。展开历史版本，核对原文仍可查阅。只对试用记录做此操作。

[观看 35 秒演示](showcase/memory.mp4) · [查看撤回后的界面](showcase/memory.png)

## 接入对话和业务功能

按 Ctrl+C 停止体验服务。聊天和生成任务需要原生 Codex CLI（放入 PATH 或设置 DEE_CODEX_BIN）和支持 Responses 结构化输出的模型服务。Daylight 待办、笔记和日报另需 PostgreSQL 连接 DATABASE_URL，详见[配置说明](CONFIGURATION.md)。

在新克隆的目录中复制配置模板，已有配置请直接编辑。

~~~bash
cp .env.example .env
~~~

用编辑器填写以下变量：

| 变量 | 填写内容 |
| --- | --- |
| `LLM_API` | Rust 仅接受 `codex`，要求 Responses 接口支持结构化输出 |
| `LLM_BASE_URL` | 模型服务的实际 API 基础地址 |
| `LLM_MODEL` | 服务商提供的模型 ID |
| `LLM_API_KEY` | 服务商要求的 API Key |

地址和模型名必须来自实际服务配置，不要直接使用文档中的占位值。调用费用和可用能力由所选服务商决定。

```bash
set -a
. ./.env
set +a
DATA_DIR=./data/first-run target/debug/dee-server
```

重新打开上面的本机地址。需要独立 Web 网关时仍可运行 `pnpm run start:web`，默认入口为 **http://127.0.0.1:8080**，上游由 `API_ORIGIN` 指定。

Shell 导入方式适用于简单的 `KEY=value` 配置；值包含特殊字符时需正确加引号，也可以直接由系统注入环境变量。不要把密钥发到 Issue。

`pnpm run desktop` 连接已有后台，默认地址为 `http://127.0.0.1:3000`。可通过 `ASSISTANT_SERVER_URL` 指定其他地址。`pnpm run desktop --local` 启动独立本机服务，使用单独数据目录。

## 确认实际功能

1. 打开小 D，发送一条普通消息，核对回复和模型服务连接。
2. 让它记录一个待办或备忘，检查对应记录；Daylight 待办与日报写入 PostgreSQL。
3. 设置短期提醒，查看是否在会话中触发。
4. 提交适合后台执行的任务，查看运行状态和完成结果。
5. 提交一条长期记忆，确认批准后才用于后续对话。

实际模型可能不支持工具调用、图片或某些协议字段。出现 401、404 或模型错误时，先核对 API 地址、协议和凭据。

旧模拟会话及未记录模型的历史会话会保留，正式模型使用新的聊天记录，不会将这些旧会话直接切换到真实模型。旧 `/api/crash` 接口已删除；恢复机制由自动化测试验证，真实模型恢复行为需独立验收。

## 图片与文本附件

| 项目 | 支持情况 |
| --- | --- |
| 图片 | PNG / JPEG / WebP / GIF，校验文件签名 |
| 文本 | UTF-8 文本、Markdown、CSV、JSON 和代码文件 |
| 文件数 | 每次最多 5 个 |
| 大小 | 图片每个最多 5 MiB，文本每个最多 200 KiB，总计最多 10 MiB |

在输入框旁添加附件，或拖动文件到聊天区域。图片理解要求模型支持图像；微信 iLink 通道仍不解析图片、视频和文件附件。

## 持续运行与部署

- [部署与备份](DEPLOYMENT.md)：Docker、HTTPS、访问密码和数据卷备份。
- [配置参考](CONFIGURATION.md)：知识库、通知和模型参数。
- [微信接入](WECHAT.md)：启用通道、扫码及消息送达限制。

关闭网页或退出桌面应用不会停止后端任务；后端进程必须持续运行。周期计划按固定分钟间隔执行，不是按当地时区的日历调度。没有配置通知渠道时，提醒和完成结果仅在应用中显示。

## 自动化检查

```bash
pnpm run check
pnpm test
```

测试在隔离数据目录中使用模拟模型，不需要真实模型凭据。它们验证接口和恢复逻辑，不替代真实模型、微信与部署验收。

遇到问题请参考 [故障排查](TROUBLESHOOTING.md)，提供已脱敏日志和复现步骤。
