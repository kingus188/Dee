use super::*;
use rusqlite::{TransactionBehavior, params};

const FILE: &str = "teams-self-chat.sqlite";

pub(super) struct Ledger {
    pub db: Connection,
    _lock: fs::File,
}

impl Ledger {
    pub fn open(dir: &Path) -> Result<Self> {
        let mut directory = fs::DirBuilder::new();
        directory.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.create(dir)?;
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(dir.join("teams-self-chat.lock"))?;
        fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| "已有 Teams 自聊服务使用此目录")?;
        let path = dir.join(FILE);
        let file = options.open(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        drop(file);
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS account(
            id INTEGER PRIMARY KEY CHECK(id=1),user_id TEXT NOT NULL,since INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS replies(source_id TEXT PRIMARY KEY,state TEXT NOT NULL,reply_id TEXT);
            CREATE UNIQUE INDEX IF NOT EXISTS replies_receipt ON replies(reply_id) WHERE reply_id IS NOT NULL;")?;
        for column in ["claim_token", "reply_hash"] {
            if !tx.column_exists(None, "replies", column)? {
                tx.execute_batch(&format!("ALTER TABLE replies ADD COLUMN {column} TEXT"))?;
            }
        }
        tx.execute_batch(
            "UPDATE replies SET state='failed',claim_token=NULL WHERE state='processing';
            UPDATE replies SET state='unknown',claim_token=NULL WHERE state='sending';",
        )?;
        tx.commit()?;
        Ok(Self { db, _lock: lock })
    }

    pub fn since(&self, user: &str) -> Result<Option<i64>> {
        let binding = self
            .db
            .query_row("SELECT user_id,since FROM account WHERE id=1", [], |r| {
                Ok((r.get::<_, String>(0)?, r.get(1)?))
            })
            .optional()?;
        match binding {
            Some((id, since)) if id == user => Ok(Some(since)),
            Some(_) => Err("Teams 自聊状态属于另一账号".into()),
            None => Ok(None),
        }
    }

    pub fn baseline(&mut self, user: &str, since: i64, messages: &[Value]) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO account(id,user_id,since) VALUES(1,?,?)",
            params![user, since],
        )?;
        // A server clock ahead of ours must not turn the initial page into new input.
        for message in messages {
            if timestamp(&message["createdDateTime"])
                .map_err(|_| INVALID)?
                .timestamp_millis()
                >= since
            {
                tx.execute(
                    "INSERT OR IGNORE INTO replies(source_id,state) VALUES(?,'skipped')",
                    [text(&message["id"])],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn pending(&self) -> Result<Vec<(String, String, String)>> {
        Ok(self
            .db
            .prepare(
                "SELECT source_id,reply_id,reply_hash FROM replies
            WHERE state='unknown' AND reply_id IS NOT NULL AND reply_hash IS NOT NULL",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn retries(&self) -> Result<Vec<String>> {
        if self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM replies WHERE state IN ('sending','unknown'))",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            return Err("自聊发送结果未知，请先核实回执".into());
        }
        Ok(self
            .db
            .prepare("SELECT source_id FROM replies WHERE state='retry'")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn claim(&self, source: &str) -> Result<Option<String>> {
        let token = uuid::Uuid::new_v4().to_string();
        let changed = self.db.execute(
            "INSERT INTO replies(source_id,state,claim_token)
             SELECT ?1,'processing',?2 WHERE NOT EXISTS(SELECT 1 FROM replies WHERE reply_id=?1)
             ON CONFLICT(source_id) DO UPDATE SET state='processing',claim_token=?2 WHERE state='retry'",
            [source, &token],
        )?;
        Ok((changed == 1).then_some(token))
    }

    pub fn sending(&self, source: &str, token: &str, digest: &str) -> Result<()> {
        if self.db.execute(
            "UPDATE replies SET state='sending',reply_hash=?
            WHERE source_id=? AND claim_token=? AND state='processing'",
            [digest, source, token],
        )? != 1
        {
            return Err("自聊任务已失效".into());
        }
        Ok(())
    }

    pub fn finish(&self, source: &str, token: &str, verified: bool) -> Result<()> {
        // Once the request may have reached Graph, loss of a response must block replay.
        if self.db.execute(
            "UPDATE replies SET claim_token=NULL,state=CASE
            WHEN state='processing' THEN 'failed' WHEN ?1 THEN 'sent' ELSE 'unknown' END
            WHERE source_id=?2 AND claim_token=?3 AND state IN ('processing','sending')",
            params![verified, source, token],
        )? != 1
        {
            return Err("自聊任务状态已变化".into());
        }
        Ok(())
    }
}

pub(super) fn recover(args: &[String]) -> Result<Value> {
    let [dir, user, action, rest @ ..] = args else {
        return Err("需要状态目录、账号 ID 和恢复操作".into());
    };
    let mut db = Connection::open_with_flags(
        Path::new(dir).join(FILE),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if user.is_empty()
        || tx.query_row("SELECT user_id FROM account WHERE id=1", [], |r| {
            r.get::<_, String>(0)
        })? != *user
    {
        return Err("自聊账号不匹配".into());
    }
    match (action.as_str(), rest) {
        ("status", []) => {}
        ("retry" | "skip", [source, expected]) => {
            let target = match (action.as_str(), expected.as_str()) {
                ("retry", "failed") => "retry",
                ("skip", "failed" | "unknown" | "retry") => "skipped",
                _ => return Err("当前状态禁止此操作，发送结果未知时不能重试".into()),
            };
            if tx.execute(
                "UPDATE replies SET state=? WHERE source_id=? AND state=?",
                [target, source, expected],
            )? != 1
            {
                return Err("状态已变化或消息不存在，请重新查询".into());
            }
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS recovery_audit(id INTEGER PRIMARY KEY,
                source_id TEXT NOT NULL,previous_state TEXT NOT NULL,action TEXT NOT NULL,
                created_at INTEGER NOT NULL)",
            )?;
            tx.execute(
                "INSERT INTO recovery_audit(source_id,previous_state,action,created_at) VALUES(?,?,?,?)",
                params![source, expected, action, ms()],
            )?;
        }
        _ => {
            return Err("需要 status、retry 或 skip 操作及对应的消息参数".into());
        }
    }
    let status = tx
        .prepare("SELECT source_id,state,reply_id FROM replies ORDER BY rowid DESC")?
        .query_map([], |r| {
            Ok(
                json!({"source_id":r.get::<_,String>(0)?,"state":r.get::<_,String>(1)?,
            "reply_id":r.get::<_,Option<String>>(2)?}),
            )
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    tx.commit()?;
    Ok(Value::Array(status))
}
