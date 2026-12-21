use super::*;
use std::{
    fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    process::{Command, Stdio},
};

const BRANCH: &str = "fix/pi-123456789abc";

fn fixture_git(root: &Path, args: &[&str], input: &str) -> String {
    let mut child = Command::new("/usr/bin/git")
        .current_dir(root)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("PATH", "/usr/bin:/bin")
        .args(["-c", "core.hooksPath=/dev/null"])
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
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}

fn fixture() -> TempDir {
    let dir = private_dir().unwrap();
    let root = dir.path();
    fixture_git(root, &["init", "--template=", "--initial-branch=main"], "");
    let mut stream="commit refs/heads/main\ncommitter Fixture <fixture@example.invalid> 1 +0000\ndata 4\nbase\n".to_owned();
    for (mode, name, content) in [
        ("100755", "src/main.rs", "original"),
        ("100644", "src/old.rs", "obsolete"),
        ("100644", "secret.rs", "excluded"),
        ("100644", "noop.rs", "binary\0file"),
        ("100644", "hidden.rs", "const api_key = \"placeholder\";"),
        ("100644", "notes.txt", "not loaded"),
        ("100644", "sub.rs/hidden.txt", "not loaded either"),
        ("120000", "link.rs", "src/main.rs"),
    ] {
        stream.push_str(&format!(
            "M {mode} inline {name}\ndata {}\n{content}\n",
            content.len()
        ));
    }
    stream.push_str("\ndone\n");
    fixture_git(root, &["fast-import", "--quiet", "--done"], &stream);
    fixture_git(root, &["read-tree", "HEAD"], "");
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "local changes").unwrap();
    dir
}

#[tokio::test]
async fn publishes_exactly_one_child_preserving_index_worktree_modes_and_excluded_entries() {
    let dir = fixture();
    let root = dir.path().canonicalize().unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    let before = fixture_git(&root, &["rev-parse", "HEAD"], "");
    let hooks = root.join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("reference-transaction");
    fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let ws = prepare(&root).await.unwrap();
    assert_eq!(ws.base, before);
    let work = ws.dir.path();
    assert_eq!(
        fs::read_to_string(work.join("src/main.rs")).unwrap(),
        "original"
    );
    assert_eq!(fs::read_dir(work).unwrap().count(), 1);
    assert!(
        ws.publish(&root, BRANCH)
            .await
            .unwrap_err()
            .contains("没有")
    );
    fs::write(work.join("src/main.rs"), "changed").unwrap();
    fs::remove_file(work.join("src/old.rs")).unwrap();
    fs::write(work.join("src/new.rs"), "new").unwrap();
    let change = ws.publish(&root, BRANCH).await.unwrap();
    assert_eq!(change.base, before);
    assert!(change.stat.contains("src/main.rs"));
    let git = |args: &[&str]| fixture_git(&root, args, "");
    assert_eq!(git(&["rev-parse", BRANCH]), change.head);
    assert_eq!(
        git(&["rev-list", "--parents", "-1", BRANCH]),
        format!("{} {before}", change.head)
    );
    assert_eq!(
        git(&["cat-file", "blob", &format!("{BRANCH}:src/main.rs")]),
        "changed"
    );
    assert_eq!(
        git(&["cat-file", "blob", &format!("{BRANCH}:src/new.rs")]),
        "new"
    );
    assert!(git(&["ls-tree", BRANCH, "src/main.rs"]).starts_with("100755"));
    assert_eq!(
        git(&[
            "diff-tree",
            "-r",
            "--no-renames",
            "--name-only",
            "HEAD",
            BRANCH
        ]),
        "src/main.rs\nsrc/new.rs\nsrc/old.rs"
    );
    assert_eq!(git(&["rev-parse", "HEAD"]), before);
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read_to_string(root.join("src/main.rs")).unwrap(),
        "local changes"
    );
    assert!(!root.join("src/new.rs").exists());
    fs::write(work.join("src/new.rs"), "another").unwrap();
    assert!(ws.publish(&root, BRANCH).await.is_err());
    assert_eq!(git(&["rev-parse", BRANCH]), change.head);
}

#[tokio::test]
async fn rejects_unsafe_edits_and_stale_configuration() {
    let dir = fixture();
    let root = dir.path().canonicalize().unwrap();
    let ws = prepare(&root).await.unwrap();
    let work = ws.dir.path();
    for (name, data) in [
        ("secret.rs", "value"),
        ("link.rs", "overwritten"),
        ("sub.rs", "overwrite hidden subtree"),
        ("hidden.rs", "overwritten"),
        (".git", "fake"),
        ("binary.rs", "\0"),
        ("bad.rs", "api_key = 'placeholder'"),
    ] {
        let file = work.join(name);
        fs::write(&file, data).unwrap();
        assert!(ws.publish(&root, BRANCH).await.is_err(), "{name}");
        fs::remove_file(file).unwrap();
    }
    let unsafe_path = work.join("new.rs");
    symlink(root.join("src/main.rs"), &unsafe_path).unwrap();
    assert!(ws.publish(&root, BRANCH).await.is_err());
    fs::remove_file(&unsafe_path).unwrap();
    fs::hard_link(root.join("src/main.rs"), &unsafe_path).unwrap();
    assert!(ws.publish(&root, BRANCH).await.is_err());
    fs::remove_file(&unsafe_path).unwrap();
    fs::write(&unsafe_path, vec![b'x'; 1024 * 1024 + 1]).unwrap();
    assert!(ws.publish(&root, BRANCH).await.is_err());
    fs::write(&unsafe_path, "ok").unwrap();
    for branch in [
        "main",
        "fix/pi-123456789abc/evil",
        "feat/pi-123456789ABC",
        "fix/pi-0000",
    ] {
        assert!(ws.publish(&root, branch).await.is_err());
    }
    let other = fixture();
    assert!(
        ws.publish(&other.path().canonicalize().unwrap(), BRANCH)
            .await
            .is_err()
    );
    fs::write(root.join(".git/config"), "[invalid config").unwrap();
    assert!(ws.publish(&root, BRANCH).await.is_err());
    assert!(!root.join(".git/refs/heads/fix").exists());
}
