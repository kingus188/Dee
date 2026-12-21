use super::super::repository::source;
use serde_json::{Value, json};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

type Check<T> = Result<T, &'static str>;
const INVALID: &str = "仓库结构、Git 配置或钩子不安全，未合并";
const FAILED: &str = "Git 无法核对本地仓库或提交对象";
const DIRTY: &str = "仓库有未提交的改动、未跟踪文件或主目录状态不安全";
const STALE: &str = "当前分支、基线或排查分支已变化，请重新核对";
const BLOCKED: &str = "仅允许合并普通源码文件，不允许敏感路径、链接或覆盖本地内容";
const UNCERTAIN: &str = "合并写入未能确认，请人工核对当前分支、索引和工作目录，勿自动重试";
const WAIT: Duration = Duration::from_secs(30);

fn command(root: &Path) -> Command {
    let mut cmd = Command::new("/usr/bin/git");
    cmd.current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-pager",
            "--no-optional-locks",
            "--no-replace-objects",
            "--literal-pathspecs",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    for opt in [
        "core.hooksPath=/dev/null",
        "core.fsmonitor=false",
        "core.commitGraph=false",
        "core.fileMode=true",
        "core.symlinks=true",
        "core.untrackedCache=false",
        "core.ignoreStat=false",
        "protocol.allow=never",
        "gc.auto=0",
        "maintenance.auto=false",
        "commit.gpgSign=false",
        "user.name=Dee",
        "user.email=dee@localhost",
    ] {
        cmd.args(["-c", opt]);
    }
    cmd
}

async fn output(mut cmd: Command) -> Check<String> {
    timeout(WAIT, async {
        let mut child = cmd.spawn().map_err(|_| FAILED)?;
        let mut bytes = Vec::new();
        const MAX: u64 = 16 * 1024 * 1024;
        child
            .stdout
            .take()
            .ok_or(FAILED)?
            .take(MAX + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| FAILED)?;
        if bytes.len() as u64 > MAX || !child.wait().await.map_err(|_| FAILED)?.success() {
            return Err(FAILED);
        }
        String::from_utf8(bytes).map_err(|_| FAILED)
    })
    .await
    .map_err(|_| FAILED)?
}

fn git(root: &Path, args: &[&str]) -> Command {
    let mut cmd = command(root);
    cmd.args(["--git-dir=.git", "--work-tree=."]).args(args);
    cmd
}

async fn line(root: &Path, args: &[&str]) -> Check<String> {
    let raw = output(git(root, args)).await?;
    let value = raw.strip_suffix('\n').ok_or(FAILED)?;
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(FAILED);
    }
    Ok(value.into())
}

fn metadata(path: &Path) -> Check<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() || (m.is_file() && m.nlink() == 1) => Ok(Some(m)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        _ => Err(INVALID),
    }
}

// Check each component before Git can follow a symlink, including absent destination parents.
fn regular(root: &Path, name: &str) -> Check<bool> {
    let mut path = root.to_owned();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        if matches!(part, "" | "." | "..") {
            return Err(INVALID);
        }
        path.push(part);
        let Some(m) = metadata(&path)? else {
            return Ok(false);
        };
        if parts.peek().is_none() {
            return if m.is_file() { Ok(true) } else { Err(INVALID) };
        }
        if !m.is_dir() {
            return Err(INVALID);
        }
    }
    Err(INVALID)
}

type ConfigStamp = (u64, u64, i64, i64);

