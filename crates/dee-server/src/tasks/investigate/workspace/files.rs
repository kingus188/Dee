use super::super::repository::source;
use super::{
    Check, Error,
    git::{Git, directory, valid_oid},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

const MAX_FILE: usize = 256 * 1024;
const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_FILES: usize = 3000;
const MAX_EDITS: usize = 128;
const LIMIT: Error = Error("开发任务文件数量或大小超出限制");
const INVALID: Error = Error("仓库快照无效");
const UNSAFE: Error = Error("拒绝发布不安全的文件、链接或敏感内容");

struct Original {
    mode: &'static str,
    digest: [u8; 32],
}

pub(super) struct Snapshot {
    dir: (u64, u64),
    tracked: BTreeSet<String>,
    files: BTreeMap<String, Original>,
}

pub(super) struct Edit {
    pub path: String,
    pub mode: &'static str,
    pub data: Option<Vec<u8>>,
}

fn permitted(path: &str) -> bool {
    if !source(path) {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    !lower.split(['/', '.']).any(|p| {
        matches!(
            p,
            "env"
                | "key"
                | "keys"
                | "pem"
                | "id_rsa"
                | "id_ed25519"
                | "private-key"
                | "privatekey"
                | "api-key"
        )
    })
}

fn safe(data: &[u8]) -> bool {
    static CREDENTIAL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
        r#"(?i)-----BEGIN [^\r\n]*PRIVATE KEY-----|(?:api[_-]?key|private[_-]?key|access[_-]?key|secret|token|passwd|password)["']?\s*[:=]\s*["'][^"'\r\n]{6,}"#
    ).expect("valid credential pattern")
    });
    !data.contains(&0)
        && std::str::from_utf8(data)
            .is_ok_and(|s| !crate::personal::secret(s) && !CREDENTIAL.is_match(s))
}

pub(super) async fn extract(git: &Git, base: &str, dir: &Path) -> Check<Snapshot> {
    let mut snapshot = Snapshot {
        dir: directory(dir)?,
        tracked: BTreeSet::new(),
        files: BTreeMap::new(),
    };
    let tree = git
        .run(&["ls-tree", "-rlz", base], &[], 8 * 1024 * 1024)
        .await?;
    let mut batch = String::new();
    let mut expected = Vec::new();
    let mut total = 0;
    for entry in tree.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let Ok(line) = std::str::from_utf8(entry) else {
            continue;
        };
        let (meta, path) = line.split_once('\t').ok_or(INVALID)?;
        snapshot.tracked.insert(path.to_lowercase());
        if !permitted(path) {
            continue;
        }
        let mut fields = meta.split_ascii_whitespace();
        let mode = match fields.next() {
            Some("100644") => "100644",
            Some("100755") => "100755",
            _ => continue,
        };
        if fields.next() != Some("blob") {
            return Err(INVALID);
        }
        let oid = fields.next().filter(|s| valid_oid(s)).ok_or(INVALID)?;
        let size = fields
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or(INVALID)?;
        if size > MAX_FILE {
            continue;
        }
        total += size;
        if total > MAX_BYTES || expected.len() >= MAX_FILES {
            return Err(LIMIT);
        }
        batch.push_str(oid);
        batch.push('\n');
        expected.push((path, mode, oid, size));
    }
    let blobs = git
        .run(
            &["cat-file", "--batch"],
            batch.as_bytes(),
            total + expected.len() * 80,
        )
        .await?;
    let mut rest = blobs.as_slice();
    for (path, mode, oid, size) in expected {
        let header = format!("{oid} blob {size}\n");
        rest = rest.strip_prefix(header.as_bytes()).ok_or(INVALID)?;
        let (data, tail) = rest.split_at_checked(size).ok_or(INVALID)?;
        rest = tail.strip_prefix(b"\n").ok_or(INVALID)?;
        if !safe(data) {
            continue;
        }
        let dest = dir.join(path);
        fs::create_dir_all(dest.parent().ok_or(INVALID)?)?;
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(dest)?
            .write_all(data)?;
        snapshot.files.insert(
            path.into(),
            Original {
                mode,
                digest: Sha256::digest(data).into(),
            },
        );
    }
    if !rest.is_empty() {
        return Err(INVALID);
    }
    Ok(snapshot)
}

