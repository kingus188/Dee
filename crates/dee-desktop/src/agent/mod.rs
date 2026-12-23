mod approval;
mod cli;
mod config;
mod files;
mod knowledge;
mod peer;
mod protocol;
mod skills;
mod snapshot;
mod store;

use crate::DesktopEvent;
use std::{
    env,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use store::{Session, Store};
use tao::event_loop::EventLoopProxy;
use tokio::{process::Command, runtime::Handle, sync::oneshot, time::timeout};
use url::{Url, form_urlencoded::Serializer};
use wry::WebViewBuilder;

type Reply = Result<String, &'static str>;
type Shared = Arc<Mutex<Agent>>;
const BUSY: &str = "本机 Agent 正忙";
const STORAGE: &str = "无法保存本机会话，请检查本机存储";
const INVALID: &str = "无效的本机请求";

pub(crate) fn mcp_stdio() -> io::Result<()> {
    peer::mcp_stdio()
}

fn valid_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 134
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn trusted(root: &Url, url: &str) -> bool {
    root.scheme() == "http"
        && root.host_str() == Some("127.0.0.1")
        && root.port_or_known_default().is_some_and(|port| port != 0)
        && root.path() == "/"
        && root.query().is_none()
        && url.split('#').next() == Some(root.as_str())
}

fn request<'a>(root: &Url, uri: &str, nonce: &str, body: &'a str) -> Option<(&'a str, &'a str)> {
    if !trusted(root, uri) || body.len() > 132_000 {
        return None;
    }
    let (token, rest) = body.split_once('\n')?;
    let (id, action) = rest.split_once('\n')?;
    (token == nonce && valid_uuid(id)).then_some((id, action))
}

fn reply(id: &str, result: Reply) -> DesktopEvent {
    let ok = result.is_ok();
    let body = result.unwrap_or_else(|error| {
        let mut encoded = Serializer::new(String::new());
        encoded.append_pair("error", error);
        encoded.finish()
    });
    let args = serde_json::json!([id, ok, body]);
    DesktopEvent::Script(format!("window.__deeReply?.(...{args})"))
}

pub fn attach<'a>(
    view: WebViewBuilder<'a>,
    root: &Url,
    runtime: Handle,
    proxy: EventLoopProxy<DesktopEvent>,
) -> io::Result<WebViewBuilder<'a>> {
    let home = dirs::home_dir().ok_or(io::ErrorKind::NotFound)?;
    let dir = dirs::data_local_dir()
        .ok_or(io::ErrorKind::NotFound)?
        .join("Dee/native-agent");
    let agent = Arc::new(Mutex::new(Agent::open(&dir, home, &env::current_exe()?)?));
    let peer = peer::Peer::start(&dir, &runtime, agent.clone())?;
    let mut random = [0; 24];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let nonce = random
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let script = knowledge::bridge(include_str!("bridge.js"))?
        .replace("__NONCE__", &nonce)
        .replace("__ROOT__", root.as_str());
    let root = root.clone();
    let navigation = root.clone();
    Ok(view
        .with_navigation_handler(move |url| trusted(&navigation, &url))
        .with_initialization_script(script)
        .with_ipc_handler(move |msg| {
            if crate::connection::handle(&proxy, &root, &msg.uri().to_string(), msg.body()) {
                return;
            }
            // Wry reports the frame URL but not isMainFrame. Only the main script has the nonce.
            let Some((id, action)) = request(&root, &msg.uri().to_string(), &nonce, msg.body())
            else {
                return;
            };
            let (agent, proxy, id, action) = (
                agent.clone(),
                proxy.clone(),
                id.to_owned(),
                action.to_owned(),
            );
            let peer = peer.clone();
            runtime.spawn(async move {
                let result = match peer {
                    Some(p) if action.starts_with("peer") => p.action(&agent, &action).await,
                    None if action == "peerSnapshot\n" => Ok("{}".into()),
                    _ => dispatch(&agent, &action).await,
                };
                let _ = proxy.send_event(reply(&id, result));
            });
        }))
}

enum Run {
    Active {
        stop: oneshot::Sender<()>,
        done: oneshot::Receiver<Reply>,
    },
    Stopping,
}

struct Agent {
    knowledge: knowledge::Selection,
    home: PathBuf,
    codex: Option<PathBuf>,
    claude: Option<PathBuf>,
    omp: Option<PathBuf>,
    acp: Option<PathBuf>,
    pi: Option<PathBuf>,
    store: Store,
    run: Option<Run>,
    live: protocol::Live,
    choosing: bool,
    storage_failed: bool,
}

