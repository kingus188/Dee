use super::*;
use std::{fs, os::unix::fs::symlink};
use tempfile::tempdir;

#[test]
fn only_literal_test_arguments() {
    for good in [
        "test -f src/demo.rs",
        "/usr/bin/true",
        "grep -q word code.py",
        "python3 -m unittest discover",
        "npm test",
        "cargo test --offline",
        "node --test test.js",
    ] {
        assert!(arguments(good).is_ok(), "{good}");
    }
    for bad in [
        "",
        " ",
        "test -f /file",
        "test -r ../../file",
        "true\nfalse",
        "echo $(true)",
        "test x;false",
        "false || true",
        "echo hi > touched",
        "test x&&true",
        "sh -c true",
        "/tmp/true",
        "./true",
        "env true",
        "python3 -c exec",
        "npm install",
        "perl -e exit",
        "echo \x60date\x60",
        "test #",
    ] {
        assert!(arguments(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn rejects_links_and_special_entries_before_starting() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let outside = dir.path().join("outside");
    fs::write(&outside, b"fixture").unwrap();
    let entry = source.join("file");
    symlink(&outside, &entry).unwrap();
    assert!(snapshot::copy(&source).is_err());
    fs::remove_file(&entry).unwrap();
    fs::hard_link(&outside, &entry).unwrap();
    assert!(snapshot::copy(&source).is_err());
    fs::remove_file(&entry).unwrap();
    fs::create_dir(source.join(".git")).unwrap();
    assert!(run(&source, "true").await.is_err());
    assert_eq!(fs::read(outside).unwrap(), b"fixture");
}

#[tokio::test]
async fn reports_only_status_and_never_falls_back() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/demo.rs"), "fixture text").unwrap();
    let result = run(dir.path(), "test -f src/demo.rs").await;
    #[cfg(target_os = "linux")]
    if !Path::new("/usr/bin/bwrap").is_file() {
        assert_eq!(result.unwrap_err(), UNAVAILABLE);
        return;
    }
    assert_eq!(result.unwrap(), "隔离测试通过（退出码 0）");
    assert_eq!(
        run(dir.path(), "false").await.unwrap_err(),
        "隔离测试失败（退出码 1）"
    );
    assert_eq!(
        run(dir.path(), "cat src/demo.rs").await.unwrap(),
        "隔离测试通过（退出码 0）"
    );
    assert_eq!(
        run(dir.path(), "echo privacy;true").await.unwrap_err(),
        INVALID
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn synthetic_test_cannot_reach_host_or_escape_the_group() {
    let base = tempdir().unwrap();
    let dir = base.path().join("source");
    fs::create_dir(&dir).unwrap();
    let outside = base.path().canonicalize().unwrap().join("sentinel");
    fs::write(&outside, b"outside fixture").unwrap();
    let net = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    net.set_nonblocking(true).unwrap();
    let probe = r#"
import os,sys,socket
outside=OUTSIDE
assert not (set(os.environ)-{'HOME','TMPDIR','PATH','LC_CTYPE'})
assert os.getenv('HOME')==os.getcwd()
def denied(fn):
    try:
        fn()
    except OSError:
        return
    raise AssertionError('unexpected success')
denied(lambda:open(outside,'rb'))
denied(lambda:open(outside,'ab'))
denied(lambda:open(outside+'.other','wb'))
denied(lambda:socket.create_connection(('127.0.0.1',PORT),timeout=1))
denied(lambda:os.posix_spawn(sys.executable,[sys.executable,'-c','pass'],{},setsid=True))
with open('mutated','w') as f:
    f.write('fixture')
os.unlink('probe.py')
print('must not be returned')
print('also private',file=sys.stderr)
"#
    .replace("OUTSIDE", &serde_json::json!(outside).to_string())
    .replace("PORT", &net.local_addr().unwrap().port().to_string());
    fs::write(dir.join("probe.py"), &probe).unwrap();
    let result = run(&dir, "python3 probe.py").await;
    assert_eq!(fs::read_to_string(dir.join("probe.py")).unwrap(), probe);
    assert!(!dir.join("mutated").exists());
    assert_eq!(fs::read(&outside).unwrap(), b"outside fixture");
    assert!(!outside.with_extension("other").exists());
    assert_eq!(
        net.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(result.unwrap(), "隔离测试通过（退出码 0）");
    fs::write(
        dir.join("fail.py"),
        "import sys\nprint('private',file=sys.stderr)\nsys.exit(37)",
    )
    .unwrap();
    assert_eq!(
        run(&dir, "python3 fail.py").await.unwrap_err(),
        "隔离测试失败（退出码 37）"
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn timeout_and_drop_stop_running_tests() {
    use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
    use std::time::Duration;
    let dir = tempdir().unwrap();
    let args = arguments("sleep 30").unwrap();
    let timed = sandbox::execute(dir.path(), &args, Duration::from_millis(120)).await;
    assert_eq!(timed.unwrap_err(), "隔离测试超时");
    fs::write(
        dir.path().join("wait.py"),
        "import os,time\nwith open('pid','w') as f:f.write(str(os.getpid()))\ntime.sleep(30)",
    )
    .unwrap();
    let args = arguments("python3 wait.py").unwrap();
    let mut future = Box::pin(sandbox::execute(dir.path(), &args, Duration::from_secs(60)));
    let pid = tokio::select! {
        result=&mut future=>panic!("test stopped prematurely: {result:?}"),
        pid=tokio::time::timeout(Duration::from_secs(5),async {
            loop{
                if let Some(id)=fs::read_to_string(dir.path().join("pid")).ok().and_then(|s|s.parse().ok()){break Pid::from_raw(id);}
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })=>pid.unwrap()
    };
    assert!(kill(pid, None).is_ok());
    drop(future);
    tokio::time::timeout(Duration::from_secs(3), async {
        while kill(pid, None) != Err(Errno::ESRCH) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}
