mod approval;
mod cli;
mod config;
mod files;
mod knowledge;
mod peer;
mod providers;
mod skills;
mod snapshot;
mod store;

mod actions;
mod bridge;
use actions::{choose_workspace, dispatch};
pub(crate) use bridge::{attach, trusted};

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use store::{Session, Store};
use tokio::{sync::oneshot, time::timeout};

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
    live: providers::Live,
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
            live: providers::Live::default(),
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
        self.live = providers::Live::default();
        self.live.progress = serde_json::json!({"requestId":id,"startedAt":providers::now()});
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
                    _=stopped=>Err(providers::INTERRUPTED),
                    res=timeout(Duration::from_secs(900),cli::run(cmd,&kind,&thread,&text))=>
                        res.ok().and_then(Result::ok).ok_or("受限续跑失败，未自动重试"),
                }
            })
        } else {
            let cmd = cli::process(&s.workspace, &bin, &self.home);
            let wire = match providers::Wire::spawn(cmd, s, Some(shared.clone())) {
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
            let outcome = job.await.unwrap_or(Err(providers::INTERRUPTED));
            let mut a = shared.lock().unwrap();
            a.live.error = outcome.as_ref().err().copied();
            let status = match outcome {
                Ok(_) => "done",
                Err(providers::CANCELLED) => "cancelled",
                Err(providers::INTERRUPTED) => "interrupted",
                Err(_) => "failed",
            };
            let saved = a.finish(status, outcome.ok());
            if let Err(error) = saved {
                eprintln!("{error}");
            }
            let _ = done.send(saved.and(if status == "cancelled" {
                Ok(String::new())
            } else {
                Err(providers::INTERRUPTED)
            }));
        });
        Ok(String::new())
    }
}
#[cfg(test)]
mod tests;