impl Agent {
    fn open(dir: &Path, home: PathBuf, desktop: &Path) -> io::Result<Self> {
        let store = Store::open(dir)?;
        Ok(Self {
            knowledge: knowledge::Selection::open(dir)?,
            codex: cli::resolve("codex", desktop, &home, env::var_os("DEE_CODEX_BIN")),
            claude: cli::resolve("claude", desktop, &home, env::var_os("DEE_CLAUDE_BIN")),
            acp: cli::resolve("acp", desktop, &home, env::var_os("DEE_ACP_BIN")),
            omp: cli::resolve("omp", desktop, &home, env::var_os("DEE_OMP_BIN")),
            pi: cli::resolve("pi", desktop, &home, env::var_os("DEE_PI_BIN")),
            live: protocol::Live::default(),
            home,
            store,
            run: None,
            choosing: false,
            storage_failed: false,
        })
    }

    fn binary(&self, agent: &str) -> Result<&Path, &'static str> {
        match agent {
            "codex" => self.codex.as_deref().ok_or("未找到本机 Codex"),
            "claude" => self.claude.as_deref().ok_or("未找到本机 Claude Code"),
            "acp" => self
                .acp
                .as_deref()
                .ok_or("请通过 DEE_ACP_BIN 指定 ACP 程序"),
            "omp" => self.omp.as_deref().ok_or("未找到本机 OMP"),
            "pi" => self.pi.as_deref().ok_or("未找到本机 Pi"),
            _ => Err(INVALID),
        }
    }

    fn ready(&self) -> Result<&Path, &'static str> {
        if self.storage_failed {
            return Err(STORAGE);
        }
        let session = self.store.active();
        let dir = Path::new(&session.workspace);
        if !dir.is_dir() || dir.canonicalize().as_deref().ok() != Some(dir) {
            return Err("工作目录已失效，请从 Dee 菜单重新选择");
        }
        self.binary(&session.agent)
    }

    fn finish(&mut self, status: &str, response: Option<(String, String)>) -> Reply {
        self.run = None;
        self.live.finish();
        if self.store.finish(status, response).is_err() {
            self.storage_failed = true;
            return Err(STORAGE);
        }
        Ok(String::new())
    }

    fn send(&mut self, shared: Shared, input: &str) -> Reply {
        if self.run.is_some() || self.choosing {
            return Err(BUSY);
        }
        let (id, text) = input.split_once('\n').ok_or(INVALID)?;
        if id.len() > 128
            || !valid_id(id)
            || text.trim().is_empty()
            || text.len() > 128 * 1024
            || text.contains('\0')
        {
            return Err(INVALID);
        }
        if self.store.seen(id) {
            return Err("该请求已经提交，请核对本机会话");
        }
        let bin = self.ready()?.to_owned();
        let s = self.store.active();
        let receipt = id.starts_with("peer-result-");
        if receipt && (!matches!(s.agent.as_str(), "codex" | "claude") || !valid_uuid(&s.thread)) {
            return Err(INVALID);
        }
        let (kind, thread) = (s.agent.clone(), s.thread.clone());
        self.store.begin(id, text).map_err(|_| STORAGE)?;
        let s = self.store.active();
        self.live = protocol::Live::default();
        self.live.progress = serde_json::json!({"requestId":id,"startedAt":protocol::now()});
        let (stop, stopped) = oneshot::channel();
        let (done, wait) = oneshot::channel();
        self.run = Some(Run::Active { stop, done: wait });
        let id = id.to_owned();
        let text = text.to_owned();
        // Third-party receipts cannot inherit a user's interactive tool permissions.
        let job = if receipt {
            let cmd = cli::command(s, &bin, &self.home);
            tokio::spawn(async move {
                tokio::select! {
                    biased;
                    // A dropped noninteractive job cannot acknowledge cancellation.
                    _=stopped=>Err(protocol::INTERRUPTED),
                    res=timeout(Duration::from_secs(900),cli::run(cmd,&kind,&thread,&text))=>
                        res.ok().and_then(Result::ok).ok_or("受限续跑失败，未自动重试"),
                }
            })
        } else {
            let cmd = cli::process(&s.workspace, &bin, &self.home);
            let wire = match protocol::Wire::spawn(cmd, s, Some(shared.clone())) {
                Ok(wire) => wire,
                Err(err) => {
                    self.live.error = Some(err);
                    self.finish("failed", None)?;
                    return Err(err);
                }
            };
            tokio::spawn(async move { wire.execute(&text, &id, stopped).await })
        };
        tokio::spawn(async move {
            let outcome = job.await.unwrap_or(Err(protocol::INTERRUPTED));
            let mut a = shared.lock().unwrap();
            a.live.error = outcome.as_ref().err().copied();
            let status = match outcome {
                Ok(_) => "done",
                Err(protocol::CANCELLED) => "cancelled",
                Err(protocol::INTERRUPTED) => "interrupted",
                Err(_) => "failed",
            };
            let saved = a.finish(status, outcome.ok());
            if let Err(error) = saved {
                eprintln!("{error}");
            }
            let _ = done.send(saved.and(if status == "cancelled" {
                Ok(String::new())
            } else {
                Err(protocol::INTERRUPTED)
            }));
        });
        Ok(String::new())
    }
}
async fn choose_workspace() -> Result<Option<String>, &'static str> {
    choose_directory(false).await
}

