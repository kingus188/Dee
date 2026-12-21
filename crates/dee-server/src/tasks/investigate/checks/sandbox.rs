use super::UNAVAILABLE;
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    time::timeout,
};

const PATH: &str = "/usr/bin:/bin";

fn executable(name: &str) -> Result<PathBuf, String> {
    #[cfg(target_os = "macos")]
    if name == "python3" {
        // The /usr/bin shim can launch an installer. Invoke the system CLI runtime directly.
        let base =
            Path::new("/Library/Developer/CommandLineTools/Library/Frameworks/Python3.framework");
        return base
            .join("Versions/Current/Resources/Python.app/Contents/MacOS/Python")
            .canonicalize()
            .ok()
            .filter(|p| p.starts_with(base) && p.is_file())
            .ok_or_else(|| UNAVAILABLE.into());
    }
    ["/usr/bin", "/bin"]
        .into_iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|p| p.is_file())
        .ok_or_else(|| UNAVAILABLE.into())
}

#[cfg(target_os = "macos")]
fn isolated(work: &Path, program: &Path) -> Command {
    // No process-fork grant: tests cannot detach from the process group on Darwin.
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    cmd.env_clear()
        .env("PATH", PATH)
        .env("HOME", work)
        .env("TMPDIR", work)
        .arg("-D")
        .arg(format!("WORK={}", work.display()))
        .arg("-D")
        .arg(format!("PROGRAM={}", program.display()))
        .args(["-p", include_str!("macos.sb")])
        .arg(program);
    cmd
}

#[cfg(target_os = "linux")]
pub(super) fn bubblewrap(work: &Path, program: &Path) -> Command {
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.env_clear().args([
        "--die-with-parent",
        "--new-session",
        "--unshare-user",
        "--disable-userns",
        "--unshare-pid",
        "--unshare-net",
        "--unshare-ipc",
        "--unshare-uts",
        "--cap-drop",
        "ALL",
        "--clearenv",
        "--setenv",
        "PATH",
        PATH,
        "--setenv",
        "HOME",
        "/work",
        "--setenv",
        "TMPDIR",
        "/tmp",
        "--tmpfs",
        "/tmp",
        "--dev",
        "/dev",
    ]);
    // Never bind /, /etc, /home, /run, the host /proc or the server's working directory.
    for dir in [
        "/usr/bin",
        "/bin",
        "/lib",
        "/lib64",
        "/usr/lib",
        "/usr/lib64",
        "/usr/share/nodejs",
    ] {
        if Path::new(dir).is_dir() {
            cmd.args(["--ro-bind", dir, dir]);
        }
    }
    cmd.arg("--bind")
        .arg(work)
        .args(["/work", "--chdir", "/work", "--"])
        .arg(program);
    cmd
}

struct Running(Child);

impl Running {
    fn stop(&mut self) {
        if let Some(id) = self.0.id()
            && killpg(Pid::from_raw(id as i32), Signal::SIGKILL).is_err()
            && self.0.start_kill().is_err()
        {
            eprintln!("无法确认隔离测试进程已停止");
        }
    }

    fn launch(dir: &Path, args: &[&str]) -> Result<Self, String> {
        let work = dir.canonicalize().map_err(|_| UNAVAILABLE)?;
        let program = executable(args[0])?;
        #[cfg(target_os = "linux")]
        let mut cmd = bubblewrap(&work, &program);
        #[cfg(target_os = "macos")]
        let mut cmd = isolated(&work, &program);
        let child = cmd
            .args(&args[1..])
            .current_dir(work)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| UNAVAILABLE)?;
        Ok(Self(child))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) async fn execute(dir: &Path, args: &[&str], limit: Duration) -> Result<String, String> {
    let mut child = Running::launch(dir, args)?;
    let status = match timeout(limit, child.0.wait()).await {
        Ok(result) => result.map_err(|_| UNAVAILABLE)?,
        Err(_) => {
            child.stop();
            timeout(Duration::from_secs(3), child.0.wait())
                .await
                .map_err(|_| "隔离测试进程清理超时")?
                .map_err(|_| "隔离测试进程清理失败")?;
            return Err("隔离测试超时".into());
        }
    };
    match status.code() {
        Some(0) => Ok("隔离测试通过（退出码 0）".into()),
        Some(code) => Err(format!("隔离测试失败（退出码 {code}）")),
        None => Err("隔离测试异常终止".into()),
    }
}
