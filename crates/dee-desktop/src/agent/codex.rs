use super::*;
use crate::agent::approval::Decision;

impl Wire {
    async fn codex_init(&mut self) -> Result<()> {
        self.request(
            "initialize",
            json!({"clientInfo":{"name":"dee","title":"Dee","version":"0.1.0"},"capabilities":{}}),
        )
        .await?;
        self.write(json!({"method":"initialized"})).await
    }

    pub(super) async fn codex_models(&mut self) -> Result<Vec<Value>> {
        self.codex_init().await?;
        let mut settings = self
            .request("config/read", json!({"cwd":self.cwd,"includeLayers":false}))
            .await?;
        let current = settings["config"]["model"].take();
        drop(settings);
        let mut query = json!({});
        let mut rows = vec![];
        loop {
            let page = self.request("model/list", query.clone()).await?;
            for model in array(&page["data"]) {
                let Some(id) = config::name(&model["model"]) else {
                    continue;
                };
                let efforts: Vec<_> = array(&model["supportedReasoningEfforts"])
                    .iter()
                    .filter_map(|e| config::name(&e["reasoningEffort"]))
                    .collect();
                let row = json!({"id":id,"name":config::name(&model["displayName"]).unwrap_or(id),"efforts":efforts});
                if current == id || (current.is_null() && model["isDefault"] == true) {
                    rows.insert(0, row)
                } else {
                    rows.push(row)
                }
            }
            let Some(cursor) = page["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
                break;
            };
            if self.seq > 32 || query["cursor"] == cursor {
                return Err(FAILED);
            }
            query["cursor"] = json!(cursor);
        }
        Ok(rows)
    }

    pub(super) async fn codex(&mut self, text: &str, id: &str) -> Result<()> {
        self.codex_init().await?;
        let mut opts = json!({"cwd":self.cwd,"approvalPolicy":self.config["approvalPolicy"].as_str().unwrap_or("untrusted"),"approvalsReviewer":"user","sandbox":self.config["sandbox"].as_str().unwrap_or("read-only")});
        let method = if self.thread.is_empty() {
            "thread/start"
        } else {
            opts["threadId"] = json!(self.thread);
            opts["excludeTurns"] = json!(true);
            "thread/resume"
        };
        let start = self.request(method, opts.clone()).await?;
        let expected = match opts["sandbox"].as_str() {
            Some("read-only") => "readOnly",
            Some("workspace-write") => "workspaceWrite",
            Some("danger-full-access") => "dangerFullAccess",
            _ => return Err(INVALID),
        };
        if start["approvalsReviewer"] != "user"
            || start["approvalPolicy"] != opts["approvalPolicy"]
            || start["sandbox"]["type"] != expected
        {
            return Err("Codex 返回的权限与所选配置不一致，已停止");
        }
        self.bind(string(&start["thread"]["id"])?)?;
        let mut input = json!({"threadId":self.thread,"input":[{"type":"text","text":text}],"clientUserMessageId":id});
        for key in ["model", "effort"] {
            if let Some(v) = self.config.get(key) {
                input[key] = v.clone();
            }
        }
        let response = self.request("turn/start", input).await?;
        let turn = string(&response["turn"]["id"])?;
        self.cancel = json!({"method":"turn/interrupt","id":self.seq+1,"params":{"threadId":self.thread,"turnId":turn}});
        loop {
            let v = self.next().await?;
            let p = &v["params"];
            let method = v["method"].as_str().unwrap_or("");
            let bound = p["threadId"] == self.thread
                && (p["turnId"] == turn || (p.get("turnId").is_none() && p["turn"]["id"] == turn));
            if let Some(rpc) = v.get("id") {
                if !bound || p["turnId"] != turn || method.is_empty() {
                    self.write(unsupported(rpc)).await?;
                } else {
                    self.codex_request(rpc, method, p).await?;
                }
                continue;
            }
            if method == "serverRequest/resolved" && p["threadId"] == self.thread {
                self.live(|l| l.gates.retain(|g| g.rpc != p["requestId"]))?;
                continue;
            }
            if !bound {
                continue;
            }
            let item = &p["item"];
            match method {
                "item/agentMessage/delta" => {
                    self.text(string(&p["itemId"])?, string(&p["delta"])?, true)?
                }
                "item/completed" if item["type"] == "agentMessage" => self.text(
                    string(&item["id"])?,
                    item["text"].as_str().ok_or(FAILED)?,
                    false,
                )?,
                "item/started" | "item/completed"
                    if matches!(
                        item["type"].as_str(),
                        Some("commandExecution" | "fileChange" | "mcpToolCall" | "webSearch")
                    ) =>
                {
                    self.activity(
                        &item["id"],
                        item["tool"].as_str().unwrap_or(string(&item["type"])?),
                        if item["status"] == "failed" {
                            "failed"
                        } else if method == "item/completed" {
                            "done"
                        } else {
                            "running"
                        },
                    )?;
                }
                "turn/completed" if p["turn"]["id"] == turn => {
                    return if p["turn"]["status"] == "completed" {
                        Ok(())
                    } else {
                        Err(FAILED)
                    };
                }
                _ => {}
            }
        }
    }

    async fn codex_request(&mut self, rpc: &Value, method: &str, p: &Value) -> Result<()> {
        let full = self.config["sandbox"] == "danger-full-access"
            && self.config["approvalPolicy"] == "never";
        let (title, yes, no) = match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => (
                if method.contains("commandExecution") {
                    "Codex 请求执行命令"
                } else {
                    "Codex 请求修改文件"
                },
                json!({"decision":"accept"}),
                json!({"decision":"decline"}),
            ),
            "item/permissions/requestApproval" if p["permissions"].is_object() => (
                "Codex 请求额外权限",
                json!({"permissions":p["permissions"],"scope":"turn"}),
                json!({"permissions":{},"scope":"turn"}),
            ),
            "mcpServer/elicitation/request" => {
                let schema = &p["requestedSchema"];
                let meta = &p["_meta"];
                if p["mode"] != "form"
                    || meta["codex_approval_kind"] != "mcp_tool_call"
                    || config::name(&meta["tool_name"]).is_none()
                    || config::name(&p["serverName"]).is_none()
                    || schema["type"] != "object"
                    || schema["properties"]
                        .as_object()
                        .is_none_or(|v| !v.is_empty())
                    || schema
                        .get("required")
                        .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
                {
                    return self
                        .write(json!({"id":rpc,"result":{"action":"decline"}}))
                        .await;
                }
                (
                    "Codex 请求 MCP 工具审批",
                    json!({"action":"accept","content":{}}),
                    json!({"action":"decline"}),
                )
            }
            "item/tool/requestUserInput" => {
                return self.ask(Gate::new(
                    rpc,
                    "Codex 需要补充信息",
                    p,
                    Decision::CodexInput,
                )?);
            }
            _ => return self.write(unsupported(rpc)).await,
        };
        let gate = Gate::new(rpc, title, p, Decision::Choice(yes, no))?;
        if full {
            self.write(gate.reply(true, &Value::Null)).await
        } else {
            self.ask(gate)
        }
    }
}
