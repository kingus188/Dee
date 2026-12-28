use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const MB: usize = 1024 * 1024;
const XML_LIMIT: usize = 2 * MB;
const DOC_LIMIT: usize = 100_000;
const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
const TEXT: &str = "txt md markdown csv tsv json jsonl yaml yml xml html htm css js mjs cjs ts tsx jsx py go rs java kt swift c h cpp hpp cs rb php sh zsh bash sql toml ini conf log srt vtt";

pub(crate) fn valid_image(mime: &str, bytes: &[u8]) -> bool {
    let size = bytes.len();
    match mime {
        "image/png" => size > 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => size > 3 && bytes.starts_with(&[255, 216, 255]),
        "image/webp" => size > 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP",
        "image/gif" => size > 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")),
        _ => false,
    }
}

pub fn parse(body: &Value) -> Result<(Vec<Value>, Vec<Value>), String> {
    let mut summaries = Vec::new();
    let mut parts = Vec::new();
    if body["attachments"].is_null() {
        return Ok((summaries, parts));
    }
    let files = body["attachments"]
        .as_array()
        .ok_or("attachments 必须是数组")?;
    if files.len() > 5 {
        return Err("一次最多上传 5 个附件".into());
    }
    let mut uploads = Vec::new();
    let mut total = 0;
    for item in files {
        let raw = item["name"]
            .as_str()
            .unwrap_or_default()
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default();
        let clean: String = raw
            .chars()
            .filter(|c| !c.is_control() && !matches!(c, '"' | '<' | '>'))
            .collect();
        let name: String = clean.trim().chars().take(100).collect();
        if name.is_empty() {
            return Err("附件缺少文件名".into());
        }
        let mime = item["mimeType"]
            .as_str()
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if mime.len() > 128
            || !mime
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/!#$&^_.+-".contains(&c))
        {
            return Err(format!("附件「{name}」类型无效"));
        }
        let data = item["data"].as_str().unwrap_or_default();
        if data.len() > (10 * MB).div_ceil(3) * 4 {
            return Err("附件总大小超过 10MB".into());
        }
        let bytes = STANDARD
            .decode(data)
            .ok()
            .filter(|b| !b.is_empty())
            .ok_or_else(|| format!("附件「{name}」不是合法的 base64 数据"))?;
        total += bytes.len();
        if total > 10 * MB {
            return Err("附件总大小超过 10MB".into());
        }
        uploads.push((name, mime, bytes, data));
    }

    let mut image_index = 0;
    let mut extracted = 0;
    for (name, mut mime, bytes, data) in uploads {
        let size = bytes.len();
        let ext = name
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .unwrap_or_default();
        let pdf = ext == "pdf" || mime == "application/pdf";
        let docx = ext == "docx" || mime == DOCX;
        if size > 5 * MB {
            return Err(format!("附件「{name}」超过 5MB"));
        }
        let text = if pdf || docx {
            mime = if pdf { "application/pdf" } else { DOCX }.into();
            let text = document(&bytes, &name, pdf).map_err(|e| format!("附件「{name}」{e}"))?;
            extracted += text.encode_utf16().count();
            if extracted > DOC_LIMIT {
                return Err("附件提取总长度超过 100000 字符".into());
            }
            Some(text)
        } else if mime.starts_with("image/") {
            if !matches!(
                mime.as_str(),
                "image/png" | "image/jpeg" | "image/webp" | "image/gif"
            ) {
                return Err(format!("暂不支持附件「{name}」这种图片"));
            }
            if !valid_image(&mime, &bytes) {
                return Err(format!("附件「{name}」的内容和 {mime} 不符"));
            }
            None
        } else if mime.starts_with("text/") || TEXT.split_whitespace().any(|s| s == ext) {
            if size > 200 * 1024 {
                return Err(format!("文本文件「{name}」超过 200KB"));
            }
            if !mime.starts_with("text/") {
                mime = "text/plain".into();
            }
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| format!("附件「{name}」不是 UTF-8 文本"))?;
            if text.contains('\0') {
                return Err(format!("附件「{name}」不是文本文件"));
            }
            Some(text.strip_prefix('\u{feff}').unwrap_or(text).to_owned())
        } else {
            return Err(format!(
                "暂不支持附件「{name}」，目前支持 PNG/JPEG/WebP/GIF、文本、PDF 和 DOCX"
            ));
        };
        let head = format!(r#"<附件 name="{name}" type="{mime}" size="{size}""#);
        if let Some(text) = text {
            summaries.push(json!({"kind":"text","name":name,"mimeType":mime,"size":size}));
            parts.push(json!({"type":"text","text":format!("{head}>\n{text}\n</附件>")}));
        } else {
            summaries.push(
                json!({"kind":"image","name":name,"mimeType":mime,"size":size,"index":image_index}),
            );
            image_index += 1;
            parts.push(json!({"type":"text","text":format!("{head}/>")}));
            parts.push(json!({"type":"image","mimeType":mime,"data":data}));
        }
    }
    Ok((summaries, parts))
}

