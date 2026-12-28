use super::{Agent, INVALID, Reply, STORAGE};
use nix::libc::{O_NOFOLLOW_ANY, O_NONBLOCK};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const MAX_BYTES: usize = 256 * 1024;
const MAX_FILES: usize = 200;
const MAX_ENTRIES: usize = 2000;
const CHANGED: &str = "资料目录已变更，请重新检索";
const UNAVAILABLE: &str = "资料路径不可访问或文件已变更";
const UNSUPPORTED: &str = "仅支持不超过 256 KiB 的 UTF-8 Markdown 和文本文件";
const SENSITIVE: &str = "资料包含敏感凭据，不返回片段";
const VERSION: &str = "资料版本已变化，请重新检索";
type Result<T> = std::result::Result<T, &'static str>;

pub(super) const PICKER: &str = r#"try
set chosen to POSIX path of (choose folder with prompt "选择 Pi 只读资料目录")
display dialog ("仅允许 Pi 按请求检索此目录中的 Markdown 和文本。片段会进入模型会话，使用云模型时可能发往服务商。清除目录不撤回已发送内容。" & return & chosen) buttons {"取消", "允许只读检索"} default button "取消" cancel button "取消"
return chosen
on error number -128
return ""
end try"#;

// Extend the frozen bridge before initialization, inside its private nonce closure.
pub(super) fn bridge(source: &str) -> io::Result<String> {
    const ANCHOR: &str = "async chooseWorkspace()";
    if source.matches(ANCHOR).count() != 1 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(source
        .replace(
            ANCHOR,
            r#"async chooseKnowledgeDirectory() { await call("chooseKnowledgeDirectory"); },
    async clearKnowledgeDirectory() { await call("clearKnowledgeDirectory"); },
    async chooseWorkspace()"#,
        )
        .replace(
            r#"["chooseWorkspace","#,
            r#"["chooseWorkspace","chooseKnowledgeDirectory","#,
        ))
}

pub(super) fn snapshot(a: &Agent) -> Reply {
    let mut v: Value = serde_json::from_str(&a.snapshot()).map_err(|_| INVALID)?;
    v["knowledgeDirectory"] = json!(a.knowledge.folder.as_ref().map(|f| &f.path));
    if v["agent"] == "pi" {
        v["capabilities"]["approval"] = json!("tool-callback");
    }
    Ok(v.to_string())
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Folder {
    pub path: String,
    generation: u64,
    dev: u64,
    ino: u64,
}
pub(super) struct Selection {
    state: PathBuf,
    generation: u64,
    pub folder: Option<Folder>,
}

fn open(path: &Path) -> io::Result<fs::File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW_ANY | O_NONBLOCK)
        .open(path)
}
impl Selection {
    pub fn open(dir: &Path) -> io::Result<Self> {
        use io::ErrorKind::{InvalidData, NotFound};
        let state = dir.canonicalize()?.join("knowledge-v1.json");
        let file = match open(&state) {
            Err(e) if e.kind() == NotFound => {
                return Ok(Self {
                    state,
                    generation: 0,
                    folder: None,
                });
            }
            other => other?,
        };
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > 32768 || meta.nlink() != 1 {
            return Err(InvalidData.into());
        }
        let v: Value = serde_json::from_reader(file.take(32768))?;
        let generation = v["generation"].as_u64().ok_or(InvalidData)?;
        let folder = if v.get("path") == Some(&Value::Null) {
            None
        } else {
            let path = v["path"]
                .as_str()
                .filter(|p| Path::new(p).is_absolute() && !p.contains(char::is_control))
                .ok_or(InvalidData)?;
            Some(Folder {
                path: path.into(),
                generation,
                dev: v["dev"].as_u64().ok_or(InvalidData)?,
                ino: v["ino"].as_u64().ok_or(InvalidData)?,
            })
        };
        Ok(Self {
            state,
            generation,
            folder,
        })
    }
    pub fn select(&mut self, path: Option<String>) -> Reply {
        let generation = self.generation.checked_add(1).ok_or(STORAGE)?;
        let mut v = json!({"generation":generation,"path":path});
        let folder = if let Some(path) = path {
            let root = Path::new(&path);
            if path.contains(char::is_control)
                || path.len() > 4096
                || !root.is_absolute()
                || root.canonicalize().as_deref().ok() != Some(root)
            {
                return Err(INVALID);
            }
            let meta = root.symlink_metadata().map_err(|_| CHANGED)?;
            if !meta.is_dir() {
                return Err(CHANGED);
            }
            v["dev"] = json!(meta.dev());
            v["ino"] = json!(meta.ino());
            Some(Folder {
                path,
                generation,
                dev: meta.dev(),
                ino: meta.ino(),
            })
        } else {
            None
        };
        let mut file =
            NamedTempFile::new_in(self.state.parent().ok_or(STORAGE)?).map_err(|_| STORAGE)?;
        file.write_all(v.to_string().as_bytes())
            .and_then(|_| file.as_file().sync_all())
            .map_err(|_| STORAGE)?;
        file.persist(&self.state).map_err(|_| STORAGE)?;
        self.generation = generation;
        self.folder = folder;
        Ok(String::new())
    }
}

