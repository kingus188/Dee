#![forbid(unsafe_code)]

use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    thread,
    time::{Duration, Instant},
};
use tokio_postgres::{Config, config::Host};
use url::Url;

type Result<T> = std::result::Result<T, &'static str>;
const USAGE: &str = "Usage: dee-backup backup DATA_DIR NEW_BACKUP --writers-stopped --revision SHA | verify BACKUP | restore-runtime BACKUP NEW_DATA_DIR";
const IO_ERROR: &str = "Cannot read or write backup files; check paths, permissions and free space";
const UNSAFE: &str =
    "Only real directories and regular files are supported; no symlinks or special files";
const INVALID: &str = "Invalid backup manifest";
const SQLITE: &str = "SQLite integrity check failed";
const BAD_URL: &str = "DATABASE_URL must be a valid PostgreSQL URL";
const DATABASES: [&str; 2] = ["agent.sqlite", "dee.sqlite"];

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    format: u32,
    revision: String,
    created_at: String,
    writers_stopped: bool,
    files: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    path: String,
    sha256: String,
}

fn valid_revision(s: &str) -> bool {
    (7..=40).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn directory(path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(UNSAFE);
    }
    let absolute = std::path::absolute(path).map_err(|_| IO_ERROR)?;
    let mut prefix = PathBuf::new();
    for part in absolute.components() {
        prefix.push(part);
        let meta = prefix.symlink_metadata().map_err(|_| IO_ERROR)?;
        // macOS exposes its standard temporary roots through system-owned aliases.
        #[cfg(target_os = "macos")]
        if (prefix == Path::new("/tmp") || prefix == Path::new("/var"))
            && prefix != absolute
            && fs::read_link(&prefix).is_ok_and(|p| p == Path::new("private").join(part))
        {
            continue;
        }
        if !meta.is_dir() {
            return Err(UNSAFE);
        }
    }
    prefix.canonicalize().map_err(|_| IO_ERROR)
}

fn new_dir(path: &Path) -> Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .map_err(|_| "Cannot create directory; destination must be new")
}

fn destination(source: &Path, path: &Path) -> Result<PathBuf> {
    let parent = path.parent().ok_or(UNSAFE)?;
    let parent = directory(if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    })?;
    let target = parent.join(path.file_name().ok_or(UNSAFE)?);
    if target.starts_with(source) {
        return Err("Destination must be outside the source directory");
    }
    #[cfg(unix)]
    {
        // Case-insensitive volumes and bind mounts can alias DATA_DIR.
        use std::os::unix::fs::MetadataExt;
        let src = source.metadata().map_err(|_| IO_ERROR)?;
        for ancestor in parent.ancestors() {
            let meta = ancestor.metadata().map_err(|_| IO_ERROR)?;
            if (meta.dev(), meta.ino()) == (src.dev(), src.ino()) {
                return Err("Destination must be outside the source directory");
            }
        }
    }
    new_dir(&target)?;
    Ok(target)
}

fn create_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|_| IO_ERROR)
}

fn regular(path: &Path) -> Result<File> {
    if !path.symlink_metadata().map_err(|_| IO_ERROR)?.is_file() {
        return Err(UNSAFE);
    }
    File::open(path).map_err(|_| IO_ERROR)
}

fn copy_file(from: &Path, to: &Path) -> Result<()> {
    let mut source = regular(from)?;
    let mut target = create_file(to)?;
    io::copy(&mut source, &mut target).map_err(|_| IO_ERROR)?;
    #[cfg(unix)]
    {
        // Preserve the owner's execute bit on runtime helpers, keeping the copy private.
        use std::os::unix::fs::PermissionsExt;
        let mode = source
            .metadata()
            .map_err(|_| IO_ERROR)?
            .permissions()
            .mode();
        if mode & 0o100 != 0 {
            target
                .set_permissions(fs::Permissions::from_mode(0o700))
                .map_err(|_| IO_ERROR)?;
        }
    }
    Ok(())
}

