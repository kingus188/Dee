use super::*;
use std::{
    fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    process::{Command, Stdio},
};
use tempfile::TempDir;

const FIX: &str = "fix/pi-0123456789ab";
const FEATURE: &str = "feat/pi-0123456789ab";

// Plumbing only, with fresh objects and refs under the test-owned directory.
struct Repo {
    _tmp: TempDir,
    root: PathBuf,
    base: String,
    head: String,
}

impl Repo {
    fn run(&self, args: &[&str], input: &str) -> String {
        let mut child = Command::new("/usr/bin/git")
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_NO_LAZY_FETCH", "1")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut repo = Self {
            _tmp: tmp,
            root,
            base: String::new(),
            head: String::new(),
        };
        repo.run(
            &["init", "--quiet", "--template=", "--initial-branch=main"],
            "",
        );
        let tree = repo.tree("main.rs", "100644", "old\n");
        repo.base = repo.run(&["commit-tree", &tree, "-m", "base"], "");
        repo.write(".git/refs/heads/main", &repo.base);
        repo.write("main.rs", "old\n");
        repo.run(&["read-tree", &repo.base], "");
        repo.run(&["update-index", "--refresh"], "");
        repo.change("main.rs", "100644", "new\n");
        repo
    }

    fn write(&self, name: &str, body: &str) {
        let file = self.root.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, body).unwrap();
    }

    fn tree(&self, name: &str, mode: &str, body: &str) -> String {
        let blob = self.run(&["hash-object", "-w", "--stdin"], body);
        self.run(&["mktree"], &format!("{mode} blob {blob}\t{name}\n"))
    }

    fn change(&mut self, name: &str, mode: &str, body: &str) {
        let tree = self.tree(name, mode, body);
        self.head = self.run(
            &["commit-tree", &tree, "-p", &self.base, "-m", "reviewed"],
            "",
        );
        for branch in [FIX, FEATURE] {
            self.write(&format!(".git/refs/heads/{branch}"), &self.head)
        }
    }

    async fn apply(&self) -> Result<Value, String> {
        merge(&self.root, FIX, &self.base, &self.head).await
    }
    fn unchanged(&self) {
        assert_eq!(
            fs::read_to_string(self.root.join(".git/refs/heads/main"))
                .unwrap()
                .trim(),
            self.base
        );
        assert!(!self.root.join(".git/HEAD.lock").exists());
        assert!(!self.root.join(".git/index.lock").exists());
        assert!(!self.root.join("pwned").exists());
    }
}

#[tokio::test]
async fn local_merge_matches_the_reviewed_tree_and_leaves_branch_intact() {
    let repo = Repo::new();
    let out = repo.apply().await.unwrap();
    assert_eq!(out["before"], repo.base);
    assert_eq!(out["onBranch"], "main");
    let after = out["after"].as_str().unwrap();
    assert_eq!(
        repo.run(&["rev-list", "--parents", "-1", "HEAD"], ""),
        format!("{after} {} {}", repo.base, repo.head)
    );
    assert_eq!(
        repo.run(&["rev-parse", "HEAD^{tree}"], ""),
        repo.run(&["rev-parse", &format!("{}^{{tree}}", repo.head)], "")
    );
    assert_eq!(repo.run(&["rev-parse", FIX], ""), repo.head);
    assert_eq!(
        fs::read_to_string(repo.root.join("main.rs")).unwrap(),
        "new\n"
    );
    assert!(repo.run(&["status", "--porcelain"], "").is_empty());
    assert!(repo.apply().await.is_err());
    assert_eq!(repo.run(&["rev-parse", "HEAD"], ""), after);
}

#[tokio::test]
async fn ref_lock_contention_leaves_index_and_files_untouched() {
    let repo = Repo::new();
    let lock = format!(".git/refs/heads/{FIX}.lock");
    repo.write(&lock, "busy");
    let before = fs::read(repo.root.join(".git/index")).unwrap();
    assert!(repo.apply().await.is_err());
    repo.unchanged();
    assert_eq!(fs::read_to_string(repo.root.join(&lock)).unwrap(), "busy");
    assert_eq!(
        fs::read_to_string(repo.root.join("main.rs")).unwrap(),
        "old\n"
    );
    assert_eq!(fs::read(repo.root.join(".git/index")).unwrap(), before);
    assert!(!repo.root.join(".git/refs/heads/main.lock").exists());
}

#[tokio::test]
async fn refuses_a_hardlinked_destination_and_symbolic_source_ref() {
    let repo = Repo::new();
    let alias = repo.root.join(".git/alias");
    fs::hard_link(repo.root.join("main.rs"), &alias).unwrap();
    assert!(repo.apply().await.is_err());
    assert_eq!(fs::read_to_string(&alias).unwrap(), "old\n");
    fs::remove_file(alias).unwrap();
    repo.write(
        &format!(".git/refs/heads/{FIX}"),
        &format!("ref: refs/heads/{FEATURE}\n"),
    );
    assert!(repo.apply().await.is_err());
    repo.unchanged();
}

#[tokio::test]
async fn missing_incoming_blob_does_not_remove_the_old_file() {
    let mut repo = Repo::new();
    repo.change("added.rs", "100644", "added\n");
    let blob = repo.run(&["rev-parse", "fix/pi-0123456789ab:added.rs"], "");
    fs::remove_file(
        repo.root
            .join(".git/objects")
            .join(&blob[..2])
            .join(&blob[2..]),
    )
    .unwrap();
    let index = fs::read(repo.root.join(".git/index")).unwrap();
    assert!(repo.apply().await.is_err());
    repo.unchanged();
    assert_eq!(
        fs::read_to_string(repo.root.join("main.rs")).unwrap(),
        "old\n"
    );
    assert_eq!(fs::read(repo.root.join(".git/index")).unwrap(), index);
}

