use super::*;
use std::{
    collections::HashSet,
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const MAX_BYTES: u64 = 256 * 1024;
const MAX_FILES: usize = 600;
const MAX_CHARS: usize = 6200;
const DEFAULT_ALLOW: [&str; 3] = [
    "My-VPS/我的VPS/AI学习",
    "My-VPS/我的VPS/X灵感",
    "My-VPS/我的VPS/VPS小白教程",
];

pub(super) struct Vault {
    root: String,
    allow: Vec<String>,
}

fn relative(input: &str) -> Outcome<String> {
    let raw = input.trim().replace('\\', "/");
    if raw.starts_with('/') || raw.contains([':', '\0']) {
        return Err(bad("路径不能跳出知识库"));
    }
    let mut parts = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => continue,
            ".." => return Err(bad("路径不能跳出知识库")),
            _ => parts.push(part),
        }
    }
    if parts.is_empty() {
        return Err(bad("路径不能为空"));
    }
    Ok(parts.join("/"))
}

fn denied(rel: &str) -> bool {
    rel.split('/').any(|s| {
        s.starts_with('.')
            || s.ends_with(['.', ' '])
            || matches!(
                s.to_ascii_lowercase().as_str(),
                "my-info" | "secret" | "secrets" | "credentials" | "node_modules"
            )
            || s.contains("财务")
            || s.contains("密钥")
            || s.contains("服务器资产")
    })
}

fn status(path: &str) -> &'static str {
    let s = path.to_ascii_lowercase();
    if s.contains("归档") || s.contains("历史快照") || s.contains("archive") {
        "archived"
    } else if s.contains("草稿") || s.contains("draft") {
        "draft"
    } else {
        "current"
    }
}

fn checked(root: &Path, rel: &str) -> Outcome<PathBuf> {
    let mut path = root.to_owned();
    for part in rel.split('/') {
        path.push(part);
        let meta = path.symlink_metadata().map_err(|_| bad("找不到这篇笔记"))?;
        if meta.is_symlink() {
            return Err(bad("拒绝读取符号链接"));
        }
    }
    if !path.canonicalize().is_ok_and(|p| p.starts_with(root)) {
        return Err(bad("路径不能跳出知识库"));
    }
    Ok(path)
}

struct Note {
    revision: String,
    text: String,
}

impl Vault {
    pub(super) fn configured() -> Outcome<Self> {
        let mut allow: Vec<_> = DEFAULT_ALLOW.into_iter().map(String::from).collect();
        for extra in env::var("OBSIDIAN_ALLOW")
            .unwrap_or_default()
            .split(',')
            .filter(|s| !s.trim().is_empty())
        {
            allow.push(relative(extra)?);
        }
        Ok(Self {
            root: env::var("OBSIDIAN_ROOT").unwrap_or_default().trim().into(),
            allow,
        })
    }

    pub(super) fn status(&self) -> Value {
        if self.root.is_empty() {
            json!({"enabled":false,"reason":"未设置 OBSIDIAN_ROOT","allow":self.allow})
        } else {
            json!({"enabled":true,"root":self.root,"allow":self.allow})
        }
    }

    fn root(&self) -> Outcome<PathBuf> {
        if self.root.is_empty() {
            return Err(bad("未设置 OBSIDIAN_ROOT"));
        }
        fs::canonicalize(&self.root)
            .ok()
            .filter(|path| path.is_dir())
            .ok_or(bad("OBSIDIAN_ROOT 不存在或无法读取"))
    }

