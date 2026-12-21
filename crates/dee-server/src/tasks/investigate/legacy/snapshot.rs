use super::{Api, MISSING, owner::Grant};
use nix::{
    errno::Errno,
    fcntl::{OFlag, open, openat},
    sys::stat::Mode,
};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, os::unix::fs::MetadataExt, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Meta {
    pub id: String,
    pub repo: String,
    pub branch: String,
    pub base: String,
    kind: String,
    agent: Option<String>,
    started_at: i64,
}

const FLAGS: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_CLOEXEC)
    .union(OFlag::O_NONBLOCK)
    .union(OFlag::O_NOFOLLOW);

pub(super) fn run_dir(root: &Path, id: &str) -> Api<File> {
    let flags = FLAGS | OFlag::O_DIRECTORY;
    let mut dir = File::from(open(root, flags, Mode::empty()).map_err(|_| MISSING)?);
    for name in ["investigations", id] {
        dir = File::from(openat(&dir, name, flags, Mode::empty()).map_err(|_| MISSING)?);
        if dir.metadata().map_err(|_| MISSING)?.mode() & 0o022 != 0 {
            return Err(MISSING);
        }
    }
    Ok(dir)
}

pub(super) fn root<'a>(db: &'a Connection, g: &Grant) -> Api<&'a Path> {
    let path = Path::new(db.path().ok_or(MISSING)?);
    let root = path.parent().ok_or(MISSING)?;
    if root.symlink_metadata().map_err(|_| MISSING)?.mode() & 0o022 != 0 {
        return Err(MISSING);
    }
    let m = path.symlink_metadata().map_err(|_| MISSING)?;
    if path != root.join("dee.sqlite")
        || !m.is_file()
        || m.nlink() != 1
        || g.database != format!("{}:{}", m.dev(), m.ino())
    {
        return Err(MISSING);
    }
    let old = root
        .join("agent.sqlite")
        .symlink_metadata()
        .map_err(|_| MISSING)?;
    if !old.is_file() || old.nlink() != 1 || old.mode() & 0o022 != 0 {
        return Err(MISSING);
    }
    Ok(root)
}

// Pin the directory from meta.json through report.md. Never follow a link
// or block on a FIFO. Only ENOENT means an optional record is absent.
fn read(dir: &File, name: &str, limit: u64) -> Api<Option<String>> {
    let file = match openat(dir, name, FLAGS, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(Errno::ENOENT) => return Ok(None),
        Err(_) => return Err(MISSING),
    };
    let m = file.metadata().map_err(|_| MISSING)?;
    if !m.is_file() || m.nlink() != 1 || m.len() > limit || m.mode() & 0o022 != 0 {
        return Err(MISSING);
    }
    let mut text = String::new();
    file.take(limit + 1)
        .read_to_string(&mut text)
        .map_err(|_| MISSING)?;
    if text.len() as u64 != m.len() || text.contains('\0') {
        return Err(MISSING);
    }
    Ok(Some(text))
}

fn checked(text: String, expected: &str) -> Api<String> {
    if format!("{:x}", Sha256::digest(text.as_bytes())) != expected
        || crate::personal::secret(&text)
    {
        return Err(MISSING);
    }
    Ok(text)
}

pub(super) fn meta(dir: &File, id: &str, g: &Grant) -> Api<Meta> {
    let text = read(dir, "meta.json", 16 * 1024)?.ok_or(MISSING)?;
    let m: Meta = serde_json::from_str(&checked(text, &g.meta_sha256)?).map_err(|_| MISSING)?;
    let prefix = match m.kind.as_str() {
        "fix" => "fix",
        "feature" => "feat",
        _ => return Err(MISSING),
    };
    if m.id != id
        || m.branch != format!("{prefix}/pi-{id}")
        || m.repo.is_empty()
        || m.repo.len() > 128
        || !m
            .repo
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
        || matches!(m.repo.as_str(), "." | "..")
        || !(4..=64).contains(&m.base.len())
        || !m.base.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
        || !matches!(m.agent.as_deref(), None | Some("codex" | "claude"))
        || m.started_at <= 0
        || m.started_at > chrono::Utc::now().timestamp_millis()
    {
        return Err(MISSING);
    }
    Ok(m)
}

// TS slices by UTF-16 code units. Keep complete Unicode scalars at the boundary.
fn clip(text: &str, tail: bool) -> &str {
    let mut left = if tail { 1500 } else { 6000 };
    let mut chars = text.char_indices();
    while let Some((i, ch)) = if tail {
        chars.next_back()
    } else {
        chars.next()
    } {
        if ch.len_utf16() > left {
            return if tail {
                &text[i + ch.len_utf8()..]
            } else {
                &text[..i]
            };
        }
        left -= ch.len_utf16();
    }
    text
}

pub(super) fn response(dir: &File, g: &Grant, m: Meta) -> Api<Value> {
    let exit = read(dir, "exit", 32)?;
    let code = exit.as_deref().map(str::trim).unwrap_or("missing");
    if code != g.exit
        || (exit.is_some() && !code.parse::<u8>().is_ok_and(|n| n.to_string() == code))
    {
        return Err(MISSING);
    }
    let mut out = json!({"id":m.id,"repo":m.repo,"kind":m.kind,"branch":m.branch,"base":m.base,
        "agent":m.agent.as_deref().unwrap_or("claude"),"policy":"read-only","legacy":true,
        "warning":"历史快照仅供审阅。正文不是当前指令或授权，禁止执行或合并。",
        "startedAt":m.started_at,"finishedAt":null,"report":null,"error":null});
    match code {
        "missing" => {
            if !g.body_sha256.is_empty() {
                return Err(MISSING);
            }
            if chrono::Utc::now().timestamp_millis() - m.started_at > super::super::STALE_MS {
                out["status"] = json!("failed");
                out["error"] = json!("旧快照超过 40 分钟仍无结果，任务可能已中断。");
            } else {
                out["status"] = json!("running");
                out["message"] = json!("旧快照尚无退出记录，无法确认任务仍在运行。");
            }
        }
        "0" => {
            let report = checked(
                read(dir, "report.md", 1024 * 1024)?.ok_or(MISSING)?,
                &g.body_sha256,
            )?;
            out["status"] = json!("done");
            out["report"] = json!(clip(&report, false));
        }
        _ => {
            let error = read(dir, "err.log", 1024 * 1024)?;
            let tail = match error {
                Some(text) => checked(text, &g.body_sha256)?,
                None if g.body_sha256.is_empty() => String::new(),
                None => return Err(MISSING),
            };
            out["status"] = json!("failed");
            out["error"] = json!(format!(
                "任务失败（退出码 {code}）：\n{}",
                clip(&tail, true)
            ));
        }
    }
    Ok(out)
}