const STYLESHEET: &str = r#"<?xml version="1.0"?><xsl:stylesheet version="1.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:s="http://purl.oclc.org/ooxml/wordprocessingml/main"><xsl:output method="text" encoding="UTF-8"/><xsl:param name="name"/><xsl:template match="/"><xsl:for-each select="//w:p|//s:p"><xsl:if test=".//w:t[normalize-space(.)!=''] or .//s:t[normalize-space(.)!='']"><xsl:text>[</xsl:text><xsl:value-of select="$name"/><xsl:text> · 第 </xsl:text><xsl:value-of select="position()"/><xsl:text> 段]&#10;</xsl:text><xsl:apply-templates select="node()" mode="inline"/><xsl:text>&#10;&#10;</xsl:text></xsl:if></xsl:for-each></xsl:template><xsl:template match="w:t|s:t" mode="inline"><xsl:value-of select="."/></xsl:template><xsl:template match="w:tab|s:tab" mode="inline"><xsl:text>&#9;</xsl:text></xsl:template><xsl:template match="w:br|w:cr|s:br|s:cr" mode="inline"><xsl:text>&#10;</xsl:text></xsl:template><xsl:template match="w:p|s:p|text()" mode="inline"/></xsl:stylesheet>"#;
const INVALID: &str = "解析失败，文件畸形、加密或解析器异常";
const IO_ERROR: &str = "临时文件处理失败";

fn run(
    dir: &Path,
    exe: &str,
    args: &[&str],
    deadline: Instant,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let mut child = Command::new(exe)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!("解析器缺少 {exe}")
            } else {
                INVALID.into()
            }
        })?;
    let pipe = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        pipe.take(limit as u64 + 1).read_to_end(&mut buf)?;
        Ok::<_, std::io::Error>(buf)
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(if result.is_err() {
                    INVALID
                } else {
                    "解析超时"
                });
            }
        }
    };
    let data = reader.join().map_err(|_| INVALID)?.map_err(|_| INVALID)?;
    if data.len() > limit {
        return Err("提取长度超过限制".into());
    }
    if !status?.success() {
        return Err(INVALID.into());
    }
    Ok(data)
}

