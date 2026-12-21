use super::*;

pub(super) fn fallback(dir: &Path) -> &str {
    dir.file_name().and_then(|s| s.to_str()).unwrap_or_default()
}

fn comment(s: &str) -> bool {
    s.trim().is_empty() || s.trim_start().starts_with('#')
}

fn scalar(raw: &str) -> Result<String> {
    if raw.is_empty() {
        return Err("Empty metadata scalar");
    }
    if let Some(mut tail) = raw.strip_prefix('\'') {
        let mut out = String::new();
        while let Some((part, next)) = tail.split_once('\'') {
            out.push_str(part);
            if let Some(rest) = next.strip_prefix('\'') {
                out.push('\'');
                tail = rest;
            } else if comment(next) {
                return Ok(out);
            } else {
                break;
            }
        }
        return Err("Unsupported single-quoted metadata");
    }
    if raw.starts_with('"') {
        let mut input = serde_json::Deserializer::from_str(raw).into_iter::<String>();
        let value = input
            .next()
            .and_then(|v| v.ok())
            .ok_or("Unsupported double-quoted metadata or escape")?;
        if !comment(&raw[input.byte_offset()..]) {
            return Err("Unsupported double-quoted metadata");
        }
        return Ok(value);
    }
    let plain = raw
        .match_indices('#')
        .find(|(n, _)| raw[..*n].ends_with(char::is_whitespace))
        .map_or(raw, |(n, _)| raw[..n].trim_end());
    if plain.starts_with([
        '[', ']', '{', '}', '!', '&', '*', '|', '>', '@', '\x60', '%',
    ]) || matches!(
        plain.to_ascii_lowercase().as_str(),
        "true" | "false" | "null" | "~"
    ) || plain
        .split(':')
        .skip(1)
        .any(|s| s.starts_with(char::is_whitespace))
        || (plain.starts_with(['-', '?', ':'])
            && (plain.len() == 1 || plain[1..].starts_with(char::is_whitespace)))
    {
        return Err("Complex or non-string metadata is unsupported");
    }
    Ok(plain.into())
}

fn block(lines: &[&str], marker: &str) -> Result<String> {
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .min();
    let Some(indent) = indent else {
        return Ok(String::new());
    };
    if indent == 0
        || lines
            .iter()
            .any(|l| l.trim_start_matches(' ').starts_with('\t'))
    {
        return Err("Unsupported block indentation");
    }
    let mut result = String::new();
    let mut previous: Option<&str> = None;
    for line in lines {
        let value = if line.trim().is_empty() {
            ""
        } else {
            &line[indent..]
        };
        if let Some(prev) = previous {
            if marker.starts_with('|')
                || value.is_empty()
                || prev.starts_with(char::is_whitespace)
                || value.starts_with(char::is_whitespace)
            {
                result.push('\n');
            } else if !prev.is_empty() {
                result.push(' ');
            }
        }
        result.push_str(value);
        previous = Some(value);
    }
    if !marker.ends_with('+') {
        result.truncate(result.trim_end_matches('\n').len());
    }
    if !marker.ends_with('-') {
        result.push('\n');
    }
    Ok(result)
}

// Extract only top-level name and description. Never evaluate general YAML.
pub(super) fn parse(content: &str, dir: &Path, truncated: bool) -> Value {
    let head = &content[..content.floor_char_boundary(HEADER.min(content.len()))];
    let lines: Vec<_> = head
        .strip_prefix('\u{feff}')
        .unwrap_or(head)
        .lines()
        .collect();
    let mut fields = json!({"name":fallback(dir),"description":""});
    if lines.first() != Some(&"---") {
        return fields;
    }
    let Some(end) = (1..lines.len()).find(|i| matches!(lines[*i].trim_end(), "---" | "...")) else {
        fields["issue"] = json!(if truncated {
            "Frontmatter exceeds 16 KiB header limit"
        } else {
            "Unterminated frontmatter"
        });
        return fields;
    };
    let mut issues = Vec::<String>::new();
    let mut seen = Vec::new();
    let mut i = 1;
    while i < end {
        let line = lines[i];
        i += 1;
        let Some((key, raw)) = line.split_once(':') else {
            continue;
        };
        if !matches!(key.trim_end(), "name" | "description") {
            continue;
        }
        if key != key.trim_end() || (!raw.is_empty() && !raw.starts_with(char::is_whitespace)) {
            issues.push("Unsupported metadata syntax".into());
            continue;
        }
        if seen.contains(&key) {
            issues.push(format!("Duplicate metadata key: {key}"));
            continue;
        }
        seen.push(key);
        let raw = raw.trim();
        let marker = raw.split_whitespace().next().unwrap_or_default();
        let is_block = matches!(marker, "|" | "|+" | "|-" | ">" | ">+" | ">-")
            && comment(&raw[marker.len()..]);
        let value = if is_block {
            let start = i;
            while i < end && (lines[i].starts_with(char::is_whitespace) || lines[i].is_empty()) {
                i += 1;
            }
            block(&lines[start..i], marker)
        } else {
            scalar(raw)
        };
        match value {
            Ok(value) => {
                if !is_block
                    && i < end
                    && lines[i].starts_with(char::is_whitespace)
                    && !lines[i].trim().is_empty()
                {
                    issues.push(
                        "Unsupported metadata continuation; use a folded or literal block".into(),
                    );
                } else if value.trim().is_empty() {
                    issues.push(format!("Empty metadata: {key}"));
                }
                fields[key] = json!(value);
            }
            Err(msg) => issues.push(msg.into()),
        }
    }
    for key in ["name", "description"] {
        if !seen.contains(&key) {
            issues.push(format!("Missing metadata: {key}"));
        }
    }
    if !issues.is_empty() {
        let mut unique = std::collections::HashSet::new();
        issues.retain(|s| unique.insert(s.clone()));
        fields["issue"] = json!(issues.join("; "));
    }
    fields
}