// Only paths enumerated from the actual tree are ever opened, never paths supplied by a manifest.
fn walk(root: &Path, copy: Option<&Path>) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let mut dirs = vec![PathBuf::new()];
    while let Some(dir) = dirs.pop() {
        let current = root.join(&dir);
        if !current.symlink_metadata().map_err(|_| IO_ERROR)?.is_dir() {
            return Err(UNSAFE);
        }
        for entry in fs::read_dir(current).map_err(|_| IO_ERROR)? {
            let entry = entry.map_err(|_| IO_ERROR)?;
            let path = dir.join(entry.file_name());
            let kind = entry.file_type().map_err(|_| IO_ERROR)?;
            if kind.is_dir() {
                if let Some(to) = copy {
                    new_dir(&to.join(&path))?;
                }
                dirs.push(path);
            } else if kind.is_file() {
                if let Some(to) = copy {
                    copy_file(&entry.path(), &to.join(&path))?;
                }
                names.push(
                    path.to_str()
                        .ok_or(UNSAFE)?
                        .replace(std::path::MAIN_SEPARATOR, "/"),
                );
            } else {
                return Err(UNSAFE);
            }
        }
    }
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    Ok(names)
}

fn checksum(path: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    io::copy(&mut regular(path)?, &mut hasher).map_err(|_| IO_ERROR)?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn integrity(runtime: &Path) -> Result<()> {
    let mut found = false;
    for name in DATABASES {
        let source = runtime.join(name);
        if !source.try_exists().map_err(|_| IO_ERROR)? {
            continue;
        }
        found = true;
        // SQLite may update SHM even in read-only mode. Never open the source in SQLite.
        let dir = tempfile::tempdir().map_err(|_| IO_ERROR)?;
        let copy = dir.path().join(name);
        copy_file(&source, &copy)?;
        if copy.metadata().map_err(|_| IO_ERROR)?.len() == 0 {
            return Err(SQLITE);
        }
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = format!("{name}{suffix}");
            let path = runtime.join(&sidecar);
            if path.try_exists().map_err(|_| IO_ERROR)? {
                copy_file(&path, &dir.path().join(sidecar))?;
            }
        }
        let db = Connection::open_with_flags(copy, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| SQLITE)?;
        let result = db
            .query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))
            .map_err(|_| SQLITE)?;
        if result != "ok" {
            return Err(SQLITE);
        }
    }
    if !found {
        return Err("Missing agent.sqlite or dee.sqlite");
    }
    Ok(())
}

fn dump_command(database_url: &str) -> Result<Command> {
    let mut url = Url::parse(database_url).map_err(|_| BAD_URL)?;
    if !matches!(url.scheme(), "postgres" | "postgresql") || url.fragment().is_some() {
        return Err(BAD_URL);
    }
    let mut cmd = Command::new("pg_dump");
    for (key, value) in url.query_pairs() {
        let name = match key.as_ref() {
            "sslmode" => "PGSSLMODE",
            "sslrootcert" => "PGSSLROOTCERT",
            "sslcert" => "PGSSLCERT",
            "sslkey" => "PGSSLKEY",
            "connect_timeout" => "PGCONNECT_TIMEOUT",
            "application_name" => "PGAPPNAME",
            _ => return Err("Unsupported DATABASE_URL option"),
        };
        cmd.env(name, value.as_ref());
    }
    // Delegate percent-decoding (including literal '+' and Unix sockets) to the PG parser.
    url.set_query(None);
    let cfg: Config = url.as_str().parse().map_err(|_| BAD_URL)?;
    match cfg.get_hosts() {
        [Host::Tcp(host)] => cmd.env("PGHOST", host),
        #[cfg(unix)]
        [Host::Unix(path)] => cmd.env("PGHOST", path),
        [] => cmd.env("PGHOST", ""),
        _ => return Err(BAD_URL),
    };
    let password =
        std::str::from_utf8(cfg.get_password().unwrap_or_default()).map_err(|_| BAD_URL)?;
    cmd.env(
        "PGPORT",
        cfg.get_ports().first().unwrap_or(&5432).to_string(),
    )
    .env("PGUSER", cfg.get_user().unwrap_or_default())
    .env("PGDATABASE", cfg.get_dbname().unwrap_or_default())
    .env("PGPASSWORD", password)
    .args(["--format=custom", "--no-owner", "--no-privileges", "--file"]);
    Ok(cmd)
}

fn run(cmd: &mut Command, message: &'static str) -> Result<()> {
    let mut child = cmd
        .env_remove("DATABASE_URL")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| message)?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(message)
                };
            }
            Ok(None) if start.elapsed() < Duration::from_secs(300) => {
                thread::sleep(Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(message);
            }
        }
    }
}

fn check_dump(path: &Path) -> Result<()> {
    run(
        Command::new("pg_restore").arg("--list").arg(path),
        "pg_restore failed; check the archive and installed PostgreSQL tools",
    )
}

