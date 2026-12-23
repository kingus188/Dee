use super::*;
use regex::Regex;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use std::sync::LazyLock;

const CHANGED: Failure = Failure("草稿缺少本会话版本记录或已修改，请重新保存、展示并确认。");
const NO: Failure =
    Failure("未核对到用户确认或确认前的完整展示，请先展示路径、标题和全文并等待确认。");

fn directive(text: &str) -> Option<(&str, &str)> {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:请(?:帮我)?|帮我|麻烦(?:帮我)?)?\s*(?:记入资料|保存资料|记下来)\s+([^：:\n]+?)\s*[：:]\s*([\s\S]+)$").unwrap()
    });
    static DENY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"先别|不要|暂不|这样记|这样写|可以吗|合适吗|[?？]\s*$").unwrap()
    });
    let m = PATTERN.captures(text)?;
    let body = m.get(2)?.as_str().trim();
    (!DENY.is_match(body)).then_some((m.get(1)?.as_str().trim(), body))
}

fn confirmation(text: &str) -> Option<&str> {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:确认入库|确认保存|确认|同意入库|入库|记下来)(?:[\s:：,，]+(.+))?$")
            .unwrap()
    });
    let m = PATTERN
        .captures(text.trim_end_matches(|c: char| c.is_whitespace() || "。.!！".contains(c)))?;
    Some(m.get(1).map_or("", |m| m.as_str().trim()))
}

fn today() -> String {
    Utc::now().date_naive().to_string()
}

fn put(root: &Path, rel: &str, body: &str, replace: bool) -> Outcome<()> {
    let path = check(root, rel)?;
    let parent = path.parent().ok_or(CHANGED)?;
    fs::create_dir_all(parent)?;
    check(root, rel)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(body.as_bytes())?;
    temp.as_file().sync_all()?;
    check(root, rel)?;
    if replace {
        temp.persist(path)
    } else {
        temp.persist_noclobber(path)
    }
    .map_err(|e| e.error)?;
    Ok(())
}

struct Turn<'a> {
    root: &'a Path,
    cid: i64,
    request: i64,
    text: &'a str,
}

pub(super) fn write(
    root: &Path,
    db: &Connection,
    name: &str,
    args: &Value,
    cid: i64,
    request: i64,
) -> Outcome<Value> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let text:String=tx.query_row("SELECT e.text FROM entries e JOIN submissions s ON s.id=e.id
        JOIN conversations c ON c.id=e.conversation_id
        WHERE e.id=?1 AND e.conversation_id=?2 AND s.conversation_id=?2 AND s.state='placed'
        AND e.kind='user' AND json(e.extra)='{}' AND c.removed=0 AND c.archived_at IS NULL AND c.channel='web'
        AND NOT EXISTS(SELECT 1 FROM entries WHERE conversation_id=?2 AND kind='user' AND id>?1)",
        (request,cid),|r|r.get(0)).optional()?.ok_or(NO)?;
    let text = text.trim();
    if text.is_empty() || text.starts_with(['[', '<']) {
        return Err(NO);
    }
    let turn = Turn {
        root,
        cid,
        request,
        text,
    };
    if name == "save_material" {
        return turn.save(tx, args);
    }
    let rel = field(args, "path");
    let target = rel
        .strip_prefix("待确认/")
        .filter(|s| s.ends_with(".md"))
        .ok_or(Failure("只能处理待确认目录下的 Markdown 资料"))?;
    let path = check(root, rel)?;
    if name == "discard_material" {
        if tx
            .prepare(
                "SELECT 1 FROM material_drafts WHERE root=? AND path=? AND conversation_id<>?",
            )?
            .exists(params![root.to_str(), rel, cid])?
        {
            return Err(CHANGED);
        }
        match fs::remove_file(path) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        tx.execute(
            "DELETE FROM material_drafts WHERE root=? AND path=?",
            (root.to_str(), rel),
        )?;
        tx.commit()?;
        return Ok(json!({"discarded":rel}));
    }
    if name != "approve_material" {
        return Err(NO);
    }
    let version = turn.consume(tx, rel)?;
    // Consumption survives a failed file operation. Never retry the same confirmation.
    let draft = load(root, rel)?;
    if version != draft.version {
        return Err(CHANGED);
    }
    let (heading, tail) = draft.text.split_once("\n更新日期：").ok_or(CHANGED)?;
    let (_, rest) = tail.split_once('\n').ok_or(CHANGED)?;
    let body = format!("{heading}\n更新日期：{}\n{rest}", today());
    let mut archived = None;
    if check(root, target)?.try_exists()? {
        let old = load(root, target)?;
        if old.text != body {
            let (dir, file) = target.rsplit_once('/').ok_or(CHANGED)?;
            let base = file.strip_suffix(".md").ok_or(CHANGED)?;
            let stamp = Utc::now().format("%Y%m%d%H%M%S");
            let mut archive = format!("{dir}/归档/{base}-{stamp}.md");
            if check(root, &archive)?.try_exists()? {
                archive = format!("{dir}/归档/{base}-{stamp}-{request}.md");
            }
            put(root, &archive, &old.text, false)?;
            archived = Some(archive);
        }
    }
    if load(root, rel)?.version != version {
        return Err(CHANGED);
    }
    put(root, target, &body, true)?;
    if load(root, rel)?.version != version {
        return Err(Failure("已入库，待确认文件发生变化，已保留新稿。"));
    }
    fs::remove_file(path)?;
    Ok(json!({"path":target,"status":"current","archived":archived}))
}

