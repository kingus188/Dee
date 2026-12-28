use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
};

const LIMIT: u64 = 1024 * 1024;
const SELECT: &str = "请选择不超过 1 MiB 的普通文件，不能是符号链接或隐藏文件";
const SAVE: &str = "无法保存结果，请选择新文件名并检查写入权限";
const VERIFY: &str = "结果文件校验失败";

async fn pick(save: bool) -> Result<Option<PathBuf>> {
    let dialog = if save {
        r#"choose file name with prompt "保存 Dee 协作结果（不会覆盖已有文件）" default name "Dee result""#
    } else {
        r#"choose file with prompt "将选中文件发送到已配对的 Dee 服务器。请勿选择含有个人凭据的文件。""#
    };
    let output=timeout(Duration::from_secs(120),Command::new("/usr/bin/osascript").env_clear().kill_on_drop(true)
        .args(["-e",&format!("try\nreturn POSIX path of ({dialog})\non error number -128\nreturn \"\"\nend try")]).output()).await
        .map_err(|_|"选择文件超时")?.map_err(|_|"无法打开文件选择窗口")?;
    if !output.status.success() {
        return Err("文件选择失败");
    }
    let raw = std::str::from_utf8(&output.stdout)
        .map_err(|_| INVALID)?
        .strip_suffix('\n')
        .ok_or(INVALID)?;
    if raw.is_empty() {
        return Ok(None);
    }
    let path = Path::new(raw);
    if !path.is_absolute()
        || raw.chars().any(char::is_control)
        || path
            .file_name()
            .is_none_or(|s| s.as_encoded_bytes().starts_with(b"."))
    {
        return Err(SELECT);
    }
    Ok(Some(path.to_path_buf()))
}

fn selection(path: &Path, task: &str, node: &str) -> Result<Value> {
    if path.canonicalize().as_deref().ok() != Some(path) {
        return Err(SELECT);
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.starts_with('.') && !n.contains('\\') && n.encode_utf16().count() <= 255)
        .ok_or(SELECT)?;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| SELECT)?;
    let before = file.metadata().map_err(|_| SELECT)?;
    if !before.is_file() || before.len() > LIMIT {
        return Err(SELECT);
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| SELECT)?;
    let after = file.metadata().map_err(|_| SELECT)?;
    if before.len() != bytes.len() as u64
        || after.len() != before.len()
        || before.modified().map_err(|_| SELECT)? != after.modified().map_err(|_| SELECT)?
    {
        return Err(SELECT);
    }
    Ok(
        json!({"id":Uuid::new_v4().to_string(),"taskId":task,"deviceId":node,"name":name,"size":bytes.len(),
        "mimeType":"application/octet-stream","sha256":format!("{:x}",Sha256::digest(&bytes)),"data":STANDARD.encode(&bytes)}),
    )
}
fn verified(item: &Value, task: &str, file: &str, node: &str) -> Result<Vec<u8>> {
    let data = item["data"]
        .as_str()
        .filter(|s| s.len() <= 1398104)
        .ok_or(VERIFY)?;
    let bytes = STANDARD.decode(data).map_err(|_| VERIFY)?;
    if item["id"] != file
        || item["taskId"] != task
        || item["deviceId"] != node
        || bytes.len() as u64 > LIMIT
        || item["size"] != bytes.len()
        || item["sha256"] != format!("{:x}", Sha256::digest(&bytes))
    {
        return Err(VERIFY);
    }
    Ok(bytes)
}
fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or(SAVE)?).map_err(|_| SAVE)?;
    temp.write_all(bytes).map_err(|_| SAVE)?;
    temp.as_file().sync_all().map_err(|_| SAVE)?;
    temp.persist_noclobber(path).map_err(|_| SAVE)?;
    Ok(())
}
impl Peer {
    pub(super) async fn files(&self, op: &str, args: &str) -> Reply {
        let (id, file) = args.split_once('\n').unwrap_or((args, ""));
        if !valid_uuid(id)
            || !self.snapshot.lock().unwrap()["jobs"]
                .as_array()
                .is_some_and(|a| {
                    a.iter().any(|j| {
                        j["id"] == id
                            && j["source"] == "server"
                            && j["target"] == self.node
                            && matches!(text(&j["status"]), "done" | "failed")
                    })
                })
        {
            return Err(EXPIRED);
        }
        let endpoint = format!("tasks/{id}/artifacts");
        match op {
            "peerFiles" => {
                let mut response = self.request(&endpoint, None).await?;
                let items = response["items"].as_array_mut().ok_or(INVALID)?;
                for item in items.iter_mut() {
                    if !valid_uuid(text(&item["id"]))
                        || item["taskId"] != id
                        || item["deviceId"] != self.node
                    {
                        return Err(VERIFY);
                    }
                    item["downloadUrl"] = json!("");
                }
                return serde_json::to_string(items).map_err(|_| INVALID);
            }
            "peerShare" => {
                if let Some(path) = pick(false).await? {
                    let upload = selection(&path, id, &self.node)?;
                    let result = self.request(&endpoint, Some(&upload)).await?;
                    if result["item"]["id"] != upload["id"]
                        || result["item"]["sha256"] != upload["sha256"]
                    {
                        return Err(VERIFY);
                    }
                }
            }
            "peerSave" if valid_uuid(file) => {
                let item = self.request(&format!("{endpoint}/{file}"), None).await?;
                let bytes = verified(&item["item"], id, file, &self.node)?;
                if let Some(path) = pick(true).await? {
                    save(&path, &bytes)?
                }
            }
            _ => return Err(INVALID),
        }
        Ok(String::new())
    }
}
#[test]
fn only_selected_regular_files_and_verified_non_overwriting_downloads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("result.txt");
    save(&path, b"abc").unwrap();
    assert!(save(&path, b"overwrite").is_err());
    let mut file = selection(&path, "task", "node").unwrap();
    let id = file["id"].as_str().unwrap().to_owned();
    assert_eq!(verified(&file, "task", &id, "node").unwrap(), b"abc");
    assert!(verified(&file, "other", &id, "node").is_err());
    file["data"] = json!("YWJk");
    assert!(verified(&file, "task", &id, "node").is_err());
    let link = path.with_extension("link");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(selection(&link, "task", "node").is_err());
    fs::File::create(&path).unwrap().set_len(LIMIT + 1).unwrap();
    assert!(selection(&path, "task", "node").is_err());
}
