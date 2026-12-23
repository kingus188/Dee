use super::*;
use crate::agent::approval::Decision;
use uuid::Uuid;

impl Wire {
    async fn claude_init(&mut self) -> Result<Value> {
        let id = Uuid::new_v4().to_string();
        self.write(json!({"type":"control_request","request_id":id,"request":{"subtype":"initialize","hooks":{},"sdkMcpServers":[]}})).await?;
        timeout(START, async {
            loop {
                let msg = self.read().await?;
                match msg["type"].as_str() {
                    Some("control_response") => {
                        let r = &msg["response"];
                        if r["request_id"] != id
                            || r["subtype"] != "success"
                            || !r["response"].is_object()
                        {
                            return Err(FAILED);
                        }
                        return Ok(r["response"].clone());
                    }
                    Some("control_request") => self.claude_deny(&msg["request_id"]).await?,
                    Some("system" | "keep_alive") => {}
                    _ => return Err(FAILED),
                }
            }
        })
        .await
        .map_err(|_| FAILED)?
    }

    async fn claude_deny(&mut self, id: &Value) -> Result<()> {
        self.write(json!({"type":"control_response","response":{"subtype":"error","request_id":id,"error":"Unsupported or expired request"}})).await
    }

    pub(super) async fn claude_models(&mut self) -> Result<Vec<Value>> {
        let response = self.claude_init().await?;
        let mut rows:Vec<_>=array(&response["models"]).iter().filter_map(|m|{
            let id=config::name(&m["value"])?;
            let efforts:Vec<_>=array(&m["supportedEffortLevels"]).iter().filter_map(config::name).collect();
            Some(json!({"id":id,"name":config::name(&m["displayName"]).unwrap_or(id),"efforts":efforts}))
        }).collect();
        rows.sort_by_key(|v| v["id"] != "default");
        Ok(rows)
    }

    async fn claude_control(&mut self, v: &Value) -> Result<()> {
        let req = &v["request"];
        let id = &v["request_id"];
        if self.thread.is_empty()
            || req["subtype"] != "can_use_tool"
            || !req["input"].is_object()
            || id.as_str().is_none()
        {
            return self.claude_deny(id).await;
        }
        let input = &req["input"];
        let tool = config::name(&req["tool_name"]).ok_or(FAILED)?;
        let question = tool == "AskUserQuestion";
        let gate = if question {
            Gate::new(
                id,
                "Claude 需要补充信息",
                input,
                Decision::ClaudeInput(input.clone()),
            )?
        } else {
            Gate::new(
                id,
                &format!("Claude 请求使用 {tool}"),
                input,
                Decision::ClaudeTool(input.clone()),
            )?
        };
        match self.config["permissionMode"].as_str() {
            Some("bypassPermissions") if !question => {
                self.write(gate.reply(true, &Value::Null)).await
            }
            Some("dontAsk") if !question => self.write(gate.reply(false, &Value::Null)).await,
            _ => self.ask(gate),
        }
    }

    pub(super) async fn claude(&mut self, text: &str) -> Result<()> {
        self.claude_init().await?;
        self.cancel = json!({"type":"control_request","request_id":Uuid::new_v4().to_string(),"request":{"subtype":"interrupt"}});
        self.write(json!({"type":"user","message":{"role":"user","content":text},"parent_tool_use_id":null,"session_id":self.thread})).await?;
        let mut block = String::new();
        loop {
            let v = self.next().await?;
            if let Some(id) = v
                .get("session_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                self.bind(id)?;
            }
            let message = &v["message"];
            match v["type"].as_str() {
                Some("control_request") => self.claude_control(&v).await?,
                Some("control_cancel_request") => {
                    self.live(|l| l.gates.retain(|g| g.rpc != v["request_id"]))?
                }
                Some("stream_event") => {
                    let e = &v["event"];
                    if e["type"] == "message_start" {
                        block = string(&e["message"]["id"])?.into();
                    }
                    if e["type"] == "content_block_delta"
                        && e["delta"]["type"] == "text_delta"
                        && !block.is_empty()
                    {
                        self.text(&block, e["delta"]["text"].as_str().ok_or(FAILED)?, true)?;
                    }
                }
                Some("assistant" | "user") => {
                    let mut text = String::new();
                    for part in array(&message["content"]) {
                        match part["type"].as_str() {
                            Some("text") if v["type"] == "assistant" => {
                                text.push_str(part["text"].as_str().ok_or(FAILED)?)
                            }
                            Some("tool_use") => {
                                self.activity(&part["id"], string(&part["name"])?, "running")?
                            }
                            Some("tool_result") => self.activity(
                                &part["tool_use_id"],
                                "工具调用",
                                if part["is_error"] == true {
                                    "failed"
                                } else {
                                    "done"
                                },
                            )?,
                            _ => {}
                        }
                    }
                    if !text.is_empty() {
                        self.text(string(&message["id"])?, &text, false)?;
                    }
                }
                Some("result") => {
                    if v["subtype"] != "success"
                        || v["is_error"] != false
                        || v["session_id"] != self.thread
                        || self.thread.is_empty()
                    {
                        return Err(FAILED);
                    }
                    if self.live(|l| l.bytes == 0)?
                        && let Some(result) = v["result"].as_str()
                    {
                        self.text("result", result, false)?;
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
    }
}
