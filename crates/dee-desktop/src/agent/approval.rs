use super::{INVALID, Reply, config::name};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant};
use uuid::Uuid;

pub(super) enum Decision {
    Choice(Value, Value),
    CodexInput,
    ClaudeInput(Value),
    ClaudeTool(Value),
}

pub(super) struct Gate {
    pub rpc: Value,
    pub display: Value,
    decision: Decision,
    pub expires: Instant,
    pub response: Option<Value>,
}

fn questions(input: &Value, claude: bool) -> Result<Value, &'static str> {
    let mut list = Vec::new();
    for q in input
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 32)
        .ok_or(INVALID)?
    {
        let text = q["question"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(INVALID)?;
        let id = if claude {
            text
        } else {
            name(&q["id"]).ok_or(INVALID)?
        };
        if list.iter().any(|v: &Value| v["id"] == id)
            || matches!(id, "__proto__" | "constructor" | "prototype")
        {
            return Err(INVALID);
        }
        let mut row = json!({"id":id,"text":text,"secret":q["isSecret"]==true});
        if !q["options"].is_null() {
            let options = q["options"]
                .as_array()
                .ok_or(INVALID)?
                .iter()
                .map(|o| {
                    o.as_str()
                        .or_else(|| o["label"].as_str())
                        .filter(|s| !s.trim().is_empty())
                        .ok_or(INVALID)
                })
                .collect::<Result<Vec<_>, _>>()?;
            row["options"] = json!(options);
        }
        list.push(row);
    }
    Ok(Value::Array(list))
}

impl Gate {
    pub fn new(
        rpc: &Value,
        title: &str,
        params: &Value,
        decision: Decision,
    ) -> Result<Self, &'static str> {
        if !(rpc.is_i64() || name(rpc).is_some()) || title.is_empty() {
            return Err(INVALID);
        }
        let mut display = json!({"id":Uuid::new_v4().to_string(),"title":title,"detail":""});
        if matches!(decision, Decision::CodexInput | Decision::ClaudeInput(_)) {
            display["questions"] = questions(
                &params["questions"],
                matches!(decision, Decision::ClaudeInput(_)),
            )?;
        } else {
            display["detail"] = json!(serde_json::to_string_pretty(params).map_err(|_| INVALID)?);
        }
        // Never authorize an operation whose details would have to be truncated.
        if display.to_string().len() > 64 * 1024 {
            return Err(INVALID);
        }
        Ok(Self {
            rpc: rpc.clone(),
            display,
            decision,
            expires: Instant::now() + Duration::from_secs(300),
            response: None,
        })
    }

    pub fn answer(&mut self, v: &Value) -> Reply {
        let allow = v["allow"].as_bool().ok_or(INVALID)?;
        if v["id"] != self.display["id"]
            || self.response.is_some()
            || Instant::now() >= self.expires
        {
            return Err(INVALID);
        }
        let answers = &v["answers"];
        if v.get("answers").is_some()
            && !answers.as_object().is_some_and(|a| {
                a.values().all(|v| {
                    v.as_str()
                        .is_some_and(|s| s.len() <= 16000 && !s.contains('\0'))
                })
            })
        {
            return Err(INVALID);
        }
        if allow && let Some(qs) = self.display["questions"].as_array() {
            if answers.as_object().is_none_or(|a| a.len() != qs.len()) {
                return Err(INVALID);
            }
            for q in qs {
                let a = &answers[q["id"].as_str().ok_or(INVALID)?];
                if a.as_str().is_none_or(|s| s.trim().is_empty())
                    || q["options"]
                        .as_array()
                        .is_some_and(|opts| !opts.is_empty() && !opts.contains(a))
                {
                    return Err(INVALID);
                }
            }
        }
        self.response = Some(self.reply(allow, answers));
        Ok(String::new())
    }

    pub fn reply(&self, allow: bool, answers: &Value) -> Value {
        let id = &self.rpc;
        match &self.decision {
            Decision::Choice(yes, no) => {
                json!({"jsonrpc":"2.0","id":id,"result":if allow{yes}else{no}})
            }
            Decision::CodexInput if allow => {
                let mut rows = json!({});
                for (k, v) in answers.as_object().unwrap() {
                    rows[k] = json!({"answers":[v]});
                }
                json!({"id":id,"result":{"answers":rows}})
            }
            Decision::CodexInput => unsupported(id),
            Decision::ClaudeInput(input) | Decision::ClaudeTool(input) => {
                let body = if allow {
                    let mut args = input.clone();
                    if matches!(self.decision, Decision::ClaudeInput(_)) {
                        args["answers"] = answers.clone();
                    }
                    json!({"behavior":"allow","updatedInput":args})
                } else {
                    json!({"behavior":"deny","message":"用户未授权此操作"})
                };
                json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":body}})
            }
        }
    }
}

pub(super) fn unsupported(id: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported or cancelled request"}})
}