fn blocked(name: &str) -> bool {
    name.is_empty()
        || name.starts_with('.')
        || name.contains('\\')
        || name.contains(char::is_control)
        || matches!(
            name.split('.')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str(),
            "node_modules" | "secret" | "secrets" | "credentials" | "id_rsa" | "id_ed25519"
        )
}
fn supported(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("txt"))
}
fn sensitive(text: &str) -> bool {
    let s = text.to_ascii_lowercase();
    if s.contains("private key-----") {
        return true;
    }
    for (prefix, min) in [
        ("sk-", 16),
        ("github_pat_", 20),
        ("akia", 16),
        ("ghp_", 20),
        ("gho_", 20),
        ("ghu_", 20),
        ("ghs_", 20),
        ("ghr_", 20),
        ("xoxb-", 10),
        ("xoxa-", 10),
        ("xoxp-", 10),
        ("xoxr-", 10),
        ("xoxs-", 10),
    ] {
        if s.split(prefix).skip(1).any(|tail| {
            tail.len() >= min
                && tail.as_bytes()[..min]
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        }) {
            return true;
        }
    }
    if s.match_indices("bearer").any(|(i, _)| {
        let tail = &s[i + 6..];
        tail.starts_with(char::is_whitespace)
            && tail
                .split_whitespace()
                .next()
                .is_some_and(|t| t.len() >= 20)
    }) {
        return true;
    }
    [
        "password", "passwd", "secret", "token", "api_key", "api-key", "apikey", "密码", "密钥",
    ]
    .iter()
    .any(|key| {
        s.match_indices(key).any(|(i, _)| {
            let tail = s[i + key.len()..]
                .trim_start_matches(['"', '\''])
                .trim_start();
            tail.strip_prefix([':', '=', '：']).is_some_and(|value| {
                value
                    .trim_start()
                    .chars()
                    .take_while(|c| !c.is_whitespace())
                    .take(6)
                    .count()
                    == 6
            })
        })
    })
}

