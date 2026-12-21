use super::*;
use std::{collections::HashMap, fs};

#[derive(Default)]
pub(super) struct Catalog {
    roots: Vec<Value>,
    pub(super) skills: HashMap<String, (PathBuf, Value)>,
    warnings: Vec<String>,
    entries: usize,
}

const ENTRIES: usize = 10_000;
const DEPTH: usize = 4;

impl Catalog {
    pub(super) fn snapshot(self) -> Value {
        let mut skills: Vec<_> = self.skills.into_values().map(|(_, entry)| entry).collect();
        skills.sort_by_cached_key(|v| {
            (
                v["name"].as_str().unwrap_or_default().to_lowercase(),
                v["id"].as_str().unwrap_or_default().to_owned(),
            )
        });
        json!({"roots":self.roots,"skills":skills,"warnings":self.warnings})
    }

    pub(super) fn find(mut self, key: &str) -> Result<(PathBuf, Value)> {
        self.skills.remove(key).ok_or("本机技能不存在或已移除")
    }

    fn visit(&mut self, path: &Path, root: &Value, depth: usize) -> Result<()> {
        if self.entries > ENTRIES {
            return Ok(());
        }
        let Some(meta) = disk::stat(path)? else {
            return Ok(());
        };
        if !meta.is_symlink() && !meta.is_dir() {
            return Ok(());
        }
        let real = disk::canonical(path)?;
        if let Some(marker) = disk::stat(&real.join("SKILL.md"))? {
            if !marker.is_file() {
                self.warnings.push(format!(
                    "SKILL.md 必须是普通文件，不能是符号链接：{}",
                    path.display()
                ));
                return Ok(());
            }
            let key = id("skill", &real);
            let (_, entry) = self.skills.entry(key.clone()).or_insert_with(|| {
                let mut entry = match disk::skill(&real, false) {
                    Ok((header, size)) => {
                        let mut fields = metadata::parse(&header, &real, size > HEADER as u64);
                        if size > DETAIL as u64 {
                            let issue = fields["issue"]
                                .as_str()
                                .map(|s| format!("{s}; "))
                                .unwrap_or_default();
                            fields["issue"] =
                                json!(format!("{issue}SKILL.md exceeds 1 MiB detail size limit"));
                        }
                        fields
                    }
                    Err(err) => {
                        json!({"name":metadata::fallback(&real),"description":"","issue":err})
                    }
                };
                if let Some(issue) = entry["issue"].as_str() {
                    self.warnings.push(format!("{}: {issue}", path.display()));
                }
                entry["id"] = json!(key);
                entry["locations"] = json!([]);
                (real, entry)
            });
            entry["locations"]
                .as_array_mut()
                .ok_or(INVALID)?
                .push(json!({"rootId":root["id"],"label":root["label"],"path":path}));
            return Ok(());
        }
        if meta.is_symlink() {
            self.warnings.push(format!(
                "已跳过没有普通 SKILL.md 的符号链接：{}",
                path.display()
            ));
            return Ok(());
        }
        let identity = disk::directory(&real)?;
        for child in fs::read_dir(path).map_err(|_| disk::IO)? {
            self.entries += 1;
            if self.entries > ENTRIES {
                self.warnings
                    .push("扫描条目达到 10000 上限，仅显示部分结果".into());
                break;
            }
            let entry = child.map_err(|_| disk::IO)?;
            let name = entry.file_name();
            if name.as_encoded_bytes().starts_with(b".") || name == "node_modules" {
                continue;
            }
            let kind = entry.file_type().map_err(|_| disk::IO)?;
            if !kind.is_dir() && !kind.is_symlink() {
                continue;
            }
            if depth >= DEPTH {
                self.warnings
                    .push(format!("扫描深度达到 4 层上限：{}", path.display()));
                break;
            }
            let child = entry.path();
            if let Err(reason) =
                disk::text(&child).and_then(|_| self.visit(&child, root, depth + 1))
            {
                self.warnings.push(format!("{}: {reason}", child.display()));
            }
            if self.entries > ENTRIES {
                break;
            }
        }
        disk::check(&real, &identity)
    }

    fn root(&mut self, path: &Path, label: &str, custom: bool) -> Result<()> {
        let mut root =
            json!({"id":id("root",path),"label":label,"path":path,"exists":false,"custom":custom});
        let result = (|| {
            if disk::stat(path)?.is_none() {
                if custom {
                    self.warnings
                        .push(format!("自定义技能目录不存在：{}", path.display()));
                }
                return Ok(());
            }
            if !path.metadata().map_err(|_| disk::IO)?.is_dir() {
                return Err("技能根路径不是目录");
            }
            root["exists"] = json!(true);
            self.visit(path, &root, 0)
        })();
        self.roots.push(root);
        if let Err(err) = result {
            if custom {
                return Err(err);
            }
            self.warnings.push(format!("{label}: {err}"));
        }
        Ok(())
    }
}

pub(super) fn list(home: &Path, custom: &[PathBuf]) -> Result<Catalog> {
    let mut catalog = Catalog::default();
    for (label, suffix) in DEFAULTS {
        catalog.root(&home.join(suffix), label, false)?;
    }
    for path in custom {
        if !DEFAULTS
            .iter()
            .any(|(_, suffix)| home.join(suffix) == *path)
        {
            let label = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("/");
            catalog.root(path, label, true)?;
        }
    }
    Ok(catalog)
}