fn document(bytes: &[u8], name: &str, pdf: bool) -> Result<String, String> {
    if pdf {
        if !bytes.starts_with(b"%PDF-") {
            return Err("不是有效 PDF".into());
        }
        if bytes.windows(8).any(|w| w == b"/Encrypt") {
            return Err("为加密 PDF，暂不支持".into());
        }
    } else {
        validate_zip(bytes)?;
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let tmp = builder.tempdir().map_err(|_| IO_ERROR)?;
    let dir = tmp.path();
    let put =
        |path: &str, contents: &[u8]| fs::write(dir.join(path), contents).map_err(|_| IO_ERROR);
    let text = if pdf {
        put("document.pdf", bytes)?;
        let exe = if Path::new("/opt/homebrew/bin/pdftotext").exists() {
            "/opt/homebrew/bin/pdftotext"
        } else {
            "pdftotext"
        };
        let raw = run(
            dir,
            exe,
            &["-enc", "UTF-8", "-layout", "document.pdf", "-"],
            deadline,
            DOC_LIMIT * 4,
        )?;
        std::str::from_utf8(&raw)
            .map_err(|_| INVALID)?
            .split('\x0c')
            .enumerate()
            .filter(|(_, page)| !page.trim().is_empty())
            .map(|(i, page)| format!("[{name} · 第 {} 页]\n{}", i + 1, page.trim()))
            .collect::<Vec<_>>()
            .join("\n\n")
    } else {
        put("document.docx", bytes)?;
        let xml = run(
            dir,
            "/usr/bin/unzip",
            &["-p", "document.docx", "word/document.xml"],
            deadline,
            XML_LIMIT,
        )?;
        check_xml(&xml)?;
        put("document.xml", &xml)?;
        put("paragraphs.xsl", STYLESHEET.as_bytes())?;
        let raw = run(
            dir,
            "xsltproc",
            &[
                "--nonet",
                "--novalid",
                "--maxdepth",
                "128",
                "--stringparam",
                "name",
                name,
                "paragraphs.xsl",
                "document.xml",
            ],
            deadline,
            DOC_LIMIT * 4,
        )?;
        std::str::from_utf8(&raw)
            .map_err(|_| INVALID)?
            .trim()
            .to_owned()
    };
    if text.trim().is_empty() {
        return Err("未提取到文本，扫描 PDF 需要 OCR，DOCX 需包含正文段落".into());
    }
    Ok(text)
}

fn check_xml(xml: &[u8]) -> Result<(), String> {
    let utf16: Option<fn([u8; 2]) -> u16> = match xml {
        [0xff, 0xfe, ..] | [b'<', 0, ..] => Some(u16::from_le_bytes),
        [0xfe, 0xff, ..] | [0, b'<', ..] => Some(u16::from_be_bytes),
        _ => None,
    };
    let invalid = "XML 编码畸形";
    let text = if let Some(decode) = utf16 {
        let (pairs, trailing) = xml.as_chunks::<2>();
        if !trailing.is_empty() {
            return Err(invalid.into());
        }
        let words = pairs.iter().copied().map(decode).collect::<Vec<_>>();
        String::from_utf16(&words).map_err(|_| invalid)?
    } else {
        std::str::from_utf8(xml).map_err(|_| invalid)?.to_owned()
    };
    if text.contains('\0')
        || regex::Regex::new(r"(?i)<!\s*(DOCTYPE|ENTITY)\b")
            .unwrap()
            .is_match(&text)
    {
        return Err("XML 声明或实体暂不支持".into());
    }
    Ok(())
}

// Validate both ZIP header sets before streaming only word/document.xml to stdout.
fn validate_zip(bytes: &[u8]) -> Result<(), String> {
    let invalid = "DOCX 压缩结构畸形";
    let short = |p: usize| u16::from_le_bytes([bytes[p], bytes[p + 1]]) as usize;
    let long = |p: usize| u32::from_le_bytes(bytes[p..p + 4].try_into().unwrap()) as usize;
    let len = bytes.len();
    if len < 22 {
        return Err(invalid.into());
    }
    let end = (len.saturating_sub(65557)..=len - 22)
        .rev()
        .find(|&i| long(i) == 0x06054b50 && i + 22 + short(i + 20) == len)
        .ok_or(invalid)?;
    let count = short(end + 10);
    let offset = long(end + 16);
    if long(end + 4) != 0
        || short(end + 8) != count
        || !(1..=1000).contains(&count)
        || offset.checked_add(long(end + 12)) != Some(end)
    {
        return Err(invalid.into());
    }
    let mut cursor = offset;
    let mut expanded = 0;
    let mut names = HashSet::new();
    let mut ranges = Vec::new();
    for _ in 0..count {
        if cursor + 46 > end || long(cursor) != 0x02014b50 || short(cursor + 34) != 0 {
            return Err(invalid.into());
        }
        let flags = short(cursor + 8);
        let method = short(cursor + 10);
        let packed = long(cursor + 20);
        let size = long(cursor + 24);
        let local = long(cursor + 42);
        let n = short(cursor + 28);
        let next = cursor + 46 + n + short(cursor + 30) + short(cursor + 32);
        if next > end || n == 0 || flags & 0x41 != 0 || !matches!(method, 0 | 8) {
            return Err(invalid.into());
        }
        let member =
            std::str::from_utf8(&bytes[cursor + 46..cursor + 46 + n]).map_err(|_| invalid)?;
        if !names.insert(member)
            || member.contains(['\\', '\0'])
            || member.starts_with('/')
            || member.split('/').any(|p| p == "..")
        {
            return Err(invalid.into());
        }
        if packed > offset
            || size > 20 * MB
            || size > packed.max(1) * 200
            || (member == "word/document.xml" && size > XML_LIMIT)
        {
            return Err("DOCX 解压长度或压缩比例超过限制".into());
        }
        expanded += size;
        if expanded > 20 * MB || local >= offset || local + 30 > offset || long(local) != 0x04034b50
        {
            return Err(invalid.into());
        }
        let data_end = local + 30 + n + short(local + 28) + packed;
        if data_end > offset
            || short(local + 6) != flags
            || short(local + 8) != method
            || short(local + 26) != n
            || &bytes[local + 30..local + 30 + n] != member.as_bytes()
            || (flags & 8 == 0 && bytes[local + 14..local + 26] != bytes[cursor + 16..cursor + 28])
        {
            return Err(invalid.into());
        }
        ranges.push((local, data_end));
        cursor = next;
    }
    ranges.sort_unstable();
    if cursor != end
        || !names.contains("word/document.xml")
        || !names.contains("[Content_Types].xml")
        || ranges.windows(2).any(|pair| pair[1].0 < pair[0].1)
    {
        return Err(invalid.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_files_use_image_only_indexes() {
        let image =
            json!({"name":"../shot.png","mimeType":"image/png","data":"iVBORw0KGgoAAAANSUhEUg=="});
        let note = json!({"name":"a.ts","mimeType":"video/mp2t","data":STANDARD.encode("正文")});
        let (files, parts) =
            parse(&json!({"text":"原始消息","attachments":[note,image,note,image]})).unwrap();
        assert_eq!(
            files[0],
            json!({"name":"a.ts","kind":"text","mimeType":"text/plain","size":6})
        );
        assert_eq!(
            files[1],
            json!({"name":"shot.png","kind":"image","mimeType":"image/png","size":16,"index":0})
        );
        assert_eq!(files[3]["index"], 1);
        assert_eq!(parts.len(), 6);
        assert_eq!(parts[2]["data"], image["data"]);
        assert_eq!(parts[5]["type"], "image");
        assert!(parts[0]["text"].as_str().unwrap().contains("正文"));
        assert!(!json!(parts).to_string().contains("原始消息"));
    }

    #[test]
    fn rejects_spoofed_and_oversized_input() {
        for (name, mime, data) in [
            ("a.pdf", "", STANDARD.encode("%PDF-1.7 /Encrypt 1")),
            ("a.docx", "", STANDARD.encode("PK")),
            ("a.svg", "image/svg+xml", STANDARD.encode("<svg/>")),
            ("a.jpg", "image/jpeg", STANDARD.encode("wrong image")),
            ("a.txt", "", STANDARD.encode([255])),
            ("a.txt", "", STANDARD.encode(vec![65; 200 * 1024 + 1])),
            ("a.txt", "", String::from("???")),
        ] {
            assert!(
                parse(&json!({"attachments":[{"name":name,"mimeType":mime,"data":data}]})).is_err()
            );
        }
        assert!(check_xml(b"<!DOCTYPE doc>").is_err());
        assert!(parse(&json!({"attachments":[1,2,3,4,5,6]})).is_err());
        assert_eq!(parse(&json!({})).unwrap(), (vec![], vec![]));
    }
}