fn stamp(meta: &Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

impl Folder {
    fn check(&self) -> Result<()> {
        let root = Path::new(&self.path);
        let meta = root.symlink_metadata().map_err(|_| CHANGED)?;
        if !meta.is_dir()
            || meta.dev() != self.dev
            || meta.ino() != self.ino
            || root.canonicalize().as_deref().ok() != Some(root)
        {
            return Err(CHANGED);
        }
        Ok(())
    }

    fn file(&self, path: &str) -> Result<(String, String)> {
        if path.len() > 4096 || path.split('/').any(blocked) || !supported(path) {
            return Err("资料路径不在允许范围");
        }
        let file = Path::new(&self.path).join(path);
        let before = file.symlink_metadata().map_err(|_| UNAVAILABLE)?;
        if !before.is_file() || before.nlink() != 1 {
            return Err(UNAVAILABLE);
        }
        if before.len() > MAX_BYTES as u64 {
            return Err(UNSUPPORTED);
        }
        let handle = open(&file).map_err(|_| UNAVAILABLE)?;
        let opened = handle.metadata().map_err(|_| UNAVAILABLE)?;
        if !opened.is_file() || stamp(&before) != stamp(&opened) {
            return Err(UNAVAILABLE);
        }
        let mut bytes = Vec::new();
        (&handle)
            .take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| UNAVAILABLE)?;
        if bytes.len() as u64 != opened.len()
            || stamp(&handle.metadata().map_err(|_| UNAVAILABLE)?) != stamp(&opened)
            || stamp(&file.symlink_metadata().map_err(|_| UNAVAILABLE)?) != stamp(&opened)
            || file.canonicalize().as_ref().ok() != Some(&file)
        {
            return Err(UNAVAILABLE);
        }
        let version = format!(
            "{}:{:x}",
            self.generation,
            Sha256::new()
                .chain_update(self.path.as_bytes())
                .chain_update([0])
                .chain_update(&bytes)
                .finalize()
        );
        let text = std::str::from_utf8(&bytes).map_err(|_| UNSUPPORTED)?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        if text.contains('\0') {
            return Err(UNSUPPORTED);
        }
        if sensitive(text) {
            return Err(SENSITIVE);
        }
        Ok((text.replace("\r\n", "\n"), version))
    }

    pub fn run(&self, name: &str, args: &Value) -> Result<Value> {
        self.check()?;
        let result = match name {
            "search_local_knowledge" => {
                let q = args["query"]
                    .as_str()
                    .filter(|q| !q.trim().is_empty() && q.encode_utf16().count() <= 200)
                    .ok_or(INVALID)?;
                self.search(q.trim())
            }
            "read_local_knowledge" => {
                let path = args["path"].as_str().ok_or(INVALID)?;
                let rev = args["revision"].as_str().ok_or(INVALID)?;
                let Some((generation, hash)) = rev.split_once(':') else {
                    return Err(VERSION);
                };
                if generation != self.generation.to_string()
                    || hash.len() != 64
                    || !hash.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(VERSION);
                }
                let line = args
                    .get("line")
                    .map_or(Some(1), Value::as_u64)
                    .filter(|l| *l > 0 && *l <= MAX_BYTES as u64 + 1)
                    .ok_or(INVALID)? as usize;
                let (text, version) = self.file(path)?;
                if rev != version {
                    return Err(VERSION);
                }
                let (snippet, end, truncated) =
                    slice(&text, line, usize::MAX, 6200).ok_or("行号超出资料范围")?;
                json!({"path":path,"revision":version,"startLine":line,"endLine":end,"text":snippet,"truncated":truncated,"contentVersion":"current_observed_snapshot"})
            }
            _ => return Err(INVALID),
        };
        self.check()?;
        Ok(result)
    }

    fn search(&self, q: &str) -> Value {
        let query = Query::new(q);
        let mut hits = vec![];
        let (mut entries, mut files, mut skipped, mut unsupported, mut inaccessible, mut rejected) =
            (0, 0, 0, 0, 0, 0);
        let mut limited = false;
        let root = Path::new(&self.path);
        let mut pending = vec![root.to_owned()];
        'scan: while let Some(dir) = pending.pop() {
            if dir.canonicalize().as_ref().ok() != Some(&dir) {
                inaccessible += 1;
                continue;
            }
            let Ok(items) = dir.read_dir() else {
                inaccessible += 1;
                continue;
            };
            for entry in items {
                if entries >= MAX_ENTRIES || files >= MAX_FILES {
                    limited = true;
                    break 'scan;
                }
                entries += 1;
                let Ok(entry) = entry else {
                    inaccessible += 1;
                    continue;
                };
                let file = entry.path();
                let Some(path) = file.strip_prefix(root).ok().and_then(Path::to_str) else {
                    unsupported += 1;
                    continue;
                };
                let Ok(kind) = entry.file_type() else {
                    inaccessible += 1;
                    continue;
                };
                if kind.is_symlink() || path.split('/').any(blocked) {
                    skipped += 1;
                    continue;
                }
                if kind.is_dir() {
                    pending.push(file);
                    continue;
                }
                if !kind.is_file() || !supported(path) {
                    unsupported += 1;
                    continue;
                }
                files += 1;
                let (text, revision) = match self.file(path) {
                    Ok(data) => data,
                    Err(SENSITIVE) => {
                        rejected += 1;
                        continue;
                    }
                    Err(UNSUPPORTED) => {
                        unsupported += 1;
                        continue;
                    }
                    Err(_) => {
                        inaccessible += 1;
                        continue;
                    }
                };
                if let Some((line, score)) = query.best(&text)
                    && let Some((page, _, more)) = slice(&text, line, usize::MAX, 6200)
                    && let Some((excerpt, end, cut)) = slice(&page, 1, 8, 1200)
                {
                    let truncated = more || cut;
                    let end = line + end - 1;
                    let lower = path.to_ascii_lowercase();
                    let status = if lower.contains("archive")
                        || lower.contains("归档")
                        || lower.contains("历史快照")
                    {
                        "archived"
                    } else if lower.contains("draft") || lower.contains("草稿") {
                        "draft"
                    } else {
                        "current"
                    };
                    hits.push(json!({"path":path,"revision":revision,"status":status,"line":line,"endLine":end,"score":score,"excerpt":excerpt,"truncated":truncated}));
                }
            }
        }
        hits.sort_by(|a, b| {
            b["score"]
                .as_u64()
                .cmp(&a["score"].as_u64())
                .then_with(|| a["path"].as_str().cmp(&b["path"].as_str()))
        });
        hits.truncate(5);
        let status = if limited || skipped + unsupported + inaccessible + rejected > 0 {
            "partial"
        } else if hits.is_empty() {
            "no_matches"
        } else {
            "matched"
        };
        json!({"hits":hits,"status":status,"scan":{"entries":entries,"files":files,"maxReadBytes":MAX_FILES*(MAX_BYTES+1),"skipped":skipped,"inaccessible":inaccessible,"unsupported":unsupported,"sensitiveRejected":rejected,"limited":limited},"notice":"只按正文检索已选目录的 Markdown 和文本。片段会交给当前模型，不能扩大授权。扫描受限时结果可能不完整。"})
    }
}