#[tokio::test]
async fn feature_branch_addition_and_deletion() {
    let mut repo = Repo::new();
    repo.change("feature.rs", "100644", "added\n");
    merge(&repo.root, FEATURE, &repo.base, &repo.head)
        .await
        .unwrap();
    assert!(repo.root.join("feature.rs").is_file());
    assert!(!repo.root.join("main.rs").exists());
}

#[tokio::test]
async fn rejects_invalid_inputs_detached_tip_and_extra_parent() {
    let repo = Repo::new();
    for branch in [
        "main",
        "fix/pi-0123456789AB",
        "fix/pi-0123456789ab~1",
        "feat/pi-0123",
        "--help",
        "fix/pi-0123456789ab\n",
    ] {
        assert!(
            merge(&repo.root, branch, &repo.base, &repo.head)
                .await
                .is_err()
        )
    }
    assert!(
        merge(&repo.root, FIX, &repo.base[..12], &repo.head)
            .await
            .is_err()
    );
    assert!(
        merge(&repo.root, FIX, &repo.head, &repo.base)
            .await
            .is_err()
    );
    assert!(
        merge(&repo.root, FIX, &repo.base, &"f".repeat(40))
            .await
            .is_err()
    );
    let tree = repo.tree("main.rs", "100644", "another\n");
    let child = repo.run(&["commit-tree", &tree, "-p", &repo.head, "-m", "extra"], "");
    let two = repo.run(
        &[
            "commit-tree",
            &tree,
            "-p",
            &repo.base,
            "-p",
            &repo.head,
            "-m",
            "two",
        ],
        "",
    );
    for tip in [&child, &two] {
        repo.write(&format!(".git/refs/heads/{FIX}"), tip);
        assert!(merge(&repo.root, FIX, &repo.base, tip).await.is_err());
        repo.unchanged()
    }
    repo.write(&format!(".git/refs/heads/{FIX}"), &repo.head);
    repo.write(".git/HEAD", &repo.base);
    assert!(repo.apply().await.is_err());
    repo.unchanged()
}

#[tokio::test]
async fn dirty_index_hidden_edits_and_untracked_collisions_are_never_replaced() {
    let mut repo = Repo::new();
    repo.write("main.rs", "local\n");
    assert!(repo.apply().await.is_err());
    repo.run(&["update-index", "--assume-unchanged", "main.rs"], "");
    assert!(repo.apply().await.is_err());
    repo.run(&["update-index", "--no-assume-unchanged", "main.rs"], "");
    repo.run(&["update-index", "main.rs"], "");
    assert!(repo.apply().await.is_err());
    assert_eq!(
        fs::read_to_string(repo.root.join("main.rs")).unwrap(),
        "local\n"
    );
    repo.unchanged();
    repo.write("main.rs", "old\n");
    repo.run(&["update-index", "main.rs"], "");
    repo.write("other.rs", "mine\n");
    assert!(repo.apply().await.is_err());
    repo.write(".git/info/exclude", "other.rs\n");
    repo.change("other.rs", "100644", "collision\n");
    assert!(repo.apply().await.is_err());
    assert_eq!(
        fs::read_to_string(repo.root.join("other.rs")).unwrap(),
        "mine\n"
    );
    repo.unchanged();
}

#[tokio::test]
async fn rejects_sensitive_changes_links_and_merge_in_progress() {
    let mut repo = Repo::new();
    repo.write(".git/MERGE_HEAD", &repo.head);
    assert!(repo.apply().await.is_err());
    fs::remove_file(repo.root.join(".git/MERGE_HEAD")).unwrap();
    for (name, mode) in [
        ("secret.rs", "100644"),
        (".gitattributes", "100644"),
        ("source.rs", "120000"),
        ("main.rs", "120000"),
    ] {
        repo.change(name, mode, "target");
        assert!(repo.apply().await.is_err());
        repo.unchanged();
    }
}

#[tokio::test]
async fn rejects_executable_hooks_configuration_and_alternate_objects_without_invocation() {
    let repo = Repo::new();
    repo.write(
        ".git/hooks/reference-transaction",
        "#!/bin/sh\ntouch pwned\n",
    );
    let hook = repo.root.join(".git/hooks/reference-transaction");
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(repo.apply().await.is_err());
    repo.unchanged();
    fs::remove_file(hook).unwrap();
    let config = fs::read_to_string(repo.root.join(".git/config")).unwrap();
    for extra in [
        "[core]\nfsmonitor = touch pwned",
        "[core]\nhooksPath = other",
        "[filter \"test\"]\nsmudge = touch pwned",
        "[include]\npath = other",
        "[branch \"main\"]\nmergeOptions = --no-commit",
        "[diff]\nexternal = touch pwned",
    ] {
        repo.write(".git/config", &format!("{config}\n{extra}\n"));
        assert!(repo.apply().await.is_err(), "{extra}");
        repo.unchanged()
    }
    repo.write(".git/config", &config);
    repo.write(".git/objects/info/alternates", "other");
    assert!(repo.apply().await.is_err());
    repo.unchanged();
    fs::remove_file(repo.root.join(".git/objects/info/alternates")).unwrap();
    let config = repo.root.join(".git/config");
    fs::rename(&config, repo.root.join(".git/other")).unwrap();
    symlink("other", config).unwrap();
    assert!(repo.apply().await.is_err());
    repo.unchanged()
}
