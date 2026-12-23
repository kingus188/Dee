use super::{disk::IO, *};
use nix::libc::O_NOFOLLOW_ANY;
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
};
use tempfile::{Builder, TempPath};

const FILE_LIMIT: usize = 10 * DETAIL;
const TOTAL_LIMIT: u64 = 50 * DETAIL as u64;
const EXISTS: &str = "目标技能目录已存在";
const LINK: &str = "导入技能不允许符号链接";

fn valid_slug(slug: &str) -> bool {
    if slug.len() > 64 || matches!(slug, "con" | "prn" | "aux" | "nul") {
        return false;
    }
    if (slug.starts_with("com") || slug.starts_with("lpt"))
        && slug.len() == 4
        && slug.as_bytes()[3].is_ascii_digit()
    {
        return false;
    }
    slug.split('-').all(|s| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    })
}

#[derive(Default)]
struct Budget {
    entries: usize,
    bytes: u64,
}

impl Budget {
    fn tree(&mut self, src: &Path, dst: &Path, depth: usize) -> Result<()> {
        if depth > 16 {
            return Err("技能导入深度超过 16 层上限");
        }
        let source = disk::directory(src)?;
        let target = disk::directory(dst)?;
        for entry in fs::read_dir(src).map_err(|_| IO)? {
            self.entries += 1;
            if self.entries > 2000 {
                return Err("技能导入条目超过 2000 上限");
            }
            let entry = entry.map_err(|_| IO)?;
            let from = entry.path();
            let meta = from.symlink_metadata().map_err(|_| IO)?;
            if meta.is_symlink() {
                return Err(LINK);
            }
            let name = entry.file_name();
            let name = name.to_str().ok_or(INVALID)?;
            if matches!(name, ".git" | "node_modules" | ".DS_Store" | ".env")
                || name.starts_with(".env.")
            {
                continue;
            }
            disk::check(src, &source)?;
            disk::check(dst, &target)?;
            let to = dst.join(name);
            if meta.is_dir() {
                fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&to)
                    .map_err(|_| IO)?;
                self.tree(&from, &to, depth + 1)?;
            } else if meta.is_file() {
                if meta.len() > FILE_LIMIT as u64 {
                    return Err("技能单文件超过 10 MiB 上限");
                }
                self.bytes += meta.len();
                if self.bytes > TOTAL_LIMIT {
                    return Err("技能总大小超过 50 MiB 上限");
                }
                let data = disk::regular(&from, &meta, FILE_LIMIT, false)?;
                let mut output = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .custom_flags(O_NOFOLLOW_ANY)
                    .mode(0o600 | (meta.mode() & 0o111))
                    .open(to)
                    .map_err(|_| IO)?;
                output.write_all(&data).map_err(|_| IO)?;
            } else {
                return Err("技能只允许普通文件和目录");
            }
        }
        disk::check(src, &source)?;
        disk::check(dst, &target)
    }
}

pub(super) fn copy(home: &Path, selected: &Path) -> Result<PathBuf> {
    if !selected.is_absolute() || selected.is_symlink() {
        return Err(LINK);
    }
    let source = disk::canonical(selected)?;
    let identity = disk::directory(&source)?;
    let (content, _) = disk::skill(&source, true)?;
    let meta = metadata::parse(&content, &source, content.len() > HEADER);
    if meta.get("issue").is_some()
        || meta["description"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
    {
        return Err("技能元数据无效，请检查名称和描述");
    }
    let slug = meta["name"]
        .as_str()
        .filter(|s| valid_slug(s))
        .ok_or("技能名称必须为 64 字符以内的小写字母、数字和单连字符")?;
    let suffix = Path::new(DEFAULTS[0].1);
    if home.join(suffix).starts_with(&source) {
        return Err("不能将技能导入源目录内部");
    }
    let root = disk::create_under(home, suffix)?;
    let root_identity = disk::directory(&root)?;
    let destination = root.join(slug);
    if disk::stat(&destination)?.is_some() {
        return Err(EXISTS);
    }
    let stage = Builder::new()
        .prefix(".import-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&root)
        .map_err(|_| IO)?
        .keep();
    let stage_identity = disk::directory(&stage)?;
    let published = (|| {
        Budget::default().tree(&source, &stage, 0)?;
        disk::check(&source, &identity)?;
        if disk::skill(&stage, true)?.0 != content {
            return Err("导入期间 SKILL.md 已改变");
        }
        disk::check(&root, &root_identity)?;
        disk::check(&stage, &stage_identity)?;
        // On macOS tempfile uses RENAME_EXCL. A plain rename can overwrite an empty directory.
        let mut path = TempPath::try_from_path(&stage).map_err(|_| IO)?;
        path.disable_cleanup(true);
        path.persist_noclobber(&destination).map_err(|e| {
            if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                EXISTS
            } else {
                "无法安全发布技能目录"
            }
        })
    })();
    if let Err(reason) = published {
        disk::check(&root, &root_identity)?;
        disk::check(&stage, &stage_identity)?;
        fs::remove_dir_all(stage).map_err(|_| "未能清理导入暂存目录")?;
        return Err(reason);
    }
    disk::check(&destination, &stage_identity)?;
    Ok(destination)
}
