use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::{Child, ChildStdout, Command},
    runtime::{Builder, Runtime},
    time::timeout,
};
use url::Url;

const DEMO_AUTH: &str = "DEMO_PASSWORD";

pub struct Server {
    child: Child,
    runtime: Runtime,
}

pub fn start() -> io::Result<(Url, Server)> {
    let desktop = env::current_exe()?;
    let binary = match env::var_os("DEE_SERVER_BIN") {
        Some(path) => PathBuf::from(path),
        None => desktop.with_file_name(format!("dee-server{}", env::consts::EXE_SUFFIX)),
    };
    if !binary.is_absolute() || !binary.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "未找到同目录的 dee-server，请先运行 cargo build -p dee-server 或指定 DEE_SERVER_BIN 绝对路径",
        ));
    }
    let data = dirs::data_local_dir()
        .ok_or_else(|| io::Error::other("无法定位本机数据目录"))?
        .join("Dee/local-server");
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.recursive(true).create(&data)?;
    let mut cmd = command(&binary, &data);
    if let Some(web) = bundled_web(&desktop) {
        if !web.join("index.html").is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Dee.app 缺少内置网页资源",
            ));
        }
        cmd.env("DEE_WEB_DIST", web);
        if env::var_os("DEE_CODEX_BIN").is_none() {
            cmd.env("DEE_CODEX_BIN", desktop.with_file_name("codex"));
        }
    }
    #[cfg(target_os = "macos")]
    if bundled_web(&desktop).is_none() && env::var_os("DEE_WEB_DIST").is_none() {
        // The privileged development page must not come from an arbitrary launch directory.
        cmd.env(
            "DEE_WEB_DIST",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/web/dist"),
        );
    }
    launch(cmd, Duration::from_secs(20))
}

pub fn bundled_web(desktop: &Path) -> Option<PathBuf> {
    let bin = desktop.parent()?;
    bin.ends_with("Contents/MacOS")
        .then(|| bin.with_file_name("Resources").join("web"))
}

fn command(binary: &Path, data: &Path) -> Command {
    let mut cmd = Command::new(binary);
    // Both authentication overrides make dee-server bind all interfaces.
    cmd.env_remove("AUTH_DISABLED")
        .env_remove(DEMO_AUTH)
        .env("PI_OFFLINE", "1")
        .env_remove("NODE_ENV")
        .env_remove("DATABASE_URL")
        .env_remove("PEER_TOKEN")
        .env_remove("MATERIALS_ROOT")
        .env_remove("INVESTIGATE_REPOS")
        .env_remove("TEAMS_WECHAT_RECIPIENT")
        .env_remove("OBSIDIAN_ROOT")
        .env_remove("OBSIDIAN_ALLOW")
        .env("HOST", "127.0.0.1")
        .env("PORT", "0")
        .env("DATA_DIR", data)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    cmd
}

async fn ready(stdout: &mut ChildStdout) -> io::Result<Url> {
    let mut reader = BufReader::new(stdout.take(64 * 1024));
    let mut line = String::new();
    while reader.read_line(&mut line).await? > 0 {
        if !line.ends_with('\n') {
            break;
        }
        if line.contains(" listening on ") {
            return listening_url(line.trim_end_matches(['\r', '\n']))
                .ok_or_else(|| io::Error::other("本机服务监听地址不安全或格式错误"));
        }
        line.clear();
    }
    Err(io::Error::other(
        "dee-server 未报告监听地址，请检查模型配置及数据目录是否已被占用",
    ))
}

fn listening_url(line: &str) -> Option<Url> {
    let port = line.strip_prefix("Dee listening on http://127.0.0.1:")?;
    let number = port.parse::<u16>().ok()?;
    if number == 0 || number.to_string() != port {
        return None;
    }
    Url::parse(&format!("http://127.0.0.1:{number}/")).ok()
}

fn launch(mut cmd: Command, deadline: Duration) -> io::Result<(Url, Server)> {
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let child = runtime.block_on(async { cmd.spawn() })?;
    let mut server = Server { child, runtime };
    let stdout = server.child.stdout.as_mut().expect("piped stdout");
    let url = server.runtime.block_on(async {
        tokio::select! {
            result = timeout(deadline, ready(stdout)) => result
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "本机 dee-server 启动超时"))?,
            signal = shutdown_signal() => {
                signal?;
                Err(io::Error::new(io::ErrorKind::Interrupted, "本机服务启动已取消"))
            }
        }
    })?;
    Ok((url, server))
}

impl Server {
    #[cfg(target_os = "macos")]
    pub fn handle(&self) -> tokio::runtime::Handle {
        self.runtime.handle().clone()
    }

