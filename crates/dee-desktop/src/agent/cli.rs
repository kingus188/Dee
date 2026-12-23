use super::{Session, valid_uuid};
use nix::{
    errno::Errno,
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    env, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
};

pub(super) fn resolve(
    agent: &str,
    desktop: &Path,
    home: &Path,
    explicit: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let path = if let Some(binary) = explicit {
        PathBuf::from(binary)
    } else if agent == "codex" && crate::local::bundled_web(desktop).is_some() {
        desktop.with_file_name("codex")
    } else {
        // Resolve pnpm's SDK symlinks rather than depending on a Node shim in Finder's PATH.
        if agent == "codex"
            && let Some(bin) = sdk_binary(Path::new(env!("CARGO_MANIFEST_DIR")))
        {
            return Some(bin);
        }
        let path = env::var_os("PATH").unwrap_or_default();
        let mut versions: Vec<_> = fs_versions(home);
        versions.sort_by_key(|(v, _)| std::cmp::Reverse(*v));
        env::split_paths(&path)
            .chain([
                home.join(".local/bin"),
                home.join(".bun/bin"),
                home.join("Library/pnpm"),
                "/opt/homebrew/bin".into(),
                "/usr/local/bin".into(),
            ])
            .chain(versions.into_iter().map(|(_, path)| path))
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(agent))
            .find(|path| executable(path))?
    };
    (path.is_absolute() && executable(&path)).then_some(path)
}

pub(super) fn sdk_binary(manifest: &Path) -> Option<PathBuf> {
    let sdk = manifest
        .join("../../apps/server/node_modules/@openai/codex-sdk")
        .canonicalize()
        .ok()?;
    let package = sdk.with_file_name("codex").canonicalize().ok()?;
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let bin = package
        .with_file_name(format!("codex-darwin-{arch}"))
        .join(format!(
            "vendor/{}-apple-darwin/bin/codex",
            env::consts::ARCH
        ));
    executable(&bin).then_some(bin)
}

fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn fs_versions(home: &Path) -> Vec<([u32; 3], PathBuf)> {
    let Ok(entries) = home.join(".nvm/versions/node").read_dir() else {
        return vec![];
    };
    entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let version = entry.file_name();
            let mut parts = version.to_str()?.strip_prefix('v')?.split('.');
            let mut number = [0; 3];
            for n in &mut number {
                *n = parts.next()?.parse().ok()?;
            }
            parts
                .next()
                .is_none()
                .then(|| (number, entry.path().join("bin")))
        })
        .collect()
}

pub(super) fn process(workspace: &str, path: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(path);
    let mut search = path
        .parent()
        .unwrap_or(Path::new("/usr/bin"))
        .as_os_str()
        .to_owned();
    search.push(":/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin");
    cmd.current_dir(workspace)
        .env_clear()
        .env("HOME", home)
        .env("PATH", search)
        .env("LANG", "en_US.UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    cmd
}

// Isolated, non-interactive peer and summary jobs only.
pub(super) fn command(session: &Session, path: &Path, home: &Path) -> Command {
    let mut cmd = process(&session.workspace, path, home);
    if session.agent == "codex" {
        cmd.args([
            "exec",
            "--json",
            "--skip-git-repo-check",
            "--ignore-user-config",
            "--ignore-rules",
            "--sandbox",
            "read-only",
        ]);
        // Noninteractive CLI must deny escalation, including on resumed threads.
        for setting in [
            "approval_policy=\"never\"",
            "web_search=\"disabled\"",
            "features.shell_tool=false",
            "features.unified_exec=false",
            "features.hooks=false",
            "features.plugins=false",
            "features.apps=false",
            "features.view_image=false",
            "features.image_generation=false",
            "features.goals=false",
            "features.default_mode_request_user_input=false",
            "features.request_permissions_tool=false",
            "mcp_servers={}",
            "analytics.enabled=false",
            "features.multi_agent=false",
            "features.multi_agent_v2=false",
            "features.skill_mcp_dependency_install=false",
            "check_for_update_on_startup=false",
        ] {
            cmd.args(["-c", setting]);
        }
        if !session.thread.is_empty() {
            cmd.args(["resume", "--", &session.thread]);
        }
    } else {
        cmd.args([
            "--print",
            "--output-format",
            "json",
            "--tools",
            "",
            "--permission-mode",
            "dontAsk",
            "--strict-mcp-config",
            "--disable-slash-commands",
            "--setting-sources",
            "",
            "--settings",
            r#"{"disableAllHooks":true}"#,
        ]);
        if !session.thread.is_empty() {
            cmd.args(["--resume", &session.thread]);
        }
    }
    cmd
}

pub(super) struct Worker(pub Child);
impl Worker {
    pub async fn stop(&mut self) -> io::Result<()> {
        let Some(id) = self.0.id() else { return Ok(()) };
        let pid = Pid::from_raw(id as i32);
        // Darwin can return EPERM for a process group whose leader is already exiting.
        if let Err(err) = killpg(pid, Signal::SIGKILL)
            && !matches!(err, Errno::ESRCH | Errno::EPERM)
        {
            return Err(io::Error::other(err));
        }
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            self.0.wait().await?;
            loop {
                match killpg(pid, None) {
                    Err(Errno::ESRCH) => return Ok(()),
                    Ok(()) | Err(Errno::EPERM) => {
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await
                    }
                    Err(e) => return Err(io::Error::other(e)),
                }
            }
        })
        .await
        .map_err(io::Error::other)?
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(id) = self.0.id()
            && let Err(err) = killpg(Pid::from_raw(id as i32), Signal::SIGKILL)
            && err != Errno::ESRCH
        {
            eprintln!("无法停止本机 Agent 进程组：{err}");
        }
    }
}

