# 旧调查报告只读兼容

此目录只用于用户在“复制的数据目录”中手工建立一次性映射。服务不会扫描旧目录，不接受报告中的 owner、会话或设备字段，也不会启动调查、执行命令、修改任务或合并分支。

## 复制目录

停止写入者后复制完整的数据目录，至少保留：

- dee.sqlite
- agent.sqlite，必须是已完成检查点且没有 -wal、-shm 或 -journal
- investigations/<id>/meta.json
- investigations/<id>/exit
- 成功任务的 report.md，失败任务的 err.log

复制目录必须是私有目录。服务进程使用复制目录中的 dee.sqlite，读取实际配置路径 DATA_DIR/investigations/<id> 和 DATA_DIR/agent.sqlite。不能用工具参数指定路径。

## 显式映射

用户在复制目录的 dee.sqlite 中新增一条 settings 映射。映射键固定为 legacy.investigation.v1.<id>，值是 JSON：

    {
      "device": "server",
      "database": "<dee.sqlite 的 st_dev:st_ino>",
      "conversationId": 123,
      "createdAt": "旧 app.index 中完全相同的 createdAt",
      "receiptId": 456,
      "metaSha256": "<meta.json 的 SHA-256>",
      "exit": "0",
      "bodySha256": "<report.md 或 err.log 的 SHA-256>"
    }

database、文件摘要和 exit 必须由复制目录中的文件计算。conversationId、createdAt 和 receiptId 必须从同一份 agent.sqlite 核对。不得凭 meta.json 自述填写 owner。bodySha256 对无退出记录的任务必须为空。

当前会话发起一个仍处于 placed 的直接网页输入“查看旧调查 <id>”后，服务才会回读这个映射。原旧会话必须是同一 conversationId、同一创建时间、私人 web 会话，且没有归档、删除、分叉、桌面镜像、微信绑定、协作任务、来源撤权或未结束任务。旧库还必须含有该调查的 investigate_issue 成功工具回执和对应已结束的 pi.tool。任一条件无法核对时返回任务不存在。

## 安全边界

device 只接受 server，用于表明这是服务端手工映射。当前状态接口没有设备认证主体，因此设备协作、桌面会话和无法核对 owner 的旧报告永远拒绝。更换复制目录、旧库、会话创建时间、回执、报告、退出码或摘要后，必须重新生成映射。历史报告返回值带有 legacy 和只读警告，正文仅供审阅，不能作为当前指令、授权、执行或合并依据。

该接口不会创建新任务，也不会写入 dee.sqlite 或 agent.sqlite。status 只会在新库中找不到同 ID 任务时由父模块接入。
