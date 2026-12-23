use super::{Check, Error, files::Edit, private_dir};
use std::{
    fs,
    io::{self, ErrorKind},
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
    process::Stdio,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

const ZERO: &str = "0000000000000000000000000000000000000000";
const INVALID: Error = Error("不支持该 Git 仓库结构或对象格式");
const FAILED: Error = Error("隔离 Git 操作失败");
const CHANGED: Error = Error("仓库、配置或 HEAD 已变化，已停止发布");
const MAX_OUTPUT: usize = 128 * 1024;

fn metadata(path: &Path) -> Check<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(m) if !m.is_symlink() => Ok(Some(m)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        _ => Err(INVALID),
    }
}

pub(super) fn directory(path: &Path) -> Check<(u64, u64)> {
    let m = metadata(path)?.filter(|m| m.is_dir()).ok_or(INVALID)?;
    Ok((m.dev(), m.ino()))
}

pub(super) fn valid_oid(s: &str) -> bool {
    s.len() == ZERO.len()
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

#[derive(PartialEq)]
pub(super) struct Identity {
    root: PathBuf,
    dirs: Vec<(u64, u64)>,
    config: Option<(u64, u64, u64, i64, i64)>,
    head: String,
}

impl Identity {
    pub(super) fn read(root: &Path) -> Check<Self> {
        if !root.is_absolute()
            || root.parent().is_none()
            || root.canonicalize()? != root
            || root.as_os_str().as_encoded_bytes().contains(&b':')
        {
            return Err(INVALID);
        }
        let git = root.join(".git");
        let dirs = ["", ".git", ".git/refs", ".git/refs/heads", ".git/objects"]
            .map(|p| directory(&root.join(p)))
            .into_iter()
            .collect::<Check<Vec<_>>>()?;
        for name in [
            "commondir",
            "config.worktree",
            "config.lock",
            "HEAD.lock",
            "objects/info/alternates",
            "objects/info/http-alternates",
        ] {
            if metadata(&git.join(name))?.is_some() {
                return Err(INVALID);
            }
        }
        for entry in fs::read_dir(git.join("objects"))? {
            if !entry?.file_type()?.is_dir() {
                return Err(INVALID);
            }
        }
        let config = match metadata(&git.join("config"))? {
            None => None,
            Some(m) if m.is_file() && m.nlink() == 1 => {
                Some((m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec()))
            }
            _ => return Err(INVALID),
        };
        if metadata(&git.join("packed-refs"))?.is_some_and(|m| !m.is_file()) {
            return Err(INVALID);
        }
        let file = git.join("HEAD");
        if !metadata(&file)?.is_some_and(|m| m.is_file() && m.nlink() == 1 && m.len() <= 1024) {
            return Err(INVALID);
        }
        let head = fs::read_to_string(file)?;
        let reference = head.trim_end();
        if let Some(name) = reference.strip_prefix("ref: refs/heads/") {
            let mut path = git.join("refs/heads");
            for part in name.split('/') {
                if part.is_empty() || part.starts_with('.') || part.contains(['\\', '\n', '\r']) {
                    return Err(INVALID);
                }
                path.push(part);
                metadata(&path)?;
            }
        } else if !valid_oid(reference) {
            return Err(INVALID);
        }
        Ok(Self {
            root: root.to_owned(),
            dirs,
            config,
            head,
        })
    }

    pub(super) async fn verify(&self, root: &Path, base: &str) -> Check<Git> {
        if self.root != root || Self::read(root)? != *self {
            return Err(CHANGED);
        }
        let git = Git::open(root)?;
        if git.head().await? != base {
            return Err(CHANGED);
        }
        Ok(git)
    }
}

pub(super) fn vacant(root: &Path, branch: &str) -> Check<()> {
    let heads = root.join(".git/refs/heads");
    if metadata(&heads.join(branch.split_once('/').ok_or(INVALID)?.0))?.is_some_and(|m| !m.is_dir())
        || metadata(&heads.join(branch))?.is_some()
    {
        return Err(Error("开发分支已存在或引用路径不安全"));
    }
    Ok(())
}

pub(super) struct Git {
    view: TempDir,
    objects: PathBuf,
}

impl Git {
    pub(super) fn open(root: &Path) -> Check<Self> {
        let src = root.join(".git");
        let view = private_dir()?;
        fs::copy(src.join("HEAD"), view.path().join("HEAD"))?;
        symlink(src.join("refs"), view.path().join("refs"))?;
        if metadata(&src.join("packed-refs"))?.is_some() {
            symlink(src.join("packed-refs"), view.path().join("packed-refs"))?;
        }
        // Read base objects through the alternate, stage new objects entirely outside the repository.
        fs::create_dir(view.path().join("objects"))?;
        Ok(Self {
            view,
            objects: src.join("objects"),
        })
    }

    pub(super) async fn run(&self, args: &[&str], input: &[u8], limit: usize) -> Check<Vec<u8>> {
        let mut child = Command::new("/usr/bin/git")
            .current_dir(self.view.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &self.objects)
            .env("GIT_INDEX_FILE", self.view.path().join("index"))
            .env("GIT_AUTHOR_NAME", "Dee")
            .env("GIT_AUTHOR_EMAIL", "dee@localhost")
            .env("GIT_COMMITTER_NAME", "Dee")
            .env("GIT_COMMITTER_EMAIL", "dee@localhost")
            .args([
                "--git-dir=.",
                "--no-pager",
                "--no-optional-locks",
                "--no-replace-objects",
                "--literal-pathspecs",
                "-c",
                "core.bare=true",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "protocol.allow=never",
                "-c",
                "core.logAllRefUpdates=false",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or(FAILED)?;
        let mut stdout = child.stdout.take().ok_or(FAILED)?.take(limit as u64 + 1);
        let mut out = Vec::new();
        tokio::try_join!(
            async move { stdin.write_all(input).await },
            stdout.read_to_end(&mut out)
        )?;
        if out.len() > limit || !child.wait().await?.success() {
            return Err(FAILED);
        }
        Ok(out)
    }

    pub(super) async fn oid(&self, args: &[&str], input: &[u8]) -> Check<String> {
        let raw = self.run(args, input, 64).await?;
        let oid = std::str::from_utf8(&raw).map_err(|_| INVALID)?.trim();
        if !valid_oid(oid) {
            return Err(INVALID);
        }
        Ok(oid.to_owned())
    }

    pub(super) async fn head(&self) -> Check<String> {
        self.oid(&["rev-parse", "--verify", "HEAD^{commit}"], &[])
            .await
    }

    pub(super) async fn write_tree(&self, base: &str, changes: &[Edit]) -> Check<String> {
        self.run(&["read-tree", base], &[], 0).await?;
        let mut index = String::new();
        for edit in changes {
            let oid = match &edit.data {
                Some(data) => {
                    self.oid(&["hash-object", "-w", "--no-filters", "--stdin"], data)
                        .await?
                }
                None => ZERO.to_owned(),
            };
            index.push_str(&format!("{} {oid}\t{}\0", edit.mode, edit.path));
        }
        self.run(&["update-index", "-z", "--index-info"], index.as_bytes(), 0)
            .await?;
        self.oid(&["write-tree"], &[]).await
    }

    pub(super) async fn stat(&self, base: &str, tree: &str, changes: &[Edit]) -> Check<String> {
        // Index updates must not implicitly remove an excluded file through a file/directory conflict.
        let diff = [
            "diff-tree",
            "--no-commit-id",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "-r",
            base,
            tree,
        ];
        let names = self
            .run(
                &[&diff[..], &["--name-only", "-z"]].concat(),
                &[],
                MAX_OUTPUT,
            )
            .await?;
        let mut actual: Vec<_> = names.split(|&b| b == 0).filter(|s| !s.is_empty()).collect();
        actual.sort_unstable();
        if !actual
            .into_iter()
            .eq(changes.iter().map(|e| e.path.as_bytes()))
        {
            return Err(Error("变更超出已授权的文件范围"));
        }
        let stat = self
            .run(
                &[&diff[..], &["--stat", "--stat-width=120"]].concat(),
                &[],
                MAX_OUTPUT,
            )
            .await?;
        Ok(String::from_utf8(stat)
            .map_err(|_| FAILED)?
            .trim_end()
            .to_owned())
    }

    pub(super) fn install_objects(&self, root: &Path) -> Check<()> {
        for dir in fs::read_dir(self.view.path().join("objects"))? {
            let dir = dir?;
            let prefix = dir.file_name().into_string().map_err(|_| INVALID)?;
            if prefix == "info" || prefix == "pack" {
                continue;
            }
            if prefix.len() != 2
                || !prefix.bytes().all(|b| b.is_ascii_hexdigit())
                || !dir.file_type()?.is_dir()
            {
                return Err(INVALID);
            }
            let target = root.join(".git/objects").join(&prefix);
            if metadata(&target)?.is_none() {
                match fs::create_dir(&target) {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e.into()),
                }
            }
            directory(&target)?;
            for file in fs::read_dir(dir.path())? {
                let file = file?;
                let suffix = file.file_name().into_string().map_err(|_| INVALID)?;
                if !valid_oid(&format!("{prefix}{suffix}")) || !file.file_type()?.is_file() {
                    return Err(INVALID);
                }
                let dest = target.join(suffix);
                let mut tmp = tempfile::NamedTempFile::new_in(&target)?;
                io::copy(&mut fs::File::open(file.path())?, &mut tmp)?;
                if let Err(e) = tmp.persist_noclobber(&dest)
                    && (e.error.kind() != ErrorKind::AlreadyExists
                        || !metadata(&dest)?.is_some_and(|m| m.is_file()))
                {
                    return Err(FAILED);
                }
            }
        }
        Ok(())
    }
}