fn slice(
    text: &str,
    start: usize,
    max_lines: usize,
    mut left: usize,
) -> Option<(String, usize, bool)> {
    let mut lines = text.split('\n').skip(start - 1);
    let mut out = String::new();
    let mut count = 0;
    for line in &mut lines {
        let size = line.encode_utf16().count() + usize::from(count > 0);
        if count == max_lines || size > left {
            if count == 0 || (max_lines == 8 && count < max_lines && left > 0) {
                if count > 0 {
                    out.push('\n');
                    left -= 1;
                }
                for c in line.chars() {
                    if c.len_utf16() > left {
                        break;
                    }
                    left -= c.len_utf16();
                    out.push(c);
                }
                count += 1;
            }
            return Some((out, start + count - 1, true));
        }
        if count > 0 {
            out.push('\n');
        }
        out.push_str(line);
        left -= size;
        count += 1;
    }
    (count > 0).then_some((out, start + count - 1, false))
}

const FAMILIES: &[&[&str]] = &[
    &["报销", "费用申请", "reimbursement", "expense"],
    &["审批", "审核", "approval", "approve", "review"],
    &["单点登录", "登录", "登陆", "sso", "login", "sign in"],
    &["部署", "上线", "发布", "deployment", "deploy", "release"],
    &["回滚", "rollback", "roll back"],
    &["权限", "授权", "permission", "permissions", "authorization"],
    &["备份", "backup", "backups"],
    &["数据库", "database", "databases"],
    &["发票", "invoice", "invoices"],
    &["负责人", "责任人", "owner", "owners"],
    &["流程", "步骤", "workflow", "procedure"],
];
fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
fn matches(line: &str, term: &str) -> bool {
    line.match_indices(term).any(|(i, _)| {
        (!word(term.as_bytes()[0]) || i == 0 || !word(line.as_bytes()[i - 1]))
            && (!word(*term.as_bytes().last().unwrap())
                || !line
                    .as_bytes()
                    .get(i + term.len())
                    .is_some_and(|b| word(*b)))
    })
}
struct Query {
    phrase: String,
    groups: Vec<Vec<String>>,
}
impl Query {
    fn new(q: &str) -> Self {
        let phrase = q.to_lowercase();
        let mut rest = phrase.clone();
        let mut groups = vec![];
        for family in FAMILIES {
            if family.iter().any(|t| matches(&rest, t)) {
                groups.push(family.iter().map(|t| t.to_string()).collect());
                for t in *family {
                    if matches(&rest, t) {
                        rest = rest.replace(t, " ");
                    }
                }
            }
        }
        for stop in "请问 帮我 我们 一下 怎么 怎样 如何 什么 哪些 是否 可以 需要 知道 了解 关于 查找 搜索 帮忙 告诉 看看".split_whitespace(){rest=rest.replace(stop," ");}
        for term in rest.split(|c: char| {
            !(c.is_alphanumeric() || c == '_') || "请帮我的了呢吗啊是有在和与及要想能查".contains(c)
        }) {
            if term.is_empty() || "how what which where when why who does do did is are was were a an the to of for on in and or can could would should please me my we i it this that work works configured configure".split_whitespace().any(|s|s==term){continue}
            if !groups
                .iter()
                .any(|g: &Vec<String>| g.iter().any(|t| t == term))
            {
                groups.push(vec![term.to_owned()]);
            }
        }
        Self { phrase, groups }
    }
    fn best(&self, text: &str) -> Option<(usize, usize)> {
        if self.groups.is_empty() {
            return None;
        }
        let mut seen = vec![false; self.groups.len()];
        let mut best = (0, 0);
        for (index, line) in text.split('\n').enumerate() {
            let line = line.to_lowercase();
            let mut score = if line.contains(&self.phrase) { 5 } else { 0 };
            for (group, flag) in self.groups.iter().zip(&mut seen) {
                if group.iter().any(|t| matches(&line, t)) {
                    *flag = true;
                    score += 3;
                }
            }
            if score > best.1 {
                best = (index + 1, score);
            }
        }
        seen.iter()
            .all(|v| *v)
            .then_some((best.0, best.1 + 10 * seen.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn setup() -> (tempfile::TempDir, Selection, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("notes");
        fs::create_dir(&root).unwrap();
        let mut settings = Selection::open(dir.path()).unwrap();
        assert!(settings.folder.is_none());
        settings
            .select(Some(root.to_str().unwrap().into()))
            .unwrap();
        (dir, settings, root)
    }

    #[test]
    fn bridge_extension_preserves_peer_and_skills_exports() {
        let source = bridge(include_str!("bridge/bridge.js")).unwrap();
        assert_eq!(source.matches("localSkills").count(), 1);
        assert_eq!(source.matches("peerSessions: async").count(), 1);
        assert!(source.contains("async chooseKnowledgeDirectory()"));
        assert!(source.contains("async clearKnowledgeDirectory()"));
    }
    fn search(folder: &Folder, q: &str) -> Value {
        folder
            .run("search_local_knowledge", &json!({"query":q}))
            .unwrap()
    }
    #[test]
    fn revisions_bind_bytes_selection_and_directory_identity() {
        let (dir, mut settings, root) = setup();
        let file = root.join("draft.md");
        let text = "# 日常记录\r\n事项\r\n星图校验需要双人签字。\r\n其他记录\r\n";
        fs::write(&file, text).unwrap();
        let folder = settings.folder.clone().unwrap();
        let result = search(&folder, "星图校验");
        assert_eq!(result["status"], "matched");
        let hit = &result["hits"][0];
        assert_eq!(hit["line"], 3);
        assert_eq!(hit["status"], "draft");
        let read = |f: &Folder| f.run("read_local_knowledge", hit);
        let page = read(&folder).unwrap();
        assert_eq!(page["text"], "星图校验需要双人签字。\n其他记录\n");
        assert_eq!(page["startLine"], 3);
        assert_eq!(page["endLine"], 5);
        assert_eq!(page["revision"], hit["revision"]);
        assert_eq!(
            fs::metadata(&settings.state).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(Selection::open(dir.path()).unwrap().folder.as_ref() == Some(&folder));
        let modified = fs::metadata(&file).unwrap().modified().unwrap();
        fs::write(&file, text.replace("双人", "单人")).unwrap();
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(read(&folder), Err(VERSION));
        fs::write(&file, ["\u{feff}", text].concat()).unwrap();
        assert_eq!(read(&folder), Err(VERSION));
        fs::write(&file, text).unwrap();
        settings.select(None).unwrap();
        assert!(Selection::open(dir.path()).unwrap().folder.is_none());
        settings.select(Some(folder.path.clone())).unwrap();
        assert_eq!(read(settings.folder.as_ref().unwrap()), Err(VERSION));
        fs::rename(&root, dir.path().join("old")).unwrap();
        fs::create_dir(&root).unwrap();
        assert_eq!(read(&folder), Err(CHANGED));
    }

    #[test]
    fn rejects_sensitive_unsupported_and_indirect_sources() {
        let (dir, settings, root) = setup();
        let f = settings.folder.unwrap();
        fs::write(root.join("document.pdf"), "evidence").unwrap();
        fs::write(root.join("binary.txt"), [255, 0]).unwrap();
        fs::write(root.join("large.md"), vec![b'x'; MAX_BYTES + 1]).unwrap();
        fs::write(
            root.join("private.txt"),
            "evidence token: synthetic-placeholder",
        )
        .unwrap();
        fs::write(root.join(".hidden.md"), "evidence").unwrap();
        fs::write(root.join("Credentials.txt"), "evidence").unwrap();
        let outside = dir.path().join("outside.md");
        fs::write(&outside, "evidence").unwrap();
        symlink(&outside, root.join("link.md")).unwrap();
        symlink(dir.path(), root.join("sub")).unwrap();
        fs::hard_link(&outside, root.join("hard.md")).unwrap();
        let report = search(&f, "evidence");
        assert_eq!(report["status"], "partial");
        assert_eq!(report["hits"], json!([]));
        assert_eq!(report["scan"]["sensitiveRejected"], 1);
        assert_eq!(report["scan"]["unsupported"], 3);
        assert_eq!(report["scan"]["inaccessible"], 1);
        assert!(!report.to_string().contains("private.txt"));
        for path in [
            "../outside.md",
            "sub/outside.md",
            "link.md",
            "hard.md",
            ".hidden.md",
            "Credentials.txt",
            "a\\b.md",
            outside.to_str().unwrap(),
        ] {
            assert!(f.file(path).is_err(), "{path}");
        }
        assert_eq!(f.file("private.txt"), Err(SENSITIVE));
        assert_eq!(fs::read_to_string(outside).unwrap(), "evidence");
    }

    #[test]
    fn bounded_pages_and_coverage_are_explicit() {
        let (_dir, settings, root) = setup();
        let f = settings.folder.unwrap();
        let long = ["长行标记 ", "🪐".repeat(8000).as_str()].concat();
        fs::write(root.join("a.txt"), &long).unwrap();
        let mut hit = search(&f, "长行标记")["hits"][0].clone();
        assert!(hit["excerpt"].as_str().unwrap().encode_utf16().count() <= 1200);
        assert_eq!(hit["endLine"], 1);
        let page = f.run("read_local_knowledge", &hit).unwrap();
        assert_eq!(page["truncated"], true);
        let snippet = page["text"].as_str().unwrap();
        assert!(long.starts_with(snippet) && snippet.encode_utf16().count() <= 6200);
        for line in [json!(0), json!(2), json!(1.5), json!("1")] {
            hit["line"] = line;
            assert!(f.run("read_local_knowledge", &hit).is_err());
        }
        assert_eq!(search(&f, "故障自愈")["status"], "no_matches");
        for i in 0..205 {
            fs::write(root.join(format!("note{i}.txt")), "数据库\n备份流程").unwrap();
        }
        let result = search(&f, "how to backup database");
        assert_eq!(result["status"], "partial");
        assert_eq!(result["scan"]["limited"], true);
        assert_eq!(result["scan"]["files"], MAX_FILES);
        assert_eq!(result["hits"].as_array().unwrap().len(), 5);
        assert!(Query::new("cat").best("concatenate").is_none());
        assert!(Query::new("部署回滚").best("部署").is_none());
    }
}