    fn load(&self, root: &Path, rel: &str) -> Outcome<Note> {
        if denied(rel)
            || !rel.ends_with(".md")
            || (rel != "AGENTS.md"
                && !self
                    .allow
                    .iter()
                    .any(|prefix| Path::new(rel).starts_with(prefix)))
        {
            return Err(bad("该路径不在允许阅读的范围内"));
        }
        let path = checked(root, rel)?;
        let missing = || bad("找不到这篇笔记");
        let oversized = || bad("笔记超过 256KB，请缩小阅读范围");
        let before = path.symlink_metadata().map_err(|_| missing())?;
        if !before.is_file() {
            return Err(bad("只能阅读 Markdown 文件"));
        }
        if before.len() > MAX_BYTES {
            return Err(oversized());
        }
        let file = fs::File::open(&path).map_err(|_| missing())?;
        let meta = file.metadata().map_err(|_| missing())?;
        let after = checked(root, rel)?
            .symlink_metadata()
            .map_err(|_| missing())?;
        if !meta.is_file() || !after.is_file() {
            return Err(missing());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // A path component may have been replaced between validation and open.
            if [before, after]
                .iter()
                .any(|m| m.dev() != meta.dev() || m.ino() != meta.ino())
                || meta.nlink() != 1
            {
                return Err(bad("拒绝读取链接文件"));
            }
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .ok_or_else(missing)?;
        let mut text = String::new();
        file.take(MAX_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(|_| bad("无法阅读笔记"))?;
        if text.len() as u64 > MAX_BYTES {
            return Err(oversized());
        }
        if text.contains('\0') || secret(&text) {
            return Err(bad("笔记包含受限内容"));
        }
        Ok(Note {
            revision: format!("{}:{}", modified.as_millis(), meta.len()),
            text,
        })
    }

    pub(super) fn read(&self, path: &str, line: usize) -> Outcome<Value> {
        let path = relative(path)?;
        let note = self.load(&self.root()?, &path)?;
        let (start, end, text, truncated) = slice(&note.text, line, usize::MAX);
        Ok(
            json!({"path":path,"status":status(&path),"revision":note.revision,
            "startLine":start,"endLine":end,"text":text,"truncated":truncated}),
        )
    }

    pub(super) fn search(&self, query: &str, history: bool) -> Outcome<Value> {
        let query = query.trim();
        if !(1..=200).contains(&length(query)) {
            return Err(bad("检索词必须是 1～200 字"));
        }
        let root = self.root()?;
        let matcher = Query::new(query);
        let mut queue = self.allow.clone();
        queue.push("AGENTS.md".to_owned());
        let mut seen = HashSet::new();
        let mut count = 0;
        let mut hits = Vec::new();
        while let Some(path) = queue.pop() {
            if count >= MAX_FILES {
                break;
            }
            if denied(&path) || !seen.insert(path.clone()) {
                continue;
            }
            let state = status(&path);
            if !history && state == "archived" {
                continue;
            }
            let Ok(checked_path) = checked(&root, &path) else {
                continue;
            };
            if checked_path.is_dir() {
                let Ok(entries) = fs::read_dir(checked_path) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let Ok(name) = entry.file_name().into_string() else {
                        continue;
                    };
                    if name.contains(['\\', ':']) || name.starts_with('.') {
                        continue;
                    }
                    if name.ends_with(".md") || entry.file_type().is_ok_and(|t| t.is_dir()) {
                        queue.push(format!("{path}/{name}"));
                    }
                }
                continue;
            }
            let Ok(note) = self.load(&root, &path) else {
                continue;
            };
            count += 1;
            let Some((line, score)) = matcher.best(&note.text) else {
                continue;
            };
            let (_, end, excerpt, _) = slice(&note.text, line, 8);
            hits.push(json!({"path":path,"status":state,"revision":note.revision,
                "line":line,"endLine":end,"excerpt":excerpt,"score":score}));
        }
        hits.sort_by(|a, b| {
            b["score"]
                .as_u64()
                .cmp(&a["score"].as_u64())
                .then_with(|| field(a, "path").cmp(field(b, "path")))
        });
        hits.truncate(5);
        Ok(json!({"query":query,"includeHistorical":history,"hits":hits}))
    }
}

fn slice(text: &str, start: usize, max_lines: usize) -> (usize, usize, String, bool) {
    let lines: Vec<_> = text
        .split('\n')
        .map(|s| s.strip_suffix('\r').unwrap_or(s))
        .collect();
    let start = start.clamp(1, lines.len());
    let mut result = String::new();
    let mut remaining = MAX_CHARS;
    let mut end = start - 1;
    for line in lines.iter().skip(start - 1).take(max_lines) {
        let cost = length(line) + usize::from(end >= start);
        if cost > remaining {
            if end < start {
                return (start, start, clip(line, MAX_CHARS).into(), true);
            }
            break;
        }
        if end >= start {
            result.push('\n');
        }
        result.push_str(line);
        remaining -= cost;
        end += 1;
    }
    (start, end, result, end < lines.len())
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

fn pattern(term: &str) -> String {
    if term.is_ascii() {
        format!(r"(?-u:\b){}(?-u:\b)", regex::escape(term))
    } else {
        regex::escape(term)
    }
}

struct Query {
    phrase: String,
    groups: Vec<Regex>,
}

impl Query {
    fn new(input: &str) -> Self {
        static SYNONYMS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
            FAMILIES
                .iter()
                .map(|family| {
                    Regex::new(
                        &family
                            .iter()
                            .map(|s| pattern(s))
                            .collect::<Vec<_>>()
                            .join("|"),
                    )
                    .unwrap()
                })
                .collect()
        });
        static WORDS: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"[a-z0-9_]+|[\p{Han}]+|[\p{Letter}]+").unwrap());
        static STOP: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            "请问|帮我|我们|一下|怎么|怎样|如何|什么|哪些|是否|可以|需要|知道|了解|关于|查找|搜索|帮忙|告诉|看看|[请帮我的了呢吗啊是有在和与及要想能查]"
        ).unwrap()
        });
        const EN: &str = "how what which where when why who does do did is are was were a an the to of for on in and or can could would should please me my we i it this that work works configured configure";
        let phrase = input.to_lowercase();
        let mut rest = phrase.clone();
        let mut groups = Vec::new();
        for re in SYNONYMS.iter() {
            if re.is_match(&rest) {
                groups.push(re.clone());
                rest = re.replace_all(&rest, " ").into_owned();
            }
        }
        let remainder = STOP.replace_all(&rest, " ");
        let mut seen = HashSet::new();
        for token in WORDS.find_iter(&remainder) {
            let word = token.as_str();
            if !EN.split_whitespace().any(|stop| stop == word) && seen.insert(word) {
                groups.push(Regex::new(&pattern(word)).unwrap());
            }
        }
        Self { phrase, groups }
    }

    fn best(&self, text: &str) -> Option<(usize, usize)> {
        if self.groups.is_empty() {
            return None;
        }
        let mut found = vec![false; self.groups.len()];
        let mut best = (0, 0);
        for (index, line) in text.split('\n').enumerate() {
            let line = line.to_lowercase();
            let mut score = 0;
            for (re, seen) in self.groups.iter().zip(&mut found) {
                if re.is_match(&line) {
                    *seen = true;
                    score += 3;
                }
            }
            if line.contains(&self.phrase) {
                score += 5;
            }
            if score > best.1 {
                best = (index + 1, score);
            }
        }
        found
            .iter()
            .all(|matched| *matched)
            .then_some((best.0, best.1 + 10 * found.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knowledge_boundaries_and_rank() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let vault = Vault {
            root: root.to_str().unwrap().into(),
            allow: vec!["notes".into()],
        };
        fs::create_dir_all(root.join("notes/archive")).unwrap();
        fs::create_dir_all(root.join("notes/my-info")).unwrap();
        for rel in [
            "notes/ok.md",
            "notes/archive/old.md",
            "notes/my-info/no.md",
            "outside.md",
            "notes/plain.txt",
        ] {
            fs::write(root.join(rel), "标题\n报销需要主管审核。\n").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("outside.md"), root.join("notes/link.md")).unwrap();
        for rel in [
            "notes/../outside.md",
            "notes/link.md",
            "notes/my-info/no.md",
            "notes/plain.txt",
            "outside.md",
        ] {
            assert!(vault.read(rel, 1).is_err());
        }
        let query = "请问报销怎么审批？";
        let result = vault.search(query, false).unwrap();
        assert_eq!(result["hits"].as_array().unwrap().len(), 1);
        assert_eq!(result["hits"][0]["line"], 2);
        assert_eq!(result["hits"][0]["endLine"], 3);
        assert_eq!(
            vault.search(query, true).unwrap()["hits"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(
            Query::new("How does SSO login work?")
                .best("通过单点登录")
                .is_some()
        );
        assert!(Query::new("cat").best("concatenate").is_none());
        assert!(Query::new("报销 VPN").best("报销审批").is_none());
        assert_eq!(
            slice(&"字".repeat(6250), 1, 8),
            (1, 1, "字".repeat(6200), true)
        );
    }
}
