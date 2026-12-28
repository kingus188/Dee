//! Optional paired desktop. Only explicit approvals start a fresh, tool-free Codex turn.
use super::*;
use dee_core::peer_digest;
use reqwest::Client;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use tokio::{process::Command, runtime::Handle};
use url::Url;
use uuid::Uuid;
mod draft;
mod files;
mod mcp;
mod outbound;
pub(super) use mcp::{configure, mcp_stdio};
mod sync;

#[cfg(test)]
mod tests;

const NETWORK: &str = "协作服务器未连接，请检查地址和设备配对";
const EXPIRED: &str = "任务已变化、取消或授权已过期，请刷新";
const FAILED: &str = "执行中断，未自动重试";
type Result<T> = std::result::Result<T, &'static str>;
pub(super) struct Peer {
    root: Url,
    token: String,
    node: String,
    client: Client,
    db: Mutex<Connection>,
    snapshot: Mutex<Value>,
    uploading: tokio::sync::Mutex<()>,
    catalog: Mutex<Option<Value>>,
    draft: Mutex<Option<(String, tokio::sync::oneshot::Sender<()>)>>,
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

impl Peer {
    pub fn start(dir: &Path, runtime: &Handle, agent: Shared) -> io::Result<Option<Arc<Self>>> {
        let Some(raw) = env::var_os("DEE_PEER_URL").filter(|v| !v.is_empty()) else {
            return Ok(None);
        };
        let root =
            crate::policy::configured_server(|_| Some(raw.clone())).map_err(io::Error::other)?;
        let token = env::var("PEER_TOKEN").map_err(|_| io::Error::other(NETWORK))?;
        if token.len() != 43
            || !token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(io::Error::other(NETWORK));
        }
        let peer = Arc::new(Self::open(dir, root, token).map_err(io::Error::other)?);
        mcp::register(&peer);
        let p = peer.clone();
        runtime.spawn(async move{
            loop {
                if let Err(reason)=p.poll(&agent).await {
                    *p.snapshot.lock().unwrap()=json!({"error":reason,"jobs":[],"serverConnected":false,"collaboration":"unavailable"});
                }else if let Err(reason)=p.upload(&agent).await {
                    p.snapshot.lock().unwrap()["error"]=json!(reason);
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
        Ok(Some(peer))
    }

    fn open(dir: &Path, root: Url, token: String) -> Result<Self> {
        let db = Connection::open(dir.join("collaboration.sqlite")).map_err(|_| STORAGE)?;
        sync::init(&db)?;
        outbound::init(&db)?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS nodes(root TEXT PRIMARY KEY,id TEXT UNIQUE);
            CREATE TABLE IF NOT EXISTS receipts(node TEXT,id TEXT,digest TEXT,status TEXT,result TEXT,attempts INTEGER DEFAULT 0, PRIMARY KEY(node,id));").map_err(|_|STORAGE)?;
        db.execute(
            "INSERT OR IGNORE INTO nodes VALUES(?,?)",
            params![root.as_str(), format!("desktop-{}", Uuid::new_v4())],
        )
        .map_err(|_| STORAGE)?;
        let node: String = db
            .query_row("SELECT id FROM nodes WHERE root=?", [root.as_str()], |r| {
                r.get(0)
            })
            .map_err(|_| STORAGE)?;
        db.execute(
            "UPDATE receipts SET status='failed',result=? WHERE node=? AND status='running'",
            params![FAILED, node],
        )
        .map_err(|_| STORAGE)?;
        let client = crate::policy::client(&root)?
            .timeout(Duration::from_secs(6))
            .build()
            .map_err(|_| NETWORK)?;
        Ok(Self {
            root,
            token,
            node,
            client,
            db: Mutex::new(db),
            uploading: tokio::sync::Mutex::new(()),
            catalog: Mutex::new(None),
            draft: Mutex::new(None),
            snapshot: Mutex::new(
                json!({"jobs":[],"serverConnected":false,"collaboration":"connecting"}),
            ),
        })
    }
    async fn request(&self, path: &str, body: Option<&Value>) -> Result<Value> {
        let url = self
            .root
            .join(&format!("api/peers/{path}"))
            .map_err(|_| INVALID)?;
        if !crate::policy::allows_navigation(&self.root, url.as_str())
            || !url.path().starts_with("/api/peers/")
        {
            return Err(INVALID);
        }
        let req = if let Some(data) = body {
            self.client.post(url).json(data)
        } else {
            self.client.get(url).query(&[("deviceId", &self.node)])
        };
        let mut response = req
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|_| NETWORK)?;
        if !response.status().is_success() {
            return Err(if matches!(response.status().as_u16(), 400 | 404 | 409) {
                EXPIRED
            } else {
                NETWORK
            });
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| NETWORK)? {
            if bytes.len() + chunk.len() > 8 * 1024 * 1024 {
                return Err(INVALID);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| INVALID)
    }
    fn record(&self, job: &Value, status: &str, result: &str) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT INTO receipts(node,id,digest,status,result) VALUES(?,?,?,?,?) ON CONFLICT(node,id) DO NOTHING",
            params![self.node,text(&job["id"]),peer_digest(job),status,result]).map_err(|_|STORAGE)?
            .eq(&1).then_some(()).ok_or("该任务已处理，请等待回执")
    }
    async fn authorized(&self, job: &Value) -> Result<()> {
        let id = text(&job["id"]);
        let auth = &self.request(&format!("tasks/{id}/authority"), None).await?["authority"];
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| EXPIRED)?
            .as_millis();
        if auth["id"] != id
            || auth["revision"] != 1
            || text(&auth["payloadDigest"]) != peer_digest(job)
            || u128::from(auth["expiresAt"].as_u64().unwrap_or(0)) <= now
        {
            return Err(EXPIRED);
        }
        Ok(())
    }
    pub async fn action(self: &Arc<Self>, agent: &Shared, action: &str) -> Reply {
        let (op, args) = action.split_once('\n').ok_or(INVALID)?;
        if op == "peerSnapshot" {
            let mut data = self.snapshot.lock().unwrap().clone();
            data["conversationSync"] = self.scope(agent, None)?;
            return Ok(data.to_string());
        }
        if op == "peerSync" {
            let input = serde_json::from_str(args).map_err(|_| INVALID)?;
            let _lease = self.uploading.lock().await;
            self.scope(agent, Some(&input))?;
            return Ok(String::new());
        }
        if matches!(op, "peerDraft" | "peerCancelDraft") {
            return self.draft(agent, op, args).await;
        }
        if matches!(op, "peerRead" | "peerSessions" | "peerSend" | "peerStatus") {
            return self.bridge(agent, op, args).await;
        }
        if matches!(op, "peerShare" | "peerFiles" | "peerSave") {
            return self.files(op, args).await;
        }
        let (id, digest) = args.split_once('\n').ok_or(INVALID)?;
        if !valid_uuid(id) {
            return Err(INVALID);
        }
        let job = self.snapshot.lock().unwrap()["jobs"]
            .as_array()
            .and_then(|a| a.iter().find(|j| j["id"] == id))
            .cloned()
            .ok_or(EXPIRED)?;
        if peer_digest(&job) != digest
            || !job["cancellation"].is_null()
            || !((job["source"] == "server" && job["target"] == self.node)
                || (op == "peerCancel" && job["source"] == self.node && job["target"] == "server"))
        {
            return Err(EXPIRED);
        }
        match op {
            "peerCancel" => {
                self.request(
                    &format!("tasks/{id}/cancel"),
                    Some(&json!({"deviceId":self.node})),
                )
                .await?;
            }
            "peerReject" if job["status"] == "queued" => {
                self.record(&job, "failed", "本机用户已拒绝")?
            }
            "peerApprove" if job["status"] == "queued" => {
                if !job["targetSession"].is_null() || !job["workspace"].is_null() {
                    return Err("仅支持独立文本任务，无法访问指定工作目录或已有会话");
                }
                let (bin, home) = {
                    let a = agent.lock().unwrap();
                    (a.binary("codex")?.to_owned(), a.home.clone())
                };
                self.authorized(&job).await?;
                let dir = tempfile::tempdir().map_err(|_| STORAGE)?;
                let session =
                    Session::new("codex".into(), dir.path().to_str().ok_or(STORAGE)?.into());
                let mut cmd = cli::command(&session, &bin, &home);
                cmd.arg("--ephemeral");
                self.record(&job, "running", "")?;
                let peer = self.clone();
                tokio::spawn(async move {
                    let prompt = format!(
                        "只依据以下文本任务回答。没有工具或文件访问权限。\n{}",
                        json!({"task":job["task"],"constraints":job["constraints"],"acceptanceCriteria":job["acceptanceCriteria"]})
                    );
                    let turn = timeout(
                        Duration::from_secs(600),
                        cli::run(cmd, "codex", "", &prompt),
                    );
                    tokio::pin!(turn);
                    let (status, result) = loop {
                        tokio::select! {
                            res=&mut turn=>break match res{
                                Ok(Ok((_,t))) if t.encode_utf16().count()<=16000=>("done",t),
                                _=>("failed",FAILED.to_owned())
                            },
                            _=tokio::time::sleep(Duration::from_secs(3))=>if peer.authorized(&job).await.is_err(){break ("failed",EXPIRED.to_owned())}
                        }
                    };
                    if peer.db.lock().unwrap().execute("UPDATE receipts SET status=?,result=? WHERE node=? AND id=? AND status='running'",params![status,result,peer.node,text(&job["id"])]).is_err(){eprintln!("{STORAGE}")}
                    drop(dir);
                });
            }
            _ => return Err(EXPIRED),
        }
        Ok(String::new())
    }

