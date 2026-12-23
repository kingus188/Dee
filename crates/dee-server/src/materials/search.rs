use super::*;
use regex::Regex;
use std::sync::LazyLock;

fn status(rel: &str) -> &'static str {
    let lower = rel.to_ascii_lowercase();
    if rel.split('/').any(|p| p == "待确认") {
        "draft"
    } else if lower.contains("archive") || rel.contains("归档") || rel.contains("历史快照") {
        "archived"
    } else if lower.contains("draft") || rel.contains("草稿") {
        "draft"
    } else {
        "current"
    }
}

fn page(rel: &str, file: &File, line: usize, limit: usize) -> Value {
    let lines: Vec<_> = file.text.split('\n').collect();
    let start = line.clamp(1, lines.len());
    let mut end = start - 1;
    let mut text = String::new();
    let mut left = 6200;
    let mut cut = false;
    for raw in lines.iter().skip(start - 1).take(limit) {
        let s = raw.trim_end_matches('\r');
        let size = s.encode_utf16().count() + usize::from(end >= start);
        if size > left {
            cut = true;
            if end < start {
                for c in s.chars() {
                    if c.len_utf16() > left {
                        break;
                    }
                    text.push(c);
                    left -= c.len_utf16();
                }
                end = start;
            }
            break;
        }
        if end >= start {
            text.push('\n');
        }
        text.push_str(s);
        left -= size;
        end += 1;
    }
    let state = status(rel);
    json!({"path":rel,"status":state,"startLine":start,"endLine":end,"text":text,
        "truncated":cut || end<lines.len(),"modifiedAt":file.modified.date_naive().to_string(),
        "possiblyStale":Utc::now()-file.modified>chrono::Duration::days(180),
        "warning":match state {"draft"=>"草稿或待确认资料，不能作为现行依据","archived"=>"归档资料，不能作为现行依据",_=>""}})
}

pub(super) fn read(root: &Path, path: &str, line: usize) -> Outcome<Value> {
    Ok(page(path, &load(root, path)?, line, usize::MAX))
}

fn groups(query: &str) -> Vec<Regex> {
    static FAMILIES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            r"报销|费用申请|\b(?:expense|reimbursement)\b",
            r"审批|审核|\b(?:approval|approve|review)\b",
            r"单点登录|登录|登陆|\b(?:sso|login|sign in)\b",
            r"部署|上线|发布|\b(?:deploy|release|deployment)\b",
            r"回滚|\broll ?back\b",
            r"权限|授权|\b(?:permissions?|authorization)\b",
            r"备份|\bbackups?\b",
            r"数据库|\bdatabases?\b",
            r"发票|\binvoices?\b",
            r"负责人|责任人|\bowners?\b",
            r"流程|步骤|\b(?:workflow|procedure)\b",
        ]
        .into_iter()
        .map(|s| Regex::new(&s.replace(r"\b", r"(?-u:\b)")).unwrap())
        .collect()
    });
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[a-z0-9_]+|[\p{Han}]+|[\p{Letter}]+").unwrap());
    static STOP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("请问|帮我|我们|一下|怎么|怎样|如何|什么|哪些|是否|可以|需要|知道|了解|关于|查找|搜索|帮忙|告诉|看看|[请帮我的了呢吗啊是有在和与及要想能查]").unwrap()
    });
    let mut terms = Vec::new();
    let mut rest = query.to_owned();
    for family in FAMILIES.iter() {
        if family.is_match(&rest) {
            terms.push(family.clone());
            rest = family.replace_all(&rest, " ").into_owned();
        }
    }
    let rest = STOP.replace_all(&rest, " ");
    let mut seen = std::collections::HashSet::new();
    for word in WORD.find_iter(&rest) {
        let s = word.as_str();
        if !seen.insert(s)||"how what which where when why who does do did is are was were a an the to of for on in and or can could would should please me my we i it this that work works configured configure".split_whitespace().any(|w|s==w){continue;}
        let term = if s.is_ascii() {
            format!(r"(?-u:\b){}(?-u:\b)", regex::escape(s))
        } else {
            regex::escape(s)
        };
        terms.push(Regex::new(&term).unwrap());
    }
    terms
}

pub(super) fn search(root: &Path, query: &str, history: bool) -> Outcome<Value> {
    if !(1..=200).contains(&query.encode_utf16().count()) {
        return Err(Failure("检索词必须是 1～200 字"));
    }
    let query = query.to_lowercase();
    let terms = groups(&query);
    let mut hits = Vec::new();
    let mut dirs = vec![root.to_owned()];
    let mut count = 0;
    'all: while let Some(dir) = dirs.pop() {
        if dir != root {
            check(
                root,
                dir.strip_prefix(root)
                    .ok()
                    .and_then(Path::to_str)
                    .ok_or(Failure("目录无效"))?,
            )?;
        }
        for entry in fs::read_dir(dir)? {
            if count >= 600 {
                break 'all;
            }
            let entry = entry?;
            let path = entry.path();
            let Some(rel) = path.strip_prefix(root).ok().and_then(Path::to_str) else {
                continue;
            };
            if entry.file_name().to_string_lossy().starts_with('.')
                || entry.file_type()?.is_symlink()
            {
                continue;
            }
            if entry.file_type()?.is_dir() {
                dirs.push(path);
                continue;
            }
            if !rel.ends_with(".md") || !history && status(rel) == "archived" {
                continue;
            }
            let Ok(file) = load(root, rel) else {
                continue;
            };
            count += 1;
            let mut found = vec![false; terms.len()];
            let mut best = (1, 0);
            for (i, line) in std::iter::once(rel).chain(file.text.lines()).enumerate() {
                let line = line.to_lowercase();
                let mut score = usize::from(line.contains(&query)) * 5;
                for (re, seen) in terms.iter().zip(&mut found) {
                    if re.is_match(&line) {
                        *seen = true;
                        score += 3;
                    }
                }
                if score > best.1 {
                    best = (i.max(1), score);
                }
            }
            let matched = found.iter().filter(|m| **m).count();
            if matched == 0 {
                continue;
            }
            let mut hit = page(rel, &file, best.0, 8);
            hit["matched"] = json!(matched);
            hit["total"] = json!(terms.len());
            hits.push((best.1 + matched * 10, hit));
        }
    }
    hits.sort_by(|(a, x), (b, y)| {
        b.cmp(a)
            .then_with(|| x["path"].as_str().cmp(&y["path"].as_str()))
    });
    let hits: Vec<_> = hits.into_iter().take(5).map(|(_, v)| v).collect();
    Ok(
        json!({"hits":hits,"instruction":"引用路径和行号，只有 current 可作现行依据。没有命中时请说明缺少依据。"}),
    )
}