// Resolve entries against an open parent so swapping a directory cannot redirect the read.
fn scan(root: &Path, identity: (u64, u64)) -> Check<BTreeMap<String, Vec<u8>>> {
    use nix::{
        dir::Dir,
        fcntl::{AtFlags, OFlag, openat},
        sys::stat::{Mode, SFlag, fstatat},
    };
    use std::os::unix::fs::OpenOptionsExt;
    let flags = OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK | OFlag::O_NOFOLLOW;
    let dir = File::options()
        .read(true)
        .custom_flags((flags | OFlag::O_DIRECTORY).bits())
        .open(root)?;
    let m = dir.metadata()?;
    if (m.dev(), m.ino()) != identity {
        return Err(UNSAFE);
    }
    let mut contents = BTreeMap::new();
    let mut dirs = vec![(dir, String::new())];
    let mut remaining = MAX_BYTES;
    let mut entries = 0;
    while let Some((dir, prefix)) = dirs.pop() {
        let mut iter = Dir::from_fd(dir.try_clone()?.into()).map_err(|_| UNSAFE)?;
        for entry in iter.iter() {
            let entry = entry.map_err(|_| UNSAFE)?;
            let name = entry.file_name().to_str().map_err(|_| UNSAFE)?;
            if matches!(name, "." | "..") {
                continue;
            }
            entries += 1;
            if entries > MAX_FILES * 3 {
                return Err(LIMIT);
            }
            let path = format!("{prefix}{name}");
            let st = fstatat(&dir, name, AtFlags::AT_SYMLINK_NOFOLLOW).map_err(|_| UNSAFE)?;
            let kind = SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT;
            let is_dir = kind == SFlag::S_IFDIR;
            let allowed = if is_dir {
                permitted(&format!("{path}/x.rs"))
            } else {
                kind == SFlag::S_IFREG && permitted(&path)
            };
            if !allowed {
                return Err(UNSAFE);
            }
            let file = File::from(openat(&dir, name, flags, Mode::empty()).map_err(|_| UNSAFE)?);
            let m = file.metadata()?;
            if m.ino() != st.st_ino || m.dev() != identity.0 || m.is_dir() != is_dir {
                return Err(UNSAFE);
            }
            if is_dir {
                if dirs.len() >= 256 {
                    return Err(LIMIT);
                }
                dirs.push((file, format!("{path}/")));
                continue;
            }
            if !m.is_file() || m.nlink() != 1 {
                return Err(UNSAFE);
            }
            if m.len() > MAX_FILE as u64 || contents.len() >= MAX_FILES {
                return Err(LIMIT);
            }
            remaining = remaining.checked_sub(m.len() as usize).ok_or(LIMIT)?;
            let mut data = Vec::new();
            file.take(m.len() + 1).read_to_end(&mut data)?;
            if data.len() as u64 != m.len() {
                return Err(UNSAFE);
            }
            contents.insert(path, data);
        }
    }
    Ok(contents)
}

impl Snapshot {
    pub(super) async fn changes(&self, root: &Path) -> Check<Vec<Edit>> {
        let identity = self.dir;
        let root = root.to_owned();
        let contents = tokio::task::spawn_blocking(move || scan(&root, identity))
            .await
            .map_err(|_| UNSAFE)??;
        let mut changes = Vec::new();
        for path in self.files.keys().filter(|p| !contents.contains_key(*p)) {
            changes.push(Edit {
                path: path.clone(),
                mode: "0",
                data: None,
            });
        }
        for (path, data) in contents {
            let original = self.files.get(&path);
            if original.is_none() && self.tracked.contains(&path.to_lowercase()) {
                return Err(UNSAFE);
            }
            if original.is_some_and(|o| o.digest == <[u8; 32]>::from(Sha256::digest(&data))) {
                continue;
            }
            if !safe(&data) {
                return Err(UNSAFE);
            }
            changes.push(Edit {
                path,
                mode: original.map_or("100644", |o| o.mode),
                data: Some(data),
            });
        }
        if changes.is_empty() {
            return Err(Error("没有可发布的源码改动"));
        }
        if changes.len() > MAX_EDITS {
            return Err(LIMIT);
        }
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(changes)
    }
}
