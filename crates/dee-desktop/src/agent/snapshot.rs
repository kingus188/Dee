use super::{Agent, INVALID, Reply, STORAGE, Session, Store, providers::now};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

impl Session {
    fn runs(&self) -> Vec<Value> {
        if self.agent == "pi" {
            return vec![];
        }
        let sid = self
            .messages
            .first()
            .map(|m| m.0.as_str())
            .unwrap_or_default();
        self.messages.iter().enumerate().filter_map(|(i,(key,request))|{
            let id=key.strip_prefix("user:")?;
            let record=&self.records[id];
            let status=match record["status"].as_str(){
                Some("done")=>"succeeded",
                Some(v @ ("failed"|"cancelled"|"interrupted"))=>v,
                _ if i+1==self.messages.len() && self.status=="running"=>"running",
                _=>"unknown",
            };
            let result=self.messages.get(i+1).filter(|m|m.0.strip_prefix("assistant:reply-")==Some(id)).map(|m|m.1.as_str());
            let reviews=record["reviews"].as_array().map_or(&[][..],Vec::as_slice);
            let mut run=json!({"id":id,"sessionId":sid,"agent":self.agent,"status":status,"request":request,"result":result,
                "review":"unsupported","reviewRevision":reviews.len(),"reviews":reviews,
                "cancellation":match status{"cancelled"=>"confirmed","interrupted"=>"unknown",_=>"not_requested"}});
            if !self.thread.is_empty(){run["nativeSessionId"]=json!(self.thread);}
            if status=="succeeded"{
                let payload=json!([sid,id,request,"done",result.unwrap_or("")]).to_string();
                let version=format!("{:x}",Sha256::digest(payload));
                let decision=reviews.iter().rev().find(|r|r["resultVersion"]==version).and_then(|r|r["decision"].as_str()).unwrap_or("pending");
                run["review"]=json!(decision);
                run["resultVersion"]=json!(version);
            }
            Some(run)
        }).collect()
    }
}

impl Store {
    pub(super) fn review(&mut self, input: &str) -> Reply {
        let v: Value = serde_json::from_str(input).map_err(|_| INVALID)?;
        let id = v["requestId"].as_str().ok_or(INVALID)?;
        let run = self
            .active()
            .runs()
            .into_iter()
            .find(|r| r["id"] == id)
            .ok_or(INVALID)?;
        if run["status"] != "succeeded"
            || run["sessionId"] != v["sessionId"]
            || run["resultVersion"] != v["resultVersion"]
            || run["reviewRevision"] != v["expectedRevision"]
            || !matches!(v["decision"].as_str(), Some("accepted" | "rejected"))
        {
            return Err("结果或验收已变化，请刷新");
        }
        let mut item = json!({"revision":v["expectedRevision"].as_u64().ok_or(INVALID)?+1,"decision":v["decision"],"resultVersion":v["resultVersion"],"reviewedAt":now()});
        if let Some(reason) = v.get("reason") {
            let reason = reason
                .as_str()
                .filter(|s| s.encode_utf16().count() <= 2000)
                .ok_or(INVALID)?
                .trim();
            if !reason.is_empty() {
                item["reason"] = json!(reason);
            }
        }
        let mut reviews = run["reviews"].clone();
        reviews.as_array_mut().ok_or(INVALID)?.push(item);
        let old = std::mem::replace(&mut self.active_mut().records[id]["reviews"], reviews);
        if self.save().is_err() {
            self.active_mut().records[id]["reviews"] = old;
            return Err(STORAGE);
        }
        Ok(String::new())
    }
}

impl Agent {
    pub(super) fn snapshot(&self) -> String {
        let s = self.store.active();
        let live = &self.live;
        let approvals: Vec<_> = live
            .gates
            .iter()
            .filter(|g| g.response.is_none() && g.expires > tokio::time::Instant::now())
            .map(|g| &g.display)
            .collect();
        let mut external = json!({"activities":live.activities,"approvals":approvals,"status":if approvals.is_empty(){&s.status}else{"waiting"}});
        if !s.thread.is_empty() {
            external["sessionId"] = json!(s.thread);
        }
        if live.progress.is_object() {
            external["progress"] = live.progress.clone();
        }
        let mut messages: Vec<_> = s
            .messages
            .iter()
            .filter_map(|(key, text)| {
                let (role, id) = key.split_once(':')?;
                Some(json!({"role":role,"id":id,"text":text}))
            })
            .collect();
        let stream = live.text();
        if !stream.is_empty()
            && let Some(id) = live.progress["requestId"].as_str()
        {
            messages.push(json!({"role":"assistant","id":format!("reply-{id}"),"text":stream}));
        }
        let ready = self.ready();
        let resume = match (s.agent.as_str(), live.resume) {
            ("acp" | "omp", None) => "unknown",
            (_, Some(false)) => "unsupported",
            _ => "supported",
        };
        let mut state = json!({"agent":s.agent,"workspace":s.workspace,"configured":ready.is_ok(),"busy":self.run.is_some() || self.choosing,
            "messages":messages,"external":external,"runs":s.runs(),
            "capabilities":{"nativeResume":resume,"approval":"provider-request","cancellation":"process-stop","historyTransfer":"text-only","rollback":false},
            "model":{"api":"","baseUrl":"","model":s.config["model"].as_str().unwrap_or(""),"contextWindow":0,"maxTokens":0,"hasApiKey":false}});
        if s.agent == "pi" {
            state["piAccess"] = s.config["access"].clone();
            state["piEffort"] = s.config["effort"].clone();
            if s.config.get("model").is_some() {
                state["piModel"] =
                    json!({"provider":s.config["provider"],"modelId":s.config["model"]});
            }
        } else {
            state["agentConfig"] = s.config.clone();
        }
        if let Some(error) = ready.err().or(live.error).or(match s.status.as_str() {
            "failed" => Some("本机执行失败，未自动重试"),
            "interrupted" => Some("上次执行意外中断，未自动重试"),
            _ => None,
        }) {
            state["error"] = json!(error);
        }
        state.to_string()
    }
}
