use super::*;
use nix::libc::{O_NOFOLLOW_ANY, O_NONBLOCK};
use std::{
    fs::{self, Metadata},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Component,
};
use tempfile::NamedTempFile;

pub(super) const IO: &str = "无法访问本机技能文件，请检查权限";
const CHANGED: &str = "技能文件或目录已改变";
const STATE_ERROR: &str = "本机技能状态无效或无法读取，请检查 local-skills.json";
const STATE_LIMIT: usize = 64 * 1024;

pub(super) fn text(path: &Path) -> Result<&str> {
    path.to_str().ok_or("目录路径不是有效的 UTF-8")
}

pub(super) fn canonical(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(INVALID);
    }
    let dir = path.canonicalize().map_err(|_| IO)?;
    text(&dir)?;
    Ok(dir)
}

pub(super) fn stat(path: &Path) -> Result<Option<Metadata>> {
    match path.symlink_metadata() {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(IO),
    }
}

pub(super) fn directory(path: &Path) -> Result<Metadata> {
    let meta = path.symlink_metadata().map_err(|_| IO)?;
    if !meta.is_dir() || canonical(path)? != path {
        return Err("目录不能是符号链接");
    }
    Ok(meta)
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

pub(super) fn check(path: &Path, expected: &Metadata) -> Result<()> {
    if !same(&directory(path)?, expected) {
        return Err(CHANGED);
    }
    Ok(())
}

pub(super) fn create_under(home: &Path, suffix: &Path) -> Result<PathBuf> {
    let mut path = home.to_path_buf();
    for part in suffix.components() {
        let Component::Normal(name) = part else {
            return Err(INVALID);
        };
        let before = directory(&path)?;
        let next = path.join(name);
        match fs::DirBuilder::new().mode(0o700).create(&next) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(IO),
            _ => (),
        }
        check(&path, &before)?;
        directory(&next)?;
        path = next;
    }
    Ok(path)
}

pub(super) fn regular(path: &Path, before: &Metadata, max: usize, prefix: bool) -> Result<Vec<u8>> {
    if !before.is_file() {
        return Err("只允许普通文件，不能是符号链接");
    }
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW_ANY | O_NONBLOCK)
        .open(path)
        .map_err(|_| IO)?;
    let opened = file.metadata().map_err(|_| IO)?;
    if !opened.is_file() || !same(before, &opened) || opened.len() != before.len() {
        return Err(CHANGED);
    }
    if !prefix && opened.len() > max as u64 {
        return Err("技能文件大小超过上限");
    }
    let mut bytes = vec![0; opened.len().min(max as u64) as usize];
    file.read_exact(&mut bytes).map_err(|_| IO)?;
    let after = file.metadata().map_err(|_| IO)?;
    let current = path.symlink_metadata().map_err(|_| IO)?;
    if !same(&opened, &current)
        || !current.is_file()
        || opened.len() != after.len()
        || opened.modified().map_err(|_| IO)? != after.modified().map_err(|_| IO)?
    {
        return Err(CHANGED);
    }
    Ok(bytes)
}

pub(super) fn skill(dir: &Path, detail: bool) -> Result<(String, u64)> {
    let identity = directory(dir)?;
    let path = dir.join("SKILL.md");
    let meta = path.symlink_metadata().map_err(|_| IO)?;
    let bytes = regular(&path, &meta, if detail { DETAIL } else { HEADER }, !detail)?;
    check(dir, &identity)?;
    let content = match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) if meta.len() > HEADER as u64 && !detail && e.utf8_error().error_len().is_none() => {
            let end = e.utf8_error().valid_up_to();
            String::from_utf8(e.into_bytes()[..end].to_vec()).map_err(|_| IO)?
        }
        Err(_) => return Err("SKILL.md 不是有效的 UTF-8 文本"),
    };
    Ok((content, meta.len()))
}

pub(super) fn load(home: &Path) -> Result<Vec<PathBuf>> {
    let path = home.join(STATE);
    let Some(info) = stat(&path).map_err(|_| STATE_ERROR)? else {
        return Ok(vec![]);
    };
    let raw = regular(&path, &info, STATE_LIMIT, false).map_err(|_| STATE_ERROR)?;
    let data: Value = serde_json::from_slice(&raw).map_err(|_| STATE_ERROR)?;
    let items = data["roots"].as_array().ok_or(STATE_ERROR)?;
    if data["version"] != 1 || items.len() > MAX_ROOTS {
        return Err(STATE_ERROR);
    }
    let mut paths = Vec::new();
    for value in items {
        let raw = value
            .as_str()
            .filter(|s| s.starts_with('/') && !s.contains('\0'))
            .ok_or(STATE_ERROR)?;
        let mut path = PathBuf::from("/");
        for part in Path::new(raw).components() {
            match part {
                Component::Normal(name) => path.push(name),
                Component::ParentDir => {
                    path.pop();
                }
                _ => (),
            }
        }
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    Ok(paths)
}

pub(super) fn save(home: &Path, roots: &[PathBuf]) -> Result<()> {
    let mut data = json!({"version":1,"roots":roots}).to_string();
    data.push('\n');
    if data.len() > STATE_LIMIT {
        return Err("本机技能状态超过 64 KiB 上限");
    }
    let path = home.join(STATE);
    let parent = create_under(home, Path::new(STATE).parent().ok_or(INVALID)?)?;
    let identity = directory(&parent)?;
    let mut temp = NamedTempFile::new_in(&parent).map_err(|_| IO)?;
    temp.write_all(data.as_bytes())
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|_| IO)?;
    check(&parent, &identity)?;
    if stat(&path)?.is_some_and(|m| !m.is_file()) {
        return Err(STATE_ERROR);
    }
    temp.persist(path).map_err(|_| "无法保存本机技能状态")?;
    Ok(())
}
