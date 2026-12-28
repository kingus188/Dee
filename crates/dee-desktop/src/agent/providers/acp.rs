use super::*;
use crate::agent::approval::Decision;

fn option<'a>(options: &'a Value, category: &str) -> Option<&'a Value> {
    array(options)
        .iter()
        .find(|o| o["category"] == category && o["type"] == "select")
}

fn entries(group: &Value) -> Vec<&Value> {
    array(&group["options"])
        .iter()
        .flat_map(|o| {
            o["options"]
                .as_array()
                .map_or(std::slice::from_ref(o), Vec::as_slice)
        })
        .collect()
}

impl Wire {
    async fn acp_init(&mut self) -> Result<Value> {
        let init=self.request("initialize",json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"dee","version":"0.1.0"}})).await?;
        if init["protocolVersion"] != 1 {
            return Err(FAILED);
        }
        let load = init["agentCapabilities"]["loadSession"] == true;
        if self.shared.is_some() {
            self.live(|l| l.resume = Some(load))?;
        }
        let mut params = json!({"cwd":self.cwd,"mcpServers":[]});
        let method = if self.thread.is_empty() {
            "session/new"
        } else {
            if !load {
                return Err("该 Agent 不支持恢复，请新建会话");
            }
            params["sessionId"] = json!(self.thread);
            "session/load"
        };
        let session = self.request(method, params).await?;
        if self.thread.is_empty() || session.get("sessionId").is_some() {
            self.bind(string(&session["sessionId"])?)?;
        }
        let mut options = session["configOptions"].clone();
        for (key, category) in [("model", "model"), ("effort", "thought_level")] {
            if key == "effort" && self.shared.is_none() {
                break;
            }
            if let Some(value) = self.config.get(key) {
                let opt = option(&options, category).ok_or(MODEL)?;
                if !entries(opt).iter().any(|e| &e["value"] == value) {
                    return Err(MODEL);
                }
                options=self.request("session/set_config_option",json!({"sessionId":self.thread,"configId":string(&opt["id"])?,"value":value})).await?["configOptions"].take();
            }
        }
        if self.shared.is_none() {
            return Ok(options);
        }
        let modes = &session["modes"];
        let available = array(&modes["availableModes"]);
        let mode =
            if self.config["access"] == "full" && available.iter().any(|m| m["id"] == "default") {
                Some("default")
            } else {
                config::name(&self.config["mode"])
            };
        if let Some(mode) = mode {
            if !available.iter().any(|m| m["id"] == mode) {
                return Err("该 Agent 不支持指定模式");
            }
            if modes["currentModeId"] != mode {
                self.request(
                    "session/set_mode",
                    json!({"sessionId":self.thread,"modeId":mode}),
                )
                .await?;
            }
        }
        Ok(options)
    }

    pub(super) async fn acp_models(&mut self) -> Result<Vec<Value>> {
        let options = self.acp_init().await?;
        let model = option(&options, "model").ok_or(MODEL)?;
        let efforts: Vec<_> = option(&options, "thought_level")
            .into_iter()
            .flat_map(entries)
            .filter_map(|e| config::name(&e["value"]))
            .collect();
        let mut models:Vec<_>=entries(model).into_iter().filter_map(|v|{
            let id=config::name(&v["value"])?;
            Some(json!({"id":id,"name":config::name(&v["name"]).unwrap_or(id),"efforts":efforts}))
        }).collect();
        models.sort_by_key(|m| m["id"] != model["currentValue"]);
        Ok(models)
    }

    pub(super) async fn acp(&mut self, text: &str) -> Result<()> {
        self.acp_init().await?;
        let id = self.seq + 1;
        self.cancel =
            json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.thread}});
        self.write(json!({"jsonrpc":"2.0","id":id,"method":"session/prompt","params":{"sessionId":self.thread,"prompt":[{"type":"text","text":text}]}})).await?;
        let mut block = 0;
        loop {
            let v = self.next().await?;
            let p = &v["params"];
            if let Some(rpc) = v.get("id") {
                match v["method"].as_str() {
                    None if rpc == id
                        && v.get("error").is_none()
                        && v["result"]["stopReason"] == "end_turn" =>
                    {
                        return Ok(());
                    }
                    None => return Err(FAILED),
                    Some("session/request_permission") => self.permission(rpc, p).await?,
                    _ => self.write(unsupported(rpc)).await?,
                }
            } else if v["method"] == "session/update" && p["sessionId"] == self.thread {
                let update = &p["update"];
                match update["sessionUpdate"].as_str() {
                    Some("agent_message_chunk") if update["content"]["type"] == "text" => self
                        .text(
                            &block.to_string(),
                            update["content"]["text"].as_str().ok_or(FAILED)?,
                            true,
                        )?,
                    Some("tool_call" | "tool_call_update") => {
                        block += 1;
                        self.activity(
                            &update["toolCallId"],
                            update["title"].as_str().unwrap_or("工具调用"),
                            match update["status"].as_str() {
                                Some("completed") => "done",
                                Some("failed") => "failed",
                                _ => "running",
                            },
                        )?;
                    }
                    _ => {}
                }
            }
        }
    }

    async fn permission(&mut self, id: &Value, p: &Value) -> Result<()> {
        let cancel = json!({"outcome":{"outcome":"cancelled"}});
        let opts = array(&p["options"]);
        let selected = |kind: &str| {
            let opt = opts.iter().find(|o| o["kind"] == kind)?;
            let key = config::name(&opt["optionId"])?;
            (opts.iter().filter(|o| o["optionId"] == key).count() == 1)
                .then(|| json!({"outcome":{"outcome":"selected","optionId":key}}))
        };
        let Some(allow) = selected("allow_once")
            .filter(|_| p["sessionId"] == self.thread && p["toolCall"].is_object())
        else {
            return self
                .write(json!({"jsonrpc":"2.0","id":id,"result":cancel}))
                .await;
        };
        let gate = Gate::new(
            id,
            p["toolCall"]["title"]
                .as_str()
                .unwrap_or("ACP Agent 请求权限"),
            &p["toolCall"],
            Decision::Choice(allow, selected("reject_once").unwrap_or(cancel)),
        )?;
        if self.config["access"] == "full" {
            self.write(gate.reply(true, &Value::Null)).await
        } else {
            self.ask(gate)
        }
    }
}