fn backup(data: &Path, target: &Path, revision: &str, database_url: &str) -> Result<Manifest> {
    if !valid_revision(revision) {
        return Err("Supply the deployed Git revision with --revision");
    }
    let mut dump = dump_command(database_url)?;
    let source = directory(data)?;
    let files = walk(&source, None)?;
    if !DATABASES.iter().any(|db| files.iter().any(|f| f == db)) {
        return Err("Missing agent.sqlite or dee.sqlite");
    }
    let root = destination(&source, target)?;
    let runtime = root.join("runtime");
    new_dir(&runtime)?;
    if walk(&source, Some(&runtime))? != files {
        return Err("Runtime file list changed during backup");
    }
    integrity(&runtime)?;
    let archive = root.join("business.dump");
    create_file(&archive)?;
    run(
        dump.arg(&archive),
        "pg_dump failed; check PostgreSQL tools, database access and free space",
    )?;
    check_dump(&archive)?;
    let mut files = Vec::new();
    for path in walk(&root, None)? {
        files.push(Entry {
            sha256: checksum(&root.join(&path))?,
            path,
        });
    }
    let manifest = Manifest {
        format: 1,
        revision: revision.into(),
        created_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        writers_stopped: true,
        files,
    };
    let json = serde_json::to_vec_pretty(&manifest).map_err(|_| INVALID)?;
    let mut marker = tempfile::NamedTempFile::new_in(&root).map_err(|_| IO_ERROR)?;
    marker.write_all(&json).map_err(|_| IO_ERROR)?;
    marker
        .persist_noclobber(root.join("manifest.json"))
        .map_err(|_| IO_ERROR)?;
    Ok(manifest)
}

fn verify(root: &Path) -> Result<Manifest> {
    let mut actual = walk(root, None)?;
    let mut manifest: Manifest =
        serde_json::from_reader(BufReader::new(regular(&root.join("manifest.json"))?))
            .map_err(|_| INVALID)?;
    if manifest.format != 1
        || !manifest.writers_stopped
        || !valid_revision(&manifest.revision)
        || chrono::DateTime::parse_from_rfc3339(&manifest.created_at).is_err()
    {
        return Err(INVALID);
    }
    actual.retain(|path| path != "manifest.json");
    manifest
        .files
        .sort_by(|a, b| a.path.encode_utf16().cmp(b.path.encode_utf16()));
    if !actual
        .iter()
        .eq(manifest.files.iter().map(|entry| &entry.path))
        || !actual.iter().any(|f| f == "business.dump")
    {
        return Err("Backup file list differs from manifest or is incomplete");
    }
    for (name, entry) in actual.iter().zip(&manifest.files) {
        if checksum(&root.join(name))? != entry.sha256 {
            return Err("Backup checksum mismatch");
        }
    }
    integrity(&root.join("runtime"))?;
    check_dump(&root.join("business.dump"))?;
    Ok(manifest)
}

fn restore(root: &Path, target: &Path) -> Result<()> {
    let manifest = verify(root)?;
    let destination = destination(root, target)?;
    let files = walk(&root.join("runtime"), Some(&destination))?;
    let expected = manifest.files.iter().filter_map(|e| {
        e.path
            .strip_prefix("runtime/")
            .map(|name| (name, &e.sha256))
    });
    if files.len() != expected.clone().count() {
        return Err("Restored file list differs from manifest");
    }
    for (actual, (name, hash)) in files.iter().zip(expected) {
        if actual != name || &checksum(&destination.join(actual))? != hash {
            return Err("Restored checksum mismatch");
        }
    }
    integrity(&destination)
}

fn cli(args: &[String]) -> Result<()> {
    let result = match args {
        [action, dir] if action == "verify" => verify(&directory(Path::new(dir))?)?,
        [action, dir, target] if action == "restore-runtime" => {
            restore(&directory(Path::new(dir))?, Path::new(target))?;
            println!(
                "Runtime restored to new directory; restore PostgreSQL separately before starting Dee"
            );
            return Ok(());
        }
        [action, dir, target, flags @ ..] if action == "backup" => {
            if !flags.iter().any(|s| s == "--writers-stopped") {
                return Err("Stop all SQLite and PostgreSQL writers, then pass --writers-stopped");
            }
            let revision = match flags {
                [a, b, v] if a == "--writers-stopped" && b == "--revision" => v,
                [a, v, b] if b == "--writers-stopped" && a == "--revision" => v,
                _ => return Err(USAGE),
            };
            let url = env::var("DATABASE_URL")
                .ok()
                .filter(|s| !s.is_empty())
                .ok_or("DATABASE_URL is required")?;
            backup(Path::new(dir), Path::new(target), revision, &url)?
        }
        _ => return Err(USAGE),
    };
    println!(
        "{}",
        serde_json::json!({"revision":result.revision,"files":result.files.len()})
    );
    Ok(())
}