const INVALID: io::ErrorKind = io::ErrorKind::InvalidData;

fn result(agent: &str, previous: &str, output: &str) -> io::Result<(String, String)> {
    use serde_json::Value;
    if agent == "claude" {
        let v: Value = serde_json::from_str(output)?;
        let id = v["session_id"].as_str().ok_or(INVALID)?;
        let text = v["result"].as_str().ok_or(INVALID)?;
        if v["type"] != "result"
            || v["subtype"] != "success"
            || v["is_error"] != false
            || !valid_uuid(id)
            || (!previous.is_empty() && id != previous)
            || text.trim().is_empty()
            || text.len() > 512 * 1024
            || text.contains('\0')
        {
            return Err(INVALID.into());
        }
        return Ok((id.into(), text.into()));
    }
    if agent != "codex" {
        return Err(INVALID.into());
    }
    let mut lines = output
        .lines()
        .filter(|s| !s.trim().is_empty())
        .map(serde_json::from_str::<Value>);
    let header = lines.next().ok_or(INVALID)??;
    let thread = header["thread_id"].as_str().ok_or(INVALID)?;
    if header["type"] != "thread.started"
        || !valid_uuid(thread)
        || (!previous.is_empty() && thread != previous)
    {
        return Err(INVALID.into());
    }
    let mut started = false;
    let mut done = false;
    let mut answer = None;
    for (i, line) in lines.enumerate() {
        let line = line?;
        if i >= 256 || done {
            return Err(INVALID.into());
        }
        match line["type"].as_str() {
            Some("turn.started") if !started => started = true,
            Some("item.completed") => match line["item"]["type"].as_str() {
                Some("error") if line["item"]["severity"] == "warning" => {}
                Some("error") | None => return Err(INVALID.into()),
                Some("agent_message") if started => {
                    answer = line["item"]["text"].as_str().map(str::to_owned)
                }
                Some("reasoning" | "plan" | "todo_list") if started => {}
                _ => return Err(INVALID.into()),
            },
            Some("turn.completed") if started => done = true,
            Some("item.started" | "item.updated")
                if started
                    && matches!(
                        line["item"]["type"].as_str(),
                        Some("reasoning" | "plan" | "todo_list" | "agent_message")
                    ) => {}
            _ => return Err(INVALID.into()),
        }
    }
    let answer = answer.ok_or(INVALID)?;
    if !done || answer.trim().is_empty() || answer.len() > 512 * 1024 || answer.contains('\0') {
        return Err(INVALID.into());
    }
    Ok((thread.to_owned(), answer))
}
pub(super) async fn run(
    mut cmd: Command,
    agent: &str,
    previous: &str,
    text: &str,
) -> io::Result<(String, String)> {
    let mut child = Worker(cmd.spawn()?);
    let mut stdin = child.0.stdin.take().unwrap();
    let mut stdout = child.0.stdout.take().unwrap().take(4 * 1024 * 1024);
    let mut output = String::new();
    tokio::try_join!(
        async move {
            stdin.write_all(text.as_bytes()).await?;
            stdin.shutdown().await
        },
        stdout.read_to_string(&mut output)
    )?;
    if stdout.limit() == 0 || !child.0.wait().await?.success() {
        return Err(INVALID.into());
    }
    result(agent, previous, &output)
}