async fn choose_directory(knowledge: bool) -> Result<Option<String>, &'static str> {
    const FAILED: &str = "无法选择本机目录";
    let mut picker = Command::new("/usr/bin/osascript");
    picker.env_clear().kill_on_drop(true).args([
        "-e",
        if knowledge {
            knowledge::PICKER
        } else {
            r#"try
return POSIX path of (choose folder with prompt "选择本机 Agent 工作目录")
on error number -128
return ""
end try"#
        },
    ]);
    let output = timeout(Duration::from_secs(120), picker.output())
        .await
        .map_err(|_| FAILED)?
        .map_err(|_| FAILED)?;
    if !output.status.success() {
        return Err(FAILED);
    }
    let raw = String::from_utf8(output.stdout).map_err(|_| FAILED)?;
    let path = raw.strip_suffix('\n').ok_or(FAILED)?;
    if path.is_empty() {
        return Ok(None);
    }
    if !Path::new(path).is_absolute() || !Path::new(path).is_dir() {
        return Err(FAILED);
    }
    let dir = fs::canonicalize(path).map_err(|_| FAILED)?;
    Ok(Some(
        dir.into_os_string().into_string().map_err(|_| FAILED)?,
    ))
}

async fn dispatch(shared: &Shared, action: &str) -> Reply {
    let (method, input) = action.split_once('\n').ok_or(INVALID)?;
    if method.starts_with("skills") {
        let home = shared.lock().unwrap().home.clone();
        return skills::action(home, method, input).await;
    }
    if input.is_empty() && matches!(method, "models" | "permissions") {
        let query = {
            let a = shared.lock().unwrap();
            let s = a.store.active();
            let cmd = cli::process(&s.workspace, a.ready()?, &a.home);
            if method == "models" {
                Ok(protocol::Wire::spawn(cmd, s, None)?)
            } else {
                Err((cmd, s.agent.clone()))
            }
        };
        return timeout(Duration::from_secs(22), async {
            match query {
                Ok(wire) => wire.models().await,
                Err((cmd, kind)) => config::permissions(cmd, &kind).await,
            }
        })
        .await
        .map_err(|_| "本机参数查询超时")?;
    }
    if method == "abort" && input.is_empty() {
        let done = {
            let mut a = shared.lock().unwrap();
            let run = a.run.as_mut().ok_or("本机没有正在运行的请求")?;
            let Run::Active { stop, done } = std::mem::replace(run, Run::Stopping) else {
                return Err("正在停止");
            };
            a.live.gates.clear();
            let _ = stop.send(());
            done
        };
        return done.await.unwrap_or(Err(protocol::INTERRUPTED));
    }
    if method == "openFile" {
        let (path, dir) = files::document(&shared.lock().unwrap(), input)?;
        return files::open(path, dir).await;
    }
    {
        let mut a = shared.lock().unwrap();
        match (method, input) {
            ("snapshot", "") => return knowledge::snapshot(&a),
            ("answerApproval", _) => return a.live.answer(input),
            _ if a.run.is_some() || a.choosing => return Err(BUSY),
            _ if a.storage_failed => return Err(STORAGE),
            ("reviewRun", _) => return a.store.review(input),
            ("send", _) if !input.starts_with("peer-result-") => {
                return a.send(shared.clone(), input);
            }
            ("newSession", "") | ("selectAgent", _) => {
                let s = a.store.active();
                let workspace = s.workspace.clone();
                if method == "newSession" {
                    let kind = s.agent.clone();
                    a.store.select(kind, workspace, true).map_err(|_| STORAGE)?;
                } else {
                    let (kind, config) = a.selection(input)?;
                    a.store
                        .select_config(kind, workspace, false, config)
                        .map_err(|_| STORAGE)?;
                }
                a.live = protocol::Live::default();
                return Ok(String::new());
            }
            ("chooseWorkspace", "") => a.choosing = true,
            ("chooseKnowledgeDirectory", "") => a.choosing = true,
            ("clearKnowledgeDirectory", "") => return a.knowledge.select(None),
            _ => return Err(INVALID),
        }
    }
    let knowledge = method == "chooseKnowledgeDirectory";
    let selected = choose_directory(knowledge).await;
    let mut a = shared.lock().unwrap();
    a.choosing = false;
    if let Some(workspace) = selected? {
        if knowledge {
            return a.knowledge.select(Some(workspace));
        }
        let kind = a.store.active().agent.clone();
        a.store
            .select(kind, workspace, false)
            .map_err(|_| STORAGE)?;
        a.live = protocol::Live::default();
    }
    Ok(String::new())
}
#[cfg(test)]
mod tests;
