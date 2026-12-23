//! Only the filtered source copy is exposed to the runner. Never reuse its directory for Git.
use std::path::Path;
use tempfile::TempDir;

#[cfg(unix)]
mod files;
#[cfg(unix)]
mod git;
#[cfg(all(test, unix))]
mod tests;

pub(super) struct Workspace {
    pub dir: TempDir,
    pub base: String,
    #[cfg(unix)]
    repo: git::Identity,
    #[cfg(unix)]
    snapshot: files::Snapshot,
}

#[derive(Debug)]
pub(super) struct Change {
    pub base: String,
    pub head: String,
    pub stat: String,
}

#[cfg(not(unix))]
pub(super) async fn prepare(_: &Path) -> Result<Workspace, String> {
    Err("当前平台不支持隔离开发任务".into())
}

#[cfg(not(unix))]
impl Workspace {
    pub async fn publish(&self, _: &Path, _: &str) -> Result<Change, String> {
        Err("当前平台不支持隔离开发任务".into())
    }
}

#[cfg(unix)]
#[derive(Debug)]
struct Error(&'static str);
#[cfg(unix)]
type Check<T> = Result<T, Error>;

#[cfg(unix)]
impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self("无法安全读写隔离目录或 Git 元数据")
    }
}

#[cfg(unix)]
fn private_dir() -> Check<TempDir> {
    Ok(tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()?)
}

#[cfg(unix)]
async fn bounded<T>(work: impl Future<Output = Check<T>>) -> Result<T, String> {
    tokio::time::timeout(std::time::Duration::from_secs(90), work)
        .await
        .map_err(|_| "Git 操作超时，请核对本地分支状态")?
        .map_err(|e| e.0.to_owned())
}

#[cfg(unix)]
pub(super) async fn prepare(root: &Path) -> Result<Workspace, String> {
    bounded(async {
        let repo = git::Identity::read(root)?;
        let git = git::Git::open(root)?;
        let base = git.head().await?;
        let dir = private_dir()?;
        let snapshot = files::extract(&git, &base, dir.path()).await?;
        repo.verify(root, &base).await?;
        Ok(Workspace {
            dir,
            base,
            repo,
            snapshot,
        })
    })
    .await
}

#[cfg(unix)]
impl Workspace {
    pub async fn publish(&self, root: &Path, branch: &str) -> Result<Change, String> {
        let suffix = branch
            .strip_prefix("fix/pi-")
            .or_else(|| branch.strip_prefix("feat/pi-"));
        if !suffix.is_some_and(|s| {
            s.len() == 12
                && s.bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        }) {
            return Err("开发分支名无效".into());
        }
        bounded(async {
            let git = self.repo.verify(root, &self.base).await?;
            git::vacant(root, branch)?;
            let changes = self.snapshot.changes(self.dir.path()).await?;
            let tree = git.write_tree(&self.base, &changes).await?;
            let stat = git.stat(&self.base, &tree, &changes).await?;
            let head = git
                .oid(
                    &[
                        "commit-tree",
                        &tree,
                        "-p",
                        &self.base,
                        "-m",
                        &format!("Dee: {branch}"),
                    ],
                    &[],
                )
                .await?;
            self.repo.verify(root, &self.base).await?;
            git.install_objects(root)?;
            let target = self.repo.verify(root, &self.base).await?;
            git::vacant(root, branch)?;
            // Lock the base ref and create the new ref in one Git transaction.
            let transaction = format!(
                "verify HEAD {}\noption no-deref\ncreate refs/heads/{branch} {head}\n",
                self.base
            );
            target
                .run(&["update-ref", "--stdin"], transaction.as_bytes(), 0)
                .await
                .map_err(|_| Error("无法新建分支，请核对分支是否已存在"))?;
            Ok(Change {
                base: self.base.clone(),
                head,
                stat,
            })
        })
        .await
    }
}