fn main() -> ExitCode {
    let args = env::args_os()
        .skip(1)
        .map(|v| v.into_string().map_err(|_| USAGE))
        .collect::<Result<Vec<_>>>();
    match args.and_then(|args| cli(&args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safeguards_and_connection_options() {
        assert!(valid_revision("abcdef0"));
        assert!(!valid_revision("ABCDEF0"));
        assert!(!valid_revision(&"0".repeat(41)));
        let args = ["backup", "input", "output", "--revision", "1234567"].map(String::from);
        assert!(cli(&args).unwrap_err().contains("--writers-stopped"));
        assert!(dump_command("file:///not-postgres").is_err());
        assert!(dump_command("postgres://fixture/db?options=invalid").is_err());
        let command = dump_command(
            "postgresql://a%2Bb@fixture:5401/a%20b?sslmode=verify-full&connect_timeout=2",
        )
        .unwrap();
        let env = |name: &str| {
            command
                .get_envs()
                .find(|(k, _)| *k == name)
                .and_then(|(_, v)| v?.to_str())
        };
        assert_eq!(env("PGDATABASE"), Some("a b"));
        assert_eq!(env("PGUSER"), Some("a+b"));
        assert_eq!(env("PGSSLMODE"), Some("verify-full"));
        assert_eq!(env("PGPORT"), Some("5401"));
        assert!(
            command
                .get_args()
                .all(|v| !v.to_string_lossy().contains("fixture"))
        );
    }

    #[test]
    fn wal_is_copied_and_both_databases_are_checked_without_mutation() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("runtime");
        let snapshot = root.path().join("snapshot");
        new_dir(&source).unwrap();
        new_dir(&snapshot).unwrap();
        assert!(integrity(&source).is_err());
        let db = Connection::open(source.join("dee.sqlite")).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE fixture(n); INSERT INTO fixture VALUES (42)",
        )
        .unwrap();
        walk(&source, Some(&snapshot)).unwrap();
        drop(db);
        let hashes = || {
            walk(&snapshot, None)
                .unwrap()
                .into_iter()
                .map(|p| checksum(&snapshot.join(p)).unwrap())
                .collect::<Vec<_>>()
        };
        let before = hashes();
        assert!(snapshot.join("dee.sqlite-wal").exists());
        integrity(&snapshot).unwrap();
        assert_eq!(before, hashes());
        let legacy = snapshot.join("agent.sqlite");
        fs::write(&legacy, "not a database").unwrap();
        assert_eq!(integrity(&snapshot), Err(SQLITE));
        fs::remove_file(&legacy).unwrap();
        Connection::open(&legacy)
            .unwrap()
            .execute_batch("CREATE TABLE old(n)")
            .unwrap();
        integrity(&snapshot).unwrap();
        let db = Connection::open(snapshot.join("dee.sqlite")).unwrap();
        assert_eq!(
            db.query_row("SELECT n FROM fixture", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            42
        );
    }

    #[test]
    fn refuses_existing_or_nested_targets_and_untrusted_manifest_paths() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("data");
        let target = root.path().join("target");
        new_dir(&source).unwrap();
        let source = directory(&source).unwrap();
        assert!(destination(&source, &source.join("nested")).is_err());
        destination(&source, &target).unwrap();
        assert!(destination(&source, &target).is_err());
        assert!(destination(&source, &target.join("../data/other")).is_err());
        fs::write(source.join("business.dump"), "archive").unwrap();
        let entry = serde_json::json!({"path":"business.dump","sha256":"invalid"});
        for entries in [
            serde_json::json!([entry, entry]),
            serde_json::json!([{"path":"../target","sha256":"abc"}]),
            serde_json::json!([entry]),
        ] {
            let manifest = serde_json::json!({"format":1,"writersStopped":true,"revision":"1234567","createdAt":"2026-01-01T00:00:00Z","files":entries});
            fs::write(source.join("manifest.json"), manifest.to_string()).unwrap();
            assert!(verify(&source).is_err());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&source, target.join("alias")).unwrap();
            assert!(directory(&target.join("alias")).is_err());
            assert!(destination(&source, &target.join("alias/child")).is_err());
            symlink(&target, source.join("link")).unwrap();
            assert_eq!(walk(&source, None), Err(UNSAFE));
        }
    }
}