fn config_stamp(root: &Path) -> Check<ConfigStamp> {
    let m = metadata(&root.join(".git/config"))?
        .filter(|m| m.is_file() && m.len() <= 1024 * 1024)
        .ok_or(INVALID)?;
    Ok((m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
}

async fn preflight(root: &Path) -> Check<ConfigStamp> {
    if !root.is_absolute()
        || root.parent().is_none()
        || fs::canonicalize(root).map_err(|_| INVALID)? != root
    {
        return Err(INVALID);
    }
    let dir = root.join(".git");
    if !metadata(&dir)?.is_some_and(|m| m.is_dir()) {
        return Err(INVALID);
    }
    for name in ["objects", "refs", "refs/heads"] {
        if !metadata(&dir.join(name))?.is_some_and(|m| m.is_dir()) {
            return Err(INVALID);
        }
    }
    for name in [
        "logs",
        "logs/refs",
        "logs/refs/heads",
        "objects/info",
        "objects/pack",
        "info",
        "hooks",
    ] {
        if metadata(&dir.join(name))?.is_some_and(|m| !m.is_dir()) {
            return Err(INVALID);
        }
    }
    for name in ["HEAD", "index", "config"] {
        if !regular(&dir, name)? {
            return Err(INVALID);
        }
    }
    for name in ["packed-refs", "logs/HEAD"] {
        regular(&dir, name)?;
    }
    for name in [
        "commondir",
        "config.worktree",
        "info/grafts",
        "info/attributes",
        "info/sparse-checkout",
        "shallow",
        "objects/info/alternates",
        "objects/info/http-alternates",
        "refs/replace",
        "index.lock",
        "HEAD.lock",
        "config.lock",
        "MERGE_HEAD",
        "MERGE_MSG",
        "MERGE_AUTOSTASH",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "REBASE_HEAD",
        "BISECT_START",
        "sequencer",
        "rebase-merge",
        "rebase-apply",
    ] {
        if metadata(&dir.join(name))?.is_some() {
            return Err(INVALID);
        }
    }
    if dir.join("hooks").is_dir() {
        for entry in fs::read_dir(dir.join("hooks")).map_err(|_| INVALID)? {
            let path = entry.map_err(|_| INVALID)?.path();
            let m = metadata(&path)?.ok_or(INVALID)?;
            if !m.is_file()
                || (m.permissions().mode() & 0o111 != 0
                    && path.extension().is_none_or(|x| x != "sample"))
            {
                return Err(INVALID);
            }
        }
    }
    for entry in fs::read_dir(dir.join("objects")).map_err(|_| INVALID)? {
        let path = entry.map_err(|_| INVALID)?.path();
        if !metadata(&path)?.is_some_and(|m| m.is_dir()) {
            return Err(INVALID);
        }
    }
    // Ask Git to parse only this file, outside the repository. Never expand include/includeIf.
    let stamp = config_stamp(root)?;
    let isolated = tempfile::tempdir().map_err(|_| FAILED)?;
    let mut cmd = command(isolated.path());
    cmd.args(["config", "--no-includes", "--null", "--list", "--file"])
        .arg(dir.join("config"));
    let config = output(cmd).await.map_err(|_| INVALID)?;
    for pair in config.split_terminator('\0') {
        let (name, value) = pair.split_once('\n').ok_or(INVALID)?;
        let allowed = match name {
            "core.bare" => value == "false",
            "core.repositoryformatversion" => matches!(value, "0" | "1"),
            "extensions.objectformat" => matches!(value, "sha1" | "sha256"),
            "core.filemode"
            | "core.logallrefupdates"
            | "core.ignorecase"
            | "core.precomposeunicode"
            | "core.symlinks"
            | "core.autocrlf"
            | "core.safecrlf"
            | "user.name"
            | "user.email" => true,
            k if k.starts_with("remote.") => k.ends_with(".url") || k.ends_with(".fetch"),
            k if k.starts_with("branch.") => k.ends_with(".remote") || k.ends_with(".merge"),
            _ => false,
        };
        if !allowed {
            return Err(INVALID);
        }
    }
    if config_stamp(root)? != stamp {
        return Err(INVALID);
    }
    Ok(stamp)
}

async fn clean(root: &Path) -> Check<()> {
    let tracked = output(git(root, &["ls-files", "-v", "--stage", "-z"])).await?;
    if tracked
        .split_terminator('\0')
        .any(|s| !s.starts_with("H ") || s.starts_with("H 160000 "))
        || !output(git(
            root,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=all",
            ],
        ))
        .await?
        .is_empty()
    {
        return Err(DIRTY);
    }
    Ok(())
}

async fn reviewed_tree(root: &Path, base: &str, head: &str) -> Check<String> {
    let pair = line(root, &["rev-list", "--parents", "-1", head, "--"]).await?;
    if pair != format!("{head} {base}") {
        return Err("排查提交必须且只能以基线为父提交");
    }
    let changes = output(git(
        root,
        &[
            "diff-tree",
            "-r",
            "--raw",
            "-z",
            "--no-commit-id",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            base,
            head,
            "--",
        ],
    ))
    .await?;
    if changes.is_empty() {
        return Err("排查提交没有文件变化");
    }
    let mut fields = changes.split_terminator('\0');
    while let Some(meta) = fields.next() {
        let path = fields.next().ok_or(BLOCKED)?;
        let modes: Vec<_> = meta
            .trim_start_matches(':')
            .split_ascii_whitespace()
            .collect();
        if !source(path)
            || modes.len() != 5
            || !matches!(modes[4], "A" | "M" | "D")
            || modes[..2]
                .iter()
                .any(|mode| !matches!(*mode, "000000" | "100644" | "100755"))
            || regular(root, path).map_err(|_| BLOCKED)? != (modes[0] != "000000")
        {
            return Err(BLOCKED);
        }
    }
    // A raw diff can succeed even with missing blobs. read-tree can then delete
    // old files before discovering it cannot materialize the new ones.
    output(git(
        root,
        &[
            "rev-list",
            "--objects",
            "--missing=error",
            "--no-object-names",
            head,
            "--not",
            base,
            "--",
        ],
    ))
    .await?;
    line(
        root,
        &["rev-parse", "--verify", &format!("{head}^{{tree}}")],
    )
    .await
}

async fn tip(root: &Path, name: &str) -> Check<String> {
    let dir = root.join(".git");
    if regular(&dir, name)? {
        let file = dir.join(name);
        if fs::metadata(&file).map_err(|_| INVALID)?.len() > 128
            || fs::read(file).map_err(|_| INVALID)?.starts_with(b"ref:")
        {
            return Err(INVALID);
        }
    }
    line(root, &["show-ref", "--verify", "--hash", name]).await
}

pub(super) async fn integrate(root: &Path, branch: &str, base: &str, head: &str) -> Check<Value> {
    let stamp = preflight(root).await?;
    let target = line(root, &["symbolic-ref", "--no-recurse", "HEAD"])
        .await
        .map_err(|_| STALE)?;
    let on_branch = target.strip_prefix("refs/heads/").ok_or(STALE)?;
    let from = format!("refs/heads/{branch}");
    regular(&root.join(".git"), &format!("logs/{target}"))?;
    if target == from || tip(root, &target).await? != base || tip(root, &from).await? != head {
        return Err(STALE);
    }
    clean(root).await?;
    let tree = reviewed_tree(root, base, head).await?;
    // A direct child has exactly one possible merge tree. No strategy, merge driver or editor is needed.
    let message = format!("merge: {branch}");
    let after = line(
        root,
        &["commit-tree", &tree, "-p", base, "-p", head, "-m", &message],
    )
    .await?;
    if after.len() != base.len() || !after.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(FAILED);
    }
    if config_stamp(root)? != stamp {
        return Err(INVALID);
    }
    install(root, &target, &from, base, head, &after, stamp).await?;
    if tip(root, &target).await.map_err(|_| UNCERTAIN)? != after
        || line(root, &["symbolic-ref", "--no-recurse", "HEAD"])
            .await
            .map_err(|_| UNCERTAIN)?
            != target
        || clean(root).await.is_err()
    {
        return Err(UNCERTAIN);
    }
    Ok(json!({"before":base,"after":after,"onBranch":on_branch}))
}

