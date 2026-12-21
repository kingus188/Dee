//! Remote pages can request the native dialog, never switch servers without confirmation.
use crate::{DesktopEvent, policy};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
};
use tao::event_loop::EventLoopProxy;
use url::Url;

const INVALID: &str = "服务器地址无效，请使用 HTTPS 根地址或本机回环地址。";
const FAILED: &str = "未能保存或启动连接，请检查本机权限。";
const CANCEL: &str = "已取消切换服务器。";
static OPEN: AtomicBool = AtomicBool::new(false);

fn location() -> io::Result<PathBuf> {
    Ok(dirs::data_local_dir()
        .ok_or(io::ErrorKind::NotFound)?
        .join("Dee/server-url"))
}
fn parse(input: &str) -> Result<Url, &'static str> {
    if input.is_empty() || input.len() > 2048 || input.chars().any(char::is_control) {
        return Err(INVALID);
    }
    let url = policy::configured_server(|_| Some(input.into()))?;
    if url.port() == Some(0) {
        return Err(INVALID);
    }
    Ok(url)
}
fn read(path: &Path) -> io::Result<Option<Url>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Ok(meta) if meta.is_file() && meta.len() <= 2048 => {}
        _ => return Err(io::ErrorKind::InvalidData.into()),
    }
    parse(&fs::read_to_string(path)?)
        .map(Some)
        .map_err(io::Error::other)
}
pub fn saved() -> io::Result<Option<Url>> {
    read(&location()?)
}

fn save(path: &Path, url: Option<&Url>) -> io::Result<()> {
    let Some(url) = url else {
        return match fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            r => r,
        };
    };
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(url.as_str().as_bytes())?;
    tmp.as_file_mut().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
fn confirm(input: &str) -> Result<(), &'static str> {
    let initial = if input.is_empty() {
        String::new()
    } else {
        parse(input)?.to_string()
    };
    let result=Command::new("/usr/bin/osascript").env_clear().args(["-e",r#"
on run argv
  try
    set answer to display dialog "在新窗口打开并保存服务器地址。请核对域名，远程页面无法使用本机 Agent。选择本机模式可清除已保存的地址。" default answer (item 1 of argv) buttons {"取消", "本机模式", "连接"} default button "连接" cancel button "取消" with title "Dee · 切换服务器" giving up after 90
    if gave up of answer then return ""
    if button returned of answer is "本机模式" then return "local"
    return "url " & (text returned of answer)
  on error number -128
    return ""
  end try
end run"#,"--",&initial]).output().map_err(|_|FAILED)?;
    if !result.status.success() {
        return Err(FAILED);
    }
    let raw = std::str::from_utf8(&result.stdout)
        .map_err(|_| INVALID)?
        .trim_end();
    let url = match raw {
        "" => return Err(CANCEL),
        "local" => None,
        v => Some(parse(v.strip_prefix("url ").ok_or(INVALID)?)?),
    };
    let mut cmd = Command::new(std::env::current_exe().map_err(|_| FAILED)?);
    if let Some(u) = &url {
        cmd.env("ASSISTANT_SERVER_URL", u.as_str());
    } else {
        cmd.arg("--local");
    }
    let path = location().map_err(|_| FAILED)?;
    save(&path, url.as_ref()).map_err(|_| FAILED)?;
    let mut child = cmd
        .stdin(Stdio::null())
        .spawn()
        .map_err(|_| "地址已保存，新窗口启动失败。")?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
pub fn handle(proxy: &EventLoopProxy<DesktopEvent>, server: &Url, uri: &str, body: &str) -> bool {
    let Some(input) = body.strip_prefix("dee-connect\n") else {
        return false;
    };
    if body.len() > 2080 || !policy::allows_navigation(server, uri) {
        return true;
    }
    let proxy = proxy.clone();
    let input = input.to_owned();
    std::thread::spawn(move || {
        let result = if OPEN.swap(true, Ordering::AcqRel) {
            Err("连接设置已打开")
        } else {
            let r = confirm(&input);
            OPEN.store(false, Ordering::Release);
            r
        };
        let response = serde_json::json!({"ok":result.is_ok(),"error":result.err()});
        let _ = proxy.send_event(DesktopEvent::Connection(format!(
            "window.__deeConnection?.({response})"
        )));
    });
    true
}

#[test]
fn saved_server_is_validated_and_clearable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dee/server-url");
    assert_eq!(read(&path).unwrap(), None);
    let url = parse("https://example.test").unwrap();
    save(&path, Some(&url)).unwrap();
    assert_eq!(read(&path).unwrap(), Some(url));
    for invalid in [
        "https://user@example.test",
        "https://example.test/path",
        "http://example.test",
        "https://example.test:0",
        "https://example.test\nother",
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(read(&path).is_err());
    }
    save(&path, None).unwrap();
    assert_eq!(read(&path).unwrap(), None);
}