    async fn poll(&self, agent: &Shared) -> Result<()> {
        let mut data = self.request("tasks", None).await?;
        let jobs = data["items"].as_array_mut().ok_or(INVALID)?;
        for j in jobs.iter_mut() {
            let id = text(&j["id"]).to_owned();
            if !valid_uuid(&id) || !j["task"].is_string() {
                return Err(INVALID);
            }
            if j["source"] == self.node && j["target"] == "server" {
                j["approvalDigest"] = json!(peer_digest(j));
                if matches!(text(&j["status"]), "done" | "failed") {
                    self.deliver(agent, j)?;
                }
                continue;
            }
            if j["source"] != "server" || j["target"] != self.node || j["status"] != "queued" {
                continue;
            }
            let digest = peer_digest(j);
            let row = self.db.lock().unwrap().query_row(
                "SELECT digest,status,result,attempts FROM receipts WHERE node=? AND id=?",
                params![self.node, id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, u32>(3)?,
                    ))
                },
            );
            let cancelled = !j["cancellation"].is_null();
            let (status, result) = match row {
                Err(rusqlite::Error::QueryReturnedNoRows) if cancelled => {
                    self.record(j, "failed", "已取消")?;
                    ("failed".into(), "已取消".into())
                }
                Err(rusqlite::Error::QueryReturnedNoRows) => {
                    j["approvalDigest"] = json!(digest);
                    continue;
                }
                Err(_) => return Err(STORAGE),
                Ok((d, _, _, _)) if d != digest => return Err(EXPIRED),
                Ok((_, s, _, _)) if s == "running" => {
                    j["status"] = json!("running");
                    j["approvalDigest"] = json!(digest);
                    continue;
                }
                Ok((_, _, _, n)) if n >= 5 => {
                    j["deliveryError"] = json!("回执多次未确认，请核对服务端任务");
                    j["approved"] = json!(true);
                    continue;
                }
                Ok((_, s, t, _)) => (s, t),
            };
            let mut body = json!({"deviceId":self.node,"status":status,"result":result});
            if cancelled {
                body = json!({"deviceId":self.node,"status":"failed","result":"已取消","cancellationConfirmed":true})
            } else if status == "done" {
                match self.authorized(j).await {
                    Ok(()) => {}
                    Err(EXPIRED) => {
                        body = json!({"deviceId":self.node,"status":"failed","result":EXPIRED})
                    }
                    Err(e) => return Err(e),
                }
            }
            self.db
                .lock()
                .unwrap()
                .execute(
                    "UPDATE receipts SET attempts=attempts+1 WHERE node=? AND id=?",
                    params![self.node, id],
                )
                .map_err(|_| STORAGE)?;
            *j = self
                .request(&format!("tasks/{id}/complete"), Some(&body))
                .await?["item"]
                .clone();
        }
        *self.snapshot.lock().unwrap() = json!({"nodeId":self.node,"serverConnected":true,"collaboration":"ready","jobs":jobs,"piConfigured":agent.lock().unwrap().codex.is_some()});
        Ok(())
    }
}
