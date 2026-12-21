use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

type Check<T> = Result<T, &'static str>;
const GIT_ERROR: &str = "无法只读检查仓库，请核对仓库配置、Git 和已提交的 HEAD";
const LIMIT: &str = "调查范围过大，请缩小范围后重试";
const MAX_FILES: usize = 1500;
const MAX_ARGS: usize = 96 * 1024;

async fn git(root: &Path, args: &[&str], patterns: &str, max: usize) -> Check<Vec<u8>> {
    // Use only plumbing and literal pathspecs. Never inherit the service environment or follow a remote.
    let mut child = Command::new("/usr/bin/git")
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--git-dir=.",
            "--no-pager",
            "--no-optional-locks",
            "--no-replace-objects",
            "--literal-pathspecs",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "protocol.allow=never",
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| GIT_ERROR)?;
    tokio::time::timeout(Duration::from_secs(15), async {
        // Keep user-provided search terms out of process listings.
        child
            .stdin
            .take()
            .ok_or(GIT_ERROR)?
            .write_all(patterns.as_bytes())
            .await
            .map_err(|_| GIT_ERROR)?;
        let mut out = Vec::new();
        child
            .stdout
            .take()
            .ok_or(GIT_ERROR)?
            .take(max as u64 + 1)
            .read_to_end(&mut out)
            .await
            .map_err(|_| GIT_ERROR)?;
        if out.len() > max {
            return Err(LIMIT);
        }
        let code = child.wait().await.map_err(|_| GIT_ERROR)?.code();
        if code == Some(0) || (args.first() == Some(&"grep") && code == Some(1) && out.is_empty()) {
            Ok(out)
        } else {
            Err(GIT_ERROR)
        }
    })
    .await
    .map_err(|_| "仓库只读检查超时")?
}

pub(super) fn source(path: &str) -> bool {
    if path.len() > 240
        || !path
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '/' | '_' | '.' | '-'))
        || path.split('/').any(|p| {
            p.starts_with('.')
                || p.is_empty()
                || matches!(p, "node_modules" | "vendor" | "target" | "dist" | "build")
        })
    {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    ![
        "secret",
        "credential",
        "password",
        "token",
        "private_key",
        "apikey",
        "api_key",
    ]
    .iter()
    .any(|s| lower.contains(s))
        && !crate::personal::secret(path)
        && matches!(
            lower.rsplit_once('.').map(|(_, s)| s),
            Some(
                "rs" | "ts"
                    | "tsx"
                    | "js"
                    | "jsx"
                    | "py"
                    | "go"
                    | "java"
                    | "kt"
                    | "swift"
                    | "cs"
                    | "cpp"
                    | "c"
                    | "h"
                    | "rb"
                    | "php"
                    | "vue"
            )
        )
}

#[cfg(not(unix))]
pub(super) async fn inspect(_: &Path, _: &str) -> Check<String> {
    Err("当前平台不支持隔离的 Git 只读调查")
}

