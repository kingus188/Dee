use crate::{Result, ilink::Session};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub struct Store {
    pub path: PathBuf,
    _lock: File,
}

pub fn read(dir: &Path, file: &str) -> Result<Option<String>> {
    if dir.is_symlink() || dir.join(file).is_symlink() {
        return Err("invalid binding state path");
    }
    match fs::read_to_string(dir.join(file)) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err("cannot read binding state"),
    }
}

pub fn session(dir: &Path) -> Result<Option<Session>> {
    read(dir, "session.json")?
        .map(|data| {
            let session: Session =
                serde_json::from_str(&data).map_err(|_| "invalid session file")?;
            session.validate()?;
            Ok(session)
        })
        .transpose()
}

pub fn atomic(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = NamedTempFile::new_in(dir).map_err(|_| "cannot create private state")?;
    tmp.write_all(data)
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| "cannot write state")?;
    tmp.persist(path).map_err(|_| "cannot replace state")?;
    #[cfg(unix)]
    File::open(dir)
        .and_then(|file| file.sync_all())
        .map_err(|_| "cannot sync state directory")?;
    Ok(())
}

impl Store {
    pub fn open(path: PathBuf) -> Result<Self> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .recursive(true)
            .create(&path)
            .map_err(|_| "cannot create binding directory")?;
        if path.is_symlink() {
            return Err("invalid binding directory");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                .map_err(|_| "cannot protect binding directory")?;
        }
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.join("bridge.lock"))
            .map_err(|_| "cannot open binding lock")?;
        lock.try_lock()
            .map_err(|_| "binding busy, stop wx-bot before login")?;
        Ok(Self { path, _lock: lock })
    }

    pub fn login(&self, next: &Session) -> Result<()> {
        next.validate()?;
        // A Dee binding also owns its conversation history. Never silently repoint it.
        match session(&self.path)? {
            Some(old)
                if old.ilink_user_id != next.ilink_user_id
                    || old.ilink_bot_id != next.ilink_bot_id =>
            {
                return Err("different WeChat account, use a new binding");
            }
            None if ["context_tokens.json", "cursor", "receipts.sqlite"]
                .iter()
                .any(|f| self.path.join(f).exists()) =>
            {
                return Err("orphaned WeChat state, recover session or use a new binding");
            }
            _ => (),
        }
        atomic(
            &self.path.join("session.json"),
            &serde_json::to_vec(next).map_err(|_| "cannot encode session")?,
        )?;
        match fs::remove_file(self.path.join("expired")) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err("cannot clear expired marker"),
            _ => Ok(()),
        }
    }

    pub fn expire(&self) -> Result<()> {
        atomic(
            &self.path.join("expired"),
            Utc::now().to_rfc3339().as_bytes(),
        )
    }

    pub fn cursor(&self) -> Result<String> {
        Ok(read(&self.path, "cursor")?.unwrap_or_default())
    }

    pub fn context(&self, id: &str, update: Option<&str>) -> Result<Option<String>> {
        let path = "context_tokens.json";
        let mut tokens: BTreeMap<String, String> = match read(&self.path, path)? {
            Some(data) => serde_json::from_str(&data).map_err(|_| "invalid context token file")?,
            None => BTreeMap::new(),
        };
        if let Some(token) = update.filter(|v| !v.is_empty()) {
            tokens.insert(id.to_owned(), token.to_owned());
            atomic(
                &self.path.join(path),
                &serde_json::to_vec(&tokens).map_err(|_| "cannot encode context")?,
            )?;
        }
        Ok(tokens.remove(id).filter(|v| !v.is_empty()))
    }

    // Only fingerprints and part numbers are retained, never message contents.
    pub fn receipts(&self) -> Result<Connection> {
        let db = Connection::open(self.path.join("receipts.sqlite"))
            .map_err(|_| "cannot open receipts")?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS received(id BLOB PRIMARY KEY);
          CREATE TABLE IF NOT EXISTS sent(id BLOB PRIMARY KEY, body BLOB NOT NULL, parts INTEGER NOT NULL, pending INTEGER NOT NULL);")
          .map_err(|_|"cannot initialize receipts")?;
        Ok(db)
    }
}

pub fn fingerprint(parts: &[&str]) -> Vec<u8> {
    let mut hash = Sha256::new();
    for s in parts {
        hash.update((s.len() as u64).to_be_bytes());
        hash.update(s);
    }
    hash.finalize().to_vec()
}

pub struct Delivery {
    id: Vec<u8>,
    pub parts: usize,
    pub pending: bool,
}

impl Delivery {
    pub fn load(
        db: &Connection,
        to: &str,
        event: &str,
        text: &str,
    ) -> rusqlite::Result<Option<Self>> {
        let id = fingerprint(&[to, event]);
        let body = fingerprint(&[text]);
        db.execute(
            "INSERT OR IGNORE INTO sent VALUES(?,?,0,0)",
            params![id, body],
        )?;
        db.query_row(
            "SELECT parts,pending FROM sent WHERE id=? AND body=?",
            params![id, body],
            |row| {
                Ok(Self {
                    id: id.clone(),
                    parts: row.get(0)?,
                    pending: row.get(1)?,
                })
            },
        )
        .optional()
    }

    pub fn record(&self, db: &Connection, parts: usize, pending: bool) -> rusqlite::Result<()> {
        db.execute(
            "UPDATE sent SET parts=?,pending=? WHERE id=?",
            params![parts, pending, self.id],
        )?;
        Ok(())
    }
}