    pub fn monitor(&mut self, stopped: impl FnOnce(bool) + Send + 'static) {
        let mut stdout = self.child.stdout.take().expect("piped stdout");
        self.runtime.spawn(async move {
            let mut sink = tokio::io::sink();
            let failed = tokio::select! {
                _ = tokio::io::copy(&mut stdout, &mut sink) => true,
                signal = shutdown_signal() => signal.is_err(),
            };
            stopped(failed);
        });
    }
}

async fn shutdown_signal() -> io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

impl Drop for Server {
    fn drop(&mut self) {
        // Stop in-flight Codex workers in the child's private process group as well.
        #[cfg(unix)]
        if let Some(id) = self.child.id() {
            use nix::{
                errno::Errno,
                sys::signal::{Signal, killpg},
                unistd::Pid,
            };
            if let Err(err) = killpg(Pid::from_raw(id as i32), Signal::SIGTERM)
                && err != Errno::ESRCH
            {
                eprintln!("无法终止本机服务进程组：{err}");
            }
        }
        if let Err(err) = self.runtime.block_on(self.child.kill()) {
            eprintln!("无法回收本机服务：{err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, sync::mpsc};

    #[test]
    fn bundled_ui_is_relative_to_executable_not_working_directory() {
        let app = Path::new("/Applications/Dee Canary.app/Contents");
        assert_eq!(
            bundled_web(&app.join("MacOS/dee-desktop")),
            Some(app.join("Resources/web"))
        );
        assert_eq!(bundled_web(Path::new("target/release/dee-desktop")), None);
    }

    #[test]
    fn requires_exact_ipv4_loopback_and_nonzero_port() {
        for target in [
            "http://0.0.0.0:8000",
            "http://localhost:8000",
            "http://127.0.0.1.evil.test:8000",
            "http://127.0.0.1:0",
            "http://127.0.0.1:65536",
            "http://127.0.0.1:80/",
            "http://127.0.0.1:8080@evil.test",
            "https://127.0.0.1:443",
        ] {
            assert!(listening_url(&format!("Dee listening on {target}")).is_none());
        }
    }

    #[test]
    fn local_process_lifecycle() {
        // The test binary doubles as a loopback-only child without initializing Tao.
        if let Ok(mode) = env::var("DEE_TEST_CHILD_MODE") {
            assert_eq!(env::var("HOST").unwrap(), "127.0.0.1");
            assert_eq!(env::var("PORT").unwrap(), "0");
            assert_eq!(env::var("PI_OFFLINE").unwrap(), "1");
            assert_eq!(env::var_os("DATA_DIR"), env::var_os("DEE_TEST_DIR"));
            for key in ["AUTH_DISABLED", DEMO_AUTH, "NODE_ENV", "DATABASE_URL"] {
                assert!(env::var_os(key).is_none());
            }
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            if mode != "silent" {
                println!(
                    "\nDee listening on http://{}",
                    listener.local_addr().unwrap()
                );
            }
            if mode != "exit" {
                std::thread::sleep(Duration::from_secs(15));
            }
            return;
        }

        let data = tempfile::tempdir().unwrap();
        let child = |mode: &str| {
            let mut cmd = command(&env::current_exe().unwrap(), data.path());
            cmd.args([
                "--exact",
                "local::tests::local_process_lifecycle",
                "--nocapture",
            ])
            .env("DEE_TEST_CHILD_MODE", mode)
            .env("DEE_TEST_DIR", data.path());
            for key in ["AUTH_DISABLED", DEMO_AUTH, "DATABASE_URL"] {
                assert!(
                    cmd.as_std()
                        .get_envs()
                        .any(|(name, value)| name == key && value.is_none())
                );
            }
            cmd
        };
        let deadline = Duration::from_secs(5);
        let (url, server) = launch(child("run"), deadline).unwrap();
        let address = url.socket_addrs(|| None).unwrap()[0];
        assert!(address.ip().is_loopback());
        assert!(TcpListener::bind(address).is_err());
        drop(server);
        TcpListener::bind(address).expect("server still listening after drop");

        let (_, mut server) = launch(child("exit"), deadline).unwrap();
        let (send, recv) = mpsc::channel();
        server.monitor(move |failed| send.send(failed).unwrap());
        assert!(recv.recv_timeout(deadline).unwrap());
        assert!(
            matches!(launch(child("silent"), Duration::from_millis(150)),
            Err(err) if err.kind() == io::ErrorKind::TimedOut)
        );
        let missing = command(&data.path().join("missing"), data.path());
        assert!(matches!(launch(missing, deadline),
            Err(err) if err.kind() == io::ErrorKind::NotFound));
    }
}