impl Turn<'_> {
    fn save(&self, tx: Transaction<'_>, args: &Value) -> Outcome<Value> {
        if directive(self.text).is_none() && confirmation(self.text).is_some() {
            return Err(Failure("请直接确认原路径，不能在确认时重存草稿。"));
        }
        let category = field(args, "category");
        if category.split('/').count() > 2
            || category
                .split('/')
                .any(|s| matches!(s, "待确认" | "归档" | "草稿"))
        {
            return Err(Failure("分类最多两级，不能使用待确认、归档或草稿目录"));
        }
        let name = field(args, "title")
            .replace(|c: char| c.is_control() || "\\/:*?\"<>|".contains(c), " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let title = name.trim_start_matches('.').trim();
        let mut content = field(args, "content");
        if content.starts_with("# ")
            && let Some((_, body)) = content.split_once('\n')
        {
            content = body.trim_start_matches(['\r', '\n']);
        }
        let source = field(args, "source")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !(1..=60).contains(&title.encode_utf16().count())
            || !(1..=8000).contains(&content.encode_utf16().count())
            || source.encode_utf16().count() > 100
        {
            return Err(Failure("标题限 60 字，正文限 8000 字，来源限 100 字。"));
        }
        let rel = format!("待确认/{category}/{title}.md");
        let body = format!(
            "# {title}\n\n更新日期：{}\n来源：{source}\n\n{content}\n",
            today()
        );
        if crate::personal::secret(&body)
            || crate::personal::secret(field(args, "title"))
            || crate::personal::secret(category)
        {
            return Err(Failure("资料不能包含凭据。"));
        }
        let root = self.root.to_str().ok_or(CHANGED)?;
        put(self.root, &rel, &body, true)?;
        let snapshot = load(self.root, &rel)?;
        if snapshot.text != body {
            return Err(CHANGED);
        }
        tx.execute("INSERT OR REPLACE INTO material_drafts(root,path,version,conversation_id,source_entry,after_entry)
            SELECT ?1,?2,?3,?4,?5,max(id) FROM entries WHERE conversation_id=?4",
            params![root,rel,snapshot.version,self.cid,self.request])?;
        tx.commit()?;
        Ok(
            json!({"path":rel,"title":title,"content":content,"status":"draft","direct":directive(self.text)==Some((title,content)),
            "instruction":"请原样展示路径、标题、全文，询问是否确认入库。direct 为真时可直接批准原路径。"}),
        )
    }

    fn consume(&self, tx: Transaction<'_>, rel: &str) -> Outcome<String> {
        let root = self.root.to_str().ok_or(CHANGED)?;
        let (version,source,after):(String,i64,i64)=tx.query_row("SELECT version,source_entry,after_entry FROM material_drafts
            WHERE root=?1 AND path=?2 AND conversation_id=?3 AND after_entry >=
            (SELECT coalesce(min(id),0) FROM (SELECT id FROM entries WHERE conversation_id=?3 ORDER BY id DESC LIMIT 100))",
            params![root,rel,self.cid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?.ok_or(CHANGED)?;
        let draft = load(self.root, rel)?;
        if draft.version != version {
            return Err(CHANGED);
        }
        let mut sections = draft.text.splitn(3, "\n\n");
        let title = sections
            .next()
            .and_then(|s| s.strip_prefix("# "))
            .ok_or(CHANGED)?;
        let content = sections.nth(1).ok_or(CHANGED)?.trim_end();
        if let Some(direct) = directive(self.text) {
            if source != self.request || direct != (title, content) {
                return Err(NO);
            }
        } else {
            let target = confirmation(self.text).ok_or(NO)?;
            if source >= self.request || (!target.is_empty() && target != title && target != rel) {
                return Err(NO);
            }
            if !tx.prepare("SELECT 1 FROM entries e JOIN submissions s ON s.id=json_extract(e.extra,'$.turn')
                WHERE e.conversation_id=?1 AND s.conversation_id=?1 AND s.state='done'
                AND e.kind='assistant' AND e.id>?2 AND e.id<?3 AND json_type(e.extra,'$.toolCalls') IS NULL
                AND instr(e.text,?4)>0 AND instr(e.text,?5)>0 AND instr(e.text,?6)>0")?.exists(
                params![self.cid,after,self.request,rel,title,content])? {return Err(NO);}
            if target != rel {
                let mut q=tx.prepare("SELECT path,version FROM material_drafts WHERE root=? AND conversation_id=? AND path<>?")?;
                let mut rows = q.query(params![root, self.cid, rel])?;
                while let Some(row) = rows.next()? {
                    let other: String = row.get(0)?;
                    let recorded: String = row.get(1)?;
                    if (target.is_empty() || Path::new(&other).file_stem() == Some(title.as_ref()))
                        && load(self.root, &other).is_ok_and(|f| f.version == recorded)
                    {
                        return Err(Failure(
                            "存在多篇待确认资料，请用户在确认消息中指定完整路径。",
                        ));
                    }
                }
            }
        }
        if tx.execute(
            "INSERT INTO material_approvals VALUES(?,?,?,?) ON CONFLICT DO NOTHING",
            params![self.request, self.cid, rel, version],
        )? != 1
        {
            return Err(Failure("本条确认已经使用。"));
        }
        tx.execute(
            "DELETE FROM material_drafts WHERE root=? AND path=?",
            (root, rel),
        )?;
        tx.commit()?;
        Ok(version)
    }
}
