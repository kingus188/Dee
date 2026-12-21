use std::path::Path;

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod sandbox;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod snapshot;
#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests;

const UNAVAILABLE: &str = "无法安全启动隔离测试";
const INVALID: &str = "不支持此测试命令或参数";

fn arguments(command: &str) -> Result<Vec<&str>, String> {
    if command.len() > 1024
        || !command
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b" _./-+=:@".contains(&c))
    {
        return Err(INVALID.into());
    }
    let mut args: Vec<_> = command.split_ascii_whitespace().collect();
    let Some(program) = args.first_mut() else {
        return Err(INVALID.into());
    };
    *program = program
        .strip_prefix("/usr/bin/")
        .or_else(|| program.strip_prefix("/bin/"))
        .unwrap_or(program);
    if args.len() > 64
        || args
            .iter()
            .any(|s| s.starts_with('/') || s.split('/').any(|part| part == ".."))
    {
        return Err(INVALID.into());
    }
    let valid = match args.as_slice() {
        ["true" | "false"] => true,
        [
            "test" | "grep" | "cmp" | "diff" | "cat" | "echo" | "sleep",
            _,
            ..,
        ] => true,
        ["python3", "-m", "unittest" | "pytest", ..] => true,
        ["python3" | "perl", file, ..] => !file.starts_with('-'),
        ["node", "--test", ..] => true,
        ["node", file, ..] => !file.starts_with('-'),
        ["pytest", ..] => true,
        [
            "npm" | "yarn" | "pnpm" | "cargo" | "go" | "make",
            "test",
            ..,
        ] => true,
        _ => false,
    };
    if !valid {
        return Err(INVALID.into());
    }
    Ok(args)
}

pub(super) async fn run(dir: &Path, command: &str) -> Result<String, String> {
    let args = arguments(command)?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let source = dir.to_owned();
        let copy = tokio::task::spawn_blocking(move || snapshot::copy(&source))
            .await
            .map_err(|_| UNAVAILABLE)?
            .map_err(|_| "无法安全复制待测试源码")?;
        let result =
            sandbox::execute(copy.path(), &args, std::time::Duration::from_secs(300)).await;
        copy.close().map_err(|_| "隔离测试目录清理失败")?;
        result
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (dir, args);
        Err(UNAVAILABLE.into())
    }
}
