#![cfg(unix)]

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
};

fn pg_tool(path: &Path, script: &str) {
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn verifies_both_stores_and_restores_only_to_a_new_directory() {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    fs::create_dir(&bin).unwrap();
    pg_tool(
        &bin.join("pg_dump"),
        r#"#!/bin/sh
set -eu
while [ "$1" != "--file" ]; do shift; done
printf dump > "$2"
"#,
    );
    pg_tool(
        &bin.join("pg_restore"),
        "#!/bin/sh\n[ \"$1\" = --list ] && [ -s \"$2\" ]\n",
    );
    let run = |args: &[&str], success: bool| {
        let output = Command::new(env!("CARGO_BIN_EXE_dee-backup"))
            .current_dir(root.path())
            .env_clear()
            .env("PATH", &bin)
            .env("DATABASE_URL", "postgresql://fixture")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(if success { 0 } else { 1 }),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };

    let data = root.path().join("data");
    fs::create_dir(&data).unwrap();
    Connection::open(data.join("agent.sqlite"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE sample(value TEXT); INSERT INTO sample VALUES ('retained conversation')",
        )
        .unwrap();

    let script = data.join("helper.sh");
    fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let backup = |target: &str, success| {
        run(
            &[
                "backup",
                "data",
                target,
                "--writers-stopped",
                "--revision",
                "1234567",
            ],
            success,
        );
    };
    run(
        &["backup", "data", "archive", "--revision", "1234567"],
        false,
    );
    backup("data/nested", false);
    backup("archive", true);
    run(&["verify", "archive"], true);
    backup("archive", false);
    run(&["restore-runtime", "archive", "restored"], true);
    let mode = fs::metadata(root.path().join("restored/helper.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
    let copy = Connection::open_with_flags(
        root.path().join("restored/agent.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let message: String = copy
        .query_row("SELECT value FROM sample", [], |row| row.get(0))
        .unwrap();
    assert_eq!(message, "retained conversation");
    run(&["restore-runtime", "archive", "restored"], false);

    let archive = root.path().join("archive");
    let raw = fs::read_to_string(archive.join("manifest.json")).unwrap();
    let manifest: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(manifest["revision"], "1234567");
    assert!(!raw.contains("postgresql"));
    fs::write(archive.join("business.dump"), "tampered").unwrap();
    run(&["verify", "archive"], false);
    run(&["restore-runtime", "archive", "unsafe-copy"], false);
    assert!(!root.path().join("unsafe-copy").exists());
    symlink("missing", data.join("link")).unwrap();
    backup("linked", false);
}
