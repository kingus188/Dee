use super::*;
use tokio::process::Command;

pub(super) async fn choose_workspace() -> Result<Option<String>, &'static str> {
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

pub(super) async fn dispatch(shared: &Shared, action: &str) -> Reply {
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
                Ok(providers::Wire::spawn(cmd, s, None)?)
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
        return done.await.unwrap_or(Err(providers::INTERRUPTED));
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
                a.live = providers::Live::default();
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
        a.live = providers::Live::default();
    }
    Ok(String::new())
}
