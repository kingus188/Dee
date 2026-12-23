use super::{Agent, INVALID, Reply};
use serde_json::Value;
use std::{
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    time::Duration,
};
use tokio::{process::Command, time::timeout};

pub(super) fn document(a: &Agent, input: &str) -> Result<(PathBuf, bool), &'static str> {
    let v: Value = serde_json::from_str(input).map_err(|_| INVALID)?;
    let raw = v["path"].as_str().ok_or(INVALID)?;
    if v.as_object().is_none_or(|o| o.len() != 1)
        || raw.is_empty()
        || raw.len() > 8192
        || raw.contains(char::is_control)
        || raw.contains([':', '\\'])
        || raw.starts_with("//")
    {
        return Err(INVALID);
    }
    let root = Path::new(&a.store.active().workspace);
    let requested = if let Some(rest) = raw.strip_prefix("~/") {
        a.home.join(rest)
    } else {
        root.join(raw)
    };
    let mut current = root.to_path_buf();
    let mut dir = false;
    for part in requested
        .strip_prefix(root)
        .map_err(|_| INVALID)?
        .components()
    {
        let Component::Normal(name) = part else {
            return Err(INVALID);
        };
        if name.as_encoded_bytes().starts_with(b".") {
            return Err(INVALID);
        }
        current.push(name);
        let meta = current
            .symlink_metadata()
            .map_err(|_| "文件不存在或不可访问")?;
        dir = meta.is_dir();
        if dir {
            continue;
        }
        let ext = current
            .extension()
            .and_then(|s| s.to_str())
            .ok_or(INVALID)?
            .to_ascii_lowercase();
        if !meta.is_file()
            || meta.permissions().mode() & 0o111 != 0
            || !matches!(
                ext.as_str(),
                "md" | "markdown"
                    | "txt"
                    | "pdf"
                    | "doc"
                    | "docx"
                    | "xlsx"
                    | "xls"
                    | "ppt"
                    | "pptx"
                    | "csv"
                    | "tsv"
                    | "json"
                    | "xml"
                    | "yaml"
                    | "yml"
                    | "rtf"
                    | "odt"
                    | "ods"
                    | "odp"
                    | "html"
                    | "htm"
                    | "epub"
                    | "drawio"
                    | "ipynb"
                    | "png"
                    | "jpg"
                    | "jpeg"
                    | "gif"
                    | "webp"
                    | "svg"
                    | "heic"
                    | "mp3"
                    | "wav"
                    | "m4a"
                    | "mp4"
                    | "mov"
            )
        {
            return Err(INVALID);
        }
    }
    if current == root || current.canonicalize().as_ref().ok() != Some(&current) {
        return Err(INVALID);
    }
    Ok((current, dir))
}

pub(super) async fn open(path: PathBuf, dir: bool) -> Reply {
    let mut cmd = Command::new("/usr/bin/open");
    cmd.env_clear().kill_on_drop(true);
    if dir {
        cmd.args(["-b", "com.apple.finder"]);
    }
    if timeout(Duration::from_secs(10), cmd.arg(path).output())
        .await
        .is_ok_and(|result| result.is_ok_and(|o| o.status.success()))
    {
        Ok(String::new())
    } else {
        Err("系统无法打开文件")
    }
}
