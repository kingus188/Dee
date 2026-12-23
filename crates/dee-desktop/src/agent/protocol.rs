use super::{
    INVALID, Reply, STORAGE, Shared,
    approval::{Gate, unsupported},
    cli, config, knowledge, peer, store,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    sync::{Notify, oneshot},
    time::{Duration, Instant, sleep_until, timeout},
};

#[path = "acp.rs"]
mod acp;
#[path = "claude.rs"]
mod claude;
#[path = "codex.rs"]
mod codex;
#[path = "pi.rs"]
mod pi;

const FAILED: &str = "本机协议执行失败，请检查安装、登录、权限或原会话";
const MODEL: &str = "该模型或思考强度不可用";
const START: Duration = Duration::from_secs(20);
type Result<T> = std::result::Result<T, &'static str>;

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Default)]
pub(super) struct Live {
    pub gates: Vec<Gate>,
    wake: Arc<Notify>,
    pub activities: Vec<Value>,
    pub progress: Value,
    pub resume: Option<bool>,
    pub error: Option<&'static str>,
    blocks: Vec<(String, String)>,
    bytes: usize,
}

impl Live {
    pub fn answer(&mut self, input: &str) -> Reply {
        let v: Value = serde_json::from_str(input).map_err(|_| INVALID)?;
        let gate = self
            .gates
            .iter_mut()
            .find(|g| g.display["id"] == v["id"])
            .ok_or("审批已过期")?;
        let result = gate.answer(&v)?;
        self.wake.notify_one();
        Ok(result)
    }
    pub fn text(&self) -> String {
        self.blocks
            .iter()
            .map(|(_, s)| s.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
    pub fn finish(&mut self) {
        self.gates.clear();
        self.blocks.clear();
        for activity in &mut self.activities {
            if activity["status"] == "running" {
                activity["status"] = json!("failed");
            }
        }
    }
}

pub(super) struct Wire {
    pi_tools: Option<pi::Tools>,
    worker: cli::Worker,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    buffer: Vec<u8>,
    queue: VecDeque<Value>,
    seq: u64,
    shared: Option<Shared>,
    kind: String,
    cwd: String,
    config: Value,
    thread: String,
    cancel: Value,
}

fn string(v: &Value) -> Result<&str> {
    v.as_str().filter(|s| !s.is_empty()).ok_or(FAILED)
}
fn array(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

impl Wire {
    pub fn spawn(mut cmd: Command, s: &super::Session, shared: Option<Shared>) -> Result<Self> {
        config::configure(&mut cmd, s, shared.is_none());
        let pi_tools = if s.agent == "pi" && shared.is_some() {
            Some(pi::Tools::install(&mut cmd)?)
        } else {
            None
        };
        if s.agent == "codex"
            && let Some(agent) = &shared
        {
            peer::configure(&mut cmd, agent, s).map_err(|_| "无法配置协作工具")?;
        }
        let mut worker = cli::Worker(cmd.spawn().map_err(|_| "本机 Agent 启动失败")?);
        Ok(Self {
            pi_tools,
            stdin: worker.0.stdin.take().ok_or(FAILED)?,
            stdout: BufReader::new(worker.0.stdout.take().ok_or(FAILED)?),
            worker,
            buffer: vec![],
            queue: VecDeque::new(),
            seq: 0,
            kind: s.agent.clone(),
            cwd: s.workspace.clone(),
            config: s.config.clone(),
            thread: if shared.is_some() {
                s.thread.clone()
            } else {
                String::new()
            },
            shared,
            cancel: Value::Null,
        })
    }

    pub async fn models(mut self) -> Reply {
        let rows = match self.kind.as_str() {
            "codex" => self.codex_models().await?,
            "claude" => self.claude_models().await?,
            "omp" | "acp" => self.acp_models().await?,
            "pi" => self.pi_models().await?,
            _ => return Err(INVALID),
        };
        if rows.is_empty() {
            return Err(MODEL);
        }
        Ok(Value::Array(rows).to_string())
    }

    pub async fn execute(
        mut self,
        text: &str,
        id: &str,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<(String, String)> {
        let result = tokio::select! {
            biased;
            _=&mut stop=>Err(CANCELLED),
            outcome=timeout(Duration::from_secs(1800),self.turn(text,id))=>outcome.unwrap_or(Err("执行超时，请核对工作目录")),
        };
        if result.is_err() && !self.cancel.is_null() {
            let cancel = self.cancel.take();
            let _ = timeout(Duration::from_millis(250), self.write(cancel)).await;
        }
        if self.worker.stop().await.is_err() {
            return Err(INTERRUPTED);
        }
        result?;
        let agent = self.shared.as_ref().ok_or(FAILED)?.lock().unwrap();
        if self.thread.is_empty() || !agent.live.gates.is_empty() {
            return Err(FAILED);
        }
        Ok((self.thread, agent.live.text()))
    }

    async fn turn(&mut self, text: &str, id: &str) -> Result<()> {
        match self.kind.as_str() {
            "codex" => self.codex(text, id).await,
            "claude" => self.claude(text).await,
            "omp" | "acp" => self.acp(text).await,
            "pi" => self.pi(text).await,
            _ => Err(INVALID),
        }
    }

    fn live<T>(&self, f: impl FnOnce(&mut Live) -> T) -> Result<T> {
        let mut a = self.shared.as_ref().ok_or(FAILED)?.lock().unwrap();
        Ok(f(&mut a.live))
    }

    fn bind(&mut self, id: &str) -> Result<()> {
        if !store::valid_thread(&self.kind, id) || (!self.thread.is_empty() && self.thread != id) {
            return Err("原生会话标识不匹配");
        }
        if self.thread.is_empty()
            && let Some(shared) = &self.shared
        {
            let mut a = shared.lock().unwrap();
            if a.store.bind(id).is_err() {
                a.storage_failed = true;
                return Err(STORAGE);
            }
        }
        self.thread = id.into();
        Ok(())
    }

    fn text(&self, id: &str, text: &str, delta: bool) -> Result<()> {
        if id.len() > 512 || text.contains('\0') {
            return Err(FAILED);
        }
        self.live(|l| {
            let idx = l
                .blocks
                .iter()
                .position(|(k, _)| k == id)
                .unwrap_or(l.blocks.len());
            if idx >= 1024 {
                return Err(FAILED);
            }
            if idx == l.blocks.len() {
                l.blocks.push((id.into(), String::new()));
            }
            let out = &mut l.blocks[idx].1;
            if !delta {
                l.bytes -= out.len();
                out.clear();
            }
            l.bytes += text.len();
            if l.bytes > 1024 * 1024 {
                return Err("本机回复过长");
            }
            out.push_str(text);
            l.progress["lastEventAt"] = json!(now());
            Ok(())
        })?
    }

    fn activity(&self, id: &Value, title: &str, status: &str) -> Result<()> {
        let id = config::name(id).ok_or(FAILED)?;
        self.live(|l|{
            if let Some(item)=l.activities.iter_mut().find(|item|item["id"]==id){
                item["status"]=json!(status);
            }else{
                if l.activities.len()==200{l.activities.remove(0);}
                l.activities.push(json!({"id":id,"title":title.chars().take(200).collect::<String>(),"status":status}));
            }
            l.progress["lastEventAt"]=json!(now());
        })
    }

    fn ask(&self, gate: Gate) -> Result<()> {
        self.live(|l| {
            if l.gates.len() >= 16 || l.gates.iter().any(|g| g.rpc == gate.rpc) {
                return Err(FAILED);
            }
            l.gates.push(gate);
            l.progress["lastEventAt"] = json!(now());
            Ok(())
        })?
    }

    async fn write(&mut self, v: Value) -> Result<()> {
        let mut data = v.to_string();
        data.push('\n');
        self.stdin
            .write_all(data.as_bytes())
            .await
            .map_err(|_| FAILED)
    }

    async fn read(&mut self) -> Result<Value> {
        loop {
            let bytes = self.stdout.fill_buf().await.map_err(|_| FAILED)?;
            if bytes.is_empty() {
                return Err(FAILED);
            }
            let newline = bytes.iter().position(|&b| b == b'\n');
            let n = newline.unwrap_or(bytes.len());
            if self.buffer.len() + n > 4 * 1024 * 1024 {
                return Err(FAILED);
            }
            self.buffer.extend_from_slice(&bytes[..n]);
            self.stdout.consume(n + usize::from(newline.is_some()));
            if newline.is_some() {
                if self.buffer.iter().all(u8::is_ascii_whitespace) {
                    self.buffer.clear();
                    continue;
                }
                let msg: Value = serde_json::from_slice(&self.buffer).map_err(|_| FAILED)?;
                self.buffer.clear();
                if !msg.is_object() {
                    return Err(FAILED);
                }
                return Ok(msg);
            }
        }
    }

    async fn next(&mut self) -> Result<Value> {
        if let Some(v) = self.queue.pop_front() {
            return Ok(v);
        }
        loop {
            let (reply, deadline, wake) = self.live(|l| {
                let now = Instant::now();
                let reply = l
                    .gates
                    .iter()
                    .position(|g| g.response.is_some() || now >= g.expires)
                    .map(|i| {
                        let mut g = l.gates.remove(i);
                        g.response
                            .take()
                            .filter(|_| now < g.expires)
                            .unwrap_or_else(|| g.reply(false, &Value::Null))
                    });
                (reply, l.gates.first().map(|g| g.expires), l.wake.clone())
            })?;
            if let Some(reply) = reply {
                if self.kind == "pi" {
                    self.pi_reply(reply).await?;
                } else {
                    self.write(reply).await?;
                }
                continue;
            }
            let Some(deadline) = deadline else {
                return self.read().await;
            };
            tokio::select! {
                biased;
                _=wake.notified()=>{},
                _=sleep_until(deadline)=>{},
                msg=self.read()=>return msg,
            }
        }
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.seq += 1;
        let id = self.seq;
        self.write(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        timeout(START, async {
            let mut bytes = 0;
            loop {
                let v = self.read().await?;
                if v.get("method").is_none() {
                    if v["id"] != id || v.get("error").is_some() || !v["result"].is_object() {
                        return Err(FAILED);
                    }
                    return Ok(v["result"].clone());
                }
                if method == "turn/start" {
                    bytes += v.to_string().len();
                    if self.queue.len() >= 1000 || bytes > 4 * 1024 * 1024 {
                        return Err(FAILED);
                    }
                    self.queue.push_back(v);
                } else if let Some(key) = v.get("id") {
                    self.write(unsupported(key)).await?;
                }
            }
        })
        .await
        .map_err(|_| FAILED)?
    }
}

pub(super) const CANCELLED: &str = "执行已停止，请核对已产生的文件改动";
pub(super) const INTERRUPTED: &str = "无法确认进程组已停止，请核对工作目录";
