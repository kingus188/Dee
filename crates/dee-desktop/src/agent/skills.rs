mod disk;
mod import;
mod metadata;
mod scan;
#[cfg(test)]
mod tests;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{process::Command, sync::Mutex, time::timeout};

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "无效的本机技能请求";
const DEFAULTS: [(&str, &str); 6] = [
    ("Agents", ".agents/skills"),
    ("Claude Code", ".claude/skills"),
    ("Codex", ".codex/skills"),
    ("DSH", ".dsh/skills"),
    ("Pi", ".pi/agent/skills"),
    ("OpenCode", ".config/opencode/skills"),
];
const STATE: &str = "Library/Application Support/Pi Durable Assistant/local-skills.json";
const MAX_ROOTS: usize = 64;
const HEADER: usize = 16 * 1024;
const DETAIL: usize = 1024 * 1024;
static WRITING: Mutex<()> = Mutex::const_new(());

fn id(kind: &str, path: &Path) -> String {
    format!(
        "{kind}_{:x}",
        Sha256::digest(path.as_os_str().as_encoded_bytes())
    )
}

fn valid(input: &str, prefix: &str) -> bool {
    input.strip_prefix(prefix).is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}

enum Action {
    List,
    Read(String),
    Reveal(String),
    Add(PathBuf),
    Remove(String),
    Import(PathBuf),
}

pub(super) async fn action(home: PathBuf, op: &str, input: &str) -> super::Reply {
    let guard = if matches!(op, "skillsAdd" | "skillsRemove" | "skillsImport") {
        Some(
            WRITING
                .try_lock()
                .map_err(|_| "已有本机技能操作正在进行，请稍后重试。")?,
        )
    } else {
        None
    };
    let action = match op {
        "skillsList" if input.is_empty() => Action::List,
        "skillsRead" if valid(input, "skill_") => Action::Read(input.into()),
        "skillsReveal" if valid(input, "skill_") => Action::Reveal(input.into()),
        "skillsRemove" if valid(input, "root_") => Action::Remove(input.into()),
        "skillsAdd" | "skillsImport" if input.is_empty() => {
            let Some(folder) = super::choose_workspace().await? else {
                return Ok("null".into());
            };
            if op == "skillsAdd" {
                Action::Add(folder.into())
            } else {
                Action::Import(folder.into())
            }
        }
        _ => return Err(INVALID),
    };
    let reply = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        execute(&home, action)
    })
    .await
    .map_err(|_| "本机技能操作中断")??;
    if op == "skillsReveal" {
        let mut cmd = Command::new("/usr/bin/open");
        cmd.env_clear().kill_on_drop(true).arg("-R").arg(reply);
        if !timeout(Duration::from_secs(10), cmd.output())
            .await
            .is_ok_and(|v| v.is_ok_and(|o| o.status.success()))
        {
            return Err("无法在访达中显示技能文件");
        }
        return Ok(String::new());
    }
    Ok(reply)
}

fn execute(home: &Path, action: Action) -> super::Reply {
    if !home.is_absolute() {
        return Err(INVALID);
    }
    let home = &disk::canonical(home)?;
    let mut roots = disk::load(home)?;
    match action {
        Action::List => return Ok(scan::list(home, &roots)?.snapshot().to_string()),
        Action::Read(ref key) | Action::Reveal(ref key) => {
            let catalog = scan::list(home, &roots)?;
            let (dir, mut entry) = catalog.find(key)?;
            let detail = matches!(action, Action::Read(_));
            let (content, _) = disk::skill(&dir, detail)?;
            let file = dir.join("SKILL.md");
            if !detail {
                return Ok(disk::text(&file)?.to_owned());
            }
            let mut fields = metadata::parse(&content, &dir, content.len() > HEADER);
            fields["locations"] = entry["locations"].take();
            fields["id"] = json!(key);
            fields["content"] = json!(content);
            fields["filePath"] = json!(file);
            return Ok(fields.to_string());
        }
        Action::Add(path) => {
            let selected = disk::canonical(&path)?;
            disk::directory(&selected)?;
            let defaults = DEFAULTS.map(|(_, suffix)| home.join(suffix));
            for path in roots.iter().chain(defaults.iter()) {
                let Some(meta) = disk::stat(path)? else {
                    continue;
                };
                if meta.is_symlink() && !roots.contains(path) {
                    continue;
                }
                if disk::canonical(path)? == selected {
                    return Ok(scan::list(home, &roots)?.snapshot().to_string());
                }
            }
            if roots.len() >= MAX_ROOTS {
                return Err("自定义目录已达到 64 个上限");
            }
            roots.push(selected);
        }
        Action::Remove(key) => {
            if DEFAULTS
                .iter()
                .any(|(_, suffix)| id("root", &home.join(suffix)) == key)
            {
                return Err(INVALID);
            }
            let index = roots
                .iter()
                .position(|p| id("root", p) == key)
                .ok_or("找不到自定义技能目录")?;
            roots.remove(index);
        }
        Action::Import(source) => {
            scan::list(home, &roots)?;
            let destination = import::copy(home, &source)?;
            let key = id("skill", &destination);
            let catalog = scan::list(home, &roots)?;
            if !catalog.skills.contains_key(&key) {
                return Err("技能已导入，但超出目录扫描范围");
            }
            return Ok(json!({"snapshot":catalog.snapshot(),"skillId":key}).to_string());
        }
    }
    let snapshot = scan::list(home, &roots)?.snapshot();
    disk::save(home, &roots)?;
    Ok(snapshot.to_string())
}