#[cfg(unix)]
pub(super) async fn inspect(root: &Path, problem: &str) -> Check<String> {
    let canonical = tokio::fs::canonicalize(root).await.map_err(|_| GIT_ERROR)?;
    if canonical != root {
        return Err(GIT_ERROR);
    }
    let source_dir = root.join(".git");
    if !tokio::fs::symlink_metadata(&source_dir)
        .await
        .map_err(|_| GIT_ERROR)?
        .is_dir()
    {
        return Err(GIT_ERROR);
    }
    if tokio::fs::try_exists(root.join(".git/objects/info/alternates"))
        .await
        .map_err(|_| GIT_ERROR)?
    {
        return Err(GIT_ERROR);
    }
    // Expose only the object database and references. Git must not load repository config,
    // includes, index, hooks, attributes from the working directory, or linked worktrees.
    let view = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
        .map_err(|_| GIT_ERROR)?;
    for name in ["HEAD", "refs", "objects", "packed-refs"] {
        let src = source_dir.join(name);
        match tokio::fs::symlink_metadata(&src).await {
            Ok(m) if matches!(name, "objects" | "refs") && m.is_dir() => {}
            Ok(m) if name == "HEAD" && m.is_file() && m.len() <= 1024 => {
                tokio::fs::copy(src, view.path().join(name))
                    .await
                    .map_err(|_| GIT_ERROR)?;
                continue;
            }
            Ok(m) if name == "packed-refs" && m.is_file() => {}
            Err(e) if name == "packed-refs" && e.kind() == std::io::ErrorKind::NotFound => continue,
            _ => return Err(GIT_ERROR),
        }
        tokio::fs::symlink(src, view.path().join(name))
            .await
            .map_err(|_| GIT_ERROR)?;
    }
    let root = view.path();
    let head = git(root, &["rev-parse", "--verify", "HEAD^{commit}"], "", 128).await?;
    let oid = std::str::from_utf8(&head).map_err(|_| GIT_ERROR)?.trim();
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(GIT_ERROR);
    }
    let tree = git(root, &["ls-tree", "-r", "-z", oid], "", 8 * 1024 * 1024).await?;
    let mut files: Vec<_> = tree
        .split(|b| *b == 0)
        .filter_map(|entry| {
            let (meta, path) = std::str::from_utf8(entry).ok()?.split_once('\t')?;
            ((meta.starts_with("100644 blob ") || meta.starts_with("100755 blob ")) && source(path))
                .then_some(path)
        })
        .collect();
    static TERM: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"[A-Za-z0-9_]{3,64}|[\p{Han}]{2,20}").expect("valid search term")
    });
    let mut terms: Vec<_> = TERM
        .find_iter(problem)
        .map(|m| m.as_str())
        .take(8)
        .collect();
    terms.sort_unstable();
    terms.dedup();
    files.sort_by_key(|path| !terms.iter().any(|term| path.contains(term)));
    let total = files.len();
    let mut bytes = 0;
    files.truncate(MAX_FILES);
    files.truncate(
        files
            .iter()
            .take_while(|s| {
                bytes += s.len() + 1;
                bytes <= MAX_ARGS
            })
            .count(),
    );
    let mut hits = Vec::new();
    if !terms.is_empty() && !files.is_empty() {
        let mut args = vec![
            "grep",
            "--no-textconv",
            "--no-color",
            "--threads=1",
            "-I",
            "-n",
            "-z",
            "-F",
            "--only-matching",
            "-f",
            "-",
        ];
        args.extend([oid, "--"]);
        args.extend(&files);
        let result = git(root, &args, &terms.join("\n"), 1024 * 1024).await?;
        for line in result.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            let mut fields = std::str::from_utf8(line)
                .map_err(|_| GIT_ERROR)?
                .split('\0');
            let path = fields
                .next()
                .and_then(|p| p.strip_prefix(oid))
                .and_then(|p| p.strip_prefix(':'))
                .ok_or(GIT_ERROR)?;
            let n = fields
                .next()
                .and_then(|n| n.parse::<u32>().ok())
                .ok_or(GIT_ERROR)?;
            if !source(path) || n == 0 {
                return Err(GIT_ERROR);
            }
            let hit = format!("{path}:{n}");
            if hits.last() != Some(&hit) {
                hits.push(hit);
            }
            if hits.len() == 12 {
                break;
            }
        }
    }
    let findings = if hits.is_empty() {
        "未定位到匹配行，请提供具体函数名、类型名或错误标识。".to_owned()
    } else {
        format!(
            "关键词匹配位置（最多 12 处，需人工核对）：\n{}",
            hits.join("\n")
        )
    };
    Ok(format!(
        "只读调查 HEAD {oid}，候选源码 {total} 个，检索 {} 个。未验证根因，未修改代码或运行测试。\n{findings}",
        if terms.is_empty() { 0 } else { files.len() }
    ))
}
