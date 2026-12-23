// Read relative to open directory descriptors so a replaced parent cannot redirect a copy.
use nix::{
    dir::Dir,
    fcntl::{AtFlags, OFlag, openat},
    sys::stat::{Mode, SFlag, fstatat},
};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};
use tempfile::TempDir;

const INVALID: io::ErrorKind = io::ErrorKind::InvalidData;
const FLAGS: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_NONBLOCK)
    .union(OFlag::O_CLOEXEC)
    .union(OFlag::O_NOFOLLOW);

pub(super) fn copy(source: &Path) -> io::Result<TempDir> {
    if !source.is_absolute() || source.parent().is_none() {
        return Err(INVALID.into());
    }
    let dir = File::options()
        .read(true)
        .custom_flags((FLAGS | OFlag::O_DIRECTORY).bits())
        .open(source)?;
    let target = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .prefix("dee-check-")
        .tempdir_in("/tmp")?;
    tree(dir, target.path(), 0, &mut 20_000, &mut (128 * 1024 * 1024))?;
    Ok(target)
}

fn tree(
    dir: File,
    dest: &Path,
    depth: usize,
    entries: &mut usize,
    bytes: &mut u64,
) -> io::Result<()> {
    if depth > 48 {
        return Err(INVALID.into());
    }
    let mut children = Dir::from_fd(dir.try_clone()?.into())?;
    for item in children.iter() {
        let item = item?;
        let name = item.file_name().to_str().map_err(|_| INVALID)?;
        if matches!(name, "." | "..") {
            continue;
        }
        *entries = entries.checked_sub(1).ok_or(INVALID)?;
        if name.starts_with('.') || name == "node_modules" {
            return Err(INVALID.into());
        }
        let stat = fstatat(&dir, name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
        let kind = SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT;
        if kind != SFlag::S_IFDIR && kind != SFlag::S_IFREG {
            return Err(INVALID.into());
        }
        let file = File::from(openat(&dir, name, FLAGS, Mode::empty())?);
        let meta = file.metadata()?;
        if meta.ino() != stat.st_ino || meta.dev() != stat.st_dev as u64 {
            return Err(INVALID.into());
        }
        let path = dest.join(name);
        if meta.is_dir() {
            fs::create_dir(&path)?;
            tree(file, &path, depth + 1, entries, bytes)?;
        } else if meta.is_file() && meta.nlink() == 1 {
            *bytes = bytes.checked_sub(meta.len()).ok_or(INVALID)?;
            let mut out = File::create_new(&path)?;
            if io::copy(&mut file.take(meta.len() + 1), &mut out)? != meta.len() {
                return Err(INVALID.into());
            }
        } else {
            return Err(INVALID.into());
        }
    }
    Ok(())
}