async fn install(
    root: &Path,
    target: &str,
    from: &str,
    base: &str,
    head: &str,
    after: &str,
    stamp: ConfigStamp,
) -> Check<()> {
    // Prepare locks both refs before touching files. EOF aborts an uncommitted ref transaction.
    let mut child = git(
        root,
        &["update-ref", "-m", "Dee: reviewed local merge", "--stdin"],
    )
    .stdin(Stdio::piped())
    .spawn()
    .map_err(|_| FAILED)?;
    let mut input = child.stdin.take().ok_or(FAILED)?;
    let mut reply = child.stdout.take().ok_or(FAILED)?;
    let plan = format!("start\nverify {from} {head}\nupdate HEAD {after} {base}\nprepare\n");
    input.write_all(plan.as_bytes()).await.map_err(|_| STALE)?;
    let mut buf = [0; b"start: ok\nprepare: ok\n".len()];
    let ready = timeout(WAIT, reply.read_exact(&mut buf)).await;
    if !matches!(ready, Ok(Ok(_))) || &buf != b"start: ok\nprepare: ok\n" {
        drop(input);
        timeout(WAIT, child.wait())
            .await
            .map_err(|_| FAILED)?
            .map_err(|_| FAILED)?;
        return Err(STALE);
    }
    let result = async {
        if config_stamp(root)? != stamp {
            return Err(INVALID);
        }
        preflight_locked(root, target).await?;
        clean(root).await?;
        if config_stamp(root)? != stamp {
            return Err(INVALID);
        }
        // Two-tree read-tree refuses local changes and untracked collisions, including ignored files.
        output(git(root, &["read-tree", "-m", "-u", base, head]))
            .await
            .map_err(|_| UNCERTAIN)?;
        Ok(())
    }
    .await;
    let finish = if result.is_ok() {
        "commit\n"
    } else {
        "abort\n"
    };
    input
        .write_all(finish.as_bytes())
        .await
        .map_err(|_| UNCERTAIN)?;
    drop(input);
    if !timeout(WAIT, child.wait())
        .await
        .map_err(|_| UNCERTAIN)?
        .map_err(|_| UNCERTAIN)?
        .success()
    {
        return Err(UNCERTAIN);
    }
    result
}

async fn preflight_locked(root: &Path, target: &str) -> Check<()> {
    if line(root, &["symbolic-ref", "--no-recurse", "HEAD"]).await? != target {
        return Err(STALE);
    }
    if metadata(&root.join(".git/MERGE_HEAD"))?.is_some() {
        return Err(INVALID);
    }
    Ok(())
}
