use super::*;
use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Settings {
    pub enabled: bool,
    pub tenant_id: String,
    pub client_id: String,
    #[serde(default = "device")]
    pub auth_mode: String,
}

fn device() -> String {
    "device".into()
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Login {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_at: i64,
    pub interval: i64,
    pub next_poll: i64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct State {
    pub settings: Settings,
    pub tokens: Option<Tokens>,
    pub account_key: Option<String>,
    pub account_login_blocked: bool,
    pub login: Option<Login>,
    pub initial_since: String,
    pub initial_complete: bool,
    pub cursor: Option<String>,
    pub last_success_at: Option<String>,
    pub error: String,
    pub retry_until: i64,
    pub next_sync: i64,
    pub login_after: i64,
    pub revision: i64,
}

pub(super) fn init(db: &Connection) -> Read<()> {
    if db
        .table_exists(Some("temp"), "mail_ready")
        .map_err(failure)?
    {
        return Ok(());
    }
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)
        .map_err(failure)?;
    tx.execute_batch("
        CREATE TABLE IF NOT EXISTS outlook_state(id INTEGER PRIMARY KEY CHECK(id=1),value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS outlook_messages(id TEXT PRIMARY KEY,received_at TEXT NOT NULL,value TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS outlook_messages_time ON outlook_messages(received_at);
        CREATE TABLE IF NOT EXISTS outlook_notices(sequence INTEGER PRIMARY KEY AUTOINCREMENT,message_id TEXT NOT NULL UNIQUE,created_at TEXT NOT NULL,cancelled_at TEXT);
        CREATE TABLE IF NOT EXISTS outlook_delivery_activation(id INTEGER PRIMARY KEY CHECK(id=1),baseline INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS outlook_delivery_clients(id TEXT PRIMARY KEY,baseline INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS outlook_deliveries(id TEXT PRIMARY KEY,owner TEXT NOT NULL,token TEXT NOT NULL,lease_until INTEGER NOT NULL,done INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS outlook_delivery_members(sequence INTEGER PRIMARY KEY,delivery_id TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS outlook_members_batch ON outlook_delivery_members(delivery_id);
        CREATE TEMP TABLE mail_ready(id INTEGER);").map_err(failure)?;
    if !tx
        .column_exists(None, "outlook_notices", "cancelled_at")
        .map_err(failure)?
    {
        tx.execute_batch("ALTER TABLE outlook_notices ADD COLUMN cancelled_at TEXT")
            .map_err(failure)?;
    }
    // Existing snapshots predate revisions. Reserve zero for unconfigured mailboxes.
    tx.execute_batch(
        "UPDATE outlook_state SET value=json_set(value,'$.revision',1)
        WHERE json_extract(value,'$.revision') IS NULL",
    )
    .map_err(failure)?;
    tx.execute(
        "UPDATE outlook_notices SET cancelled_at=? WHERE cancelled_at IS NULL AND message_id IN
        (SELECT id FROM outlook_messages WHERE json_extract(value,'$.isRead')=1)",
        [now()],
    )
    .map_err(failure)?;
    tx.commit().map_err(failure)
}

pub(super) fn days_ago(days: i64) -> String {
    (Utc::now() - chrono::Duration::days(days)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

impl State {
    pub fn load(db: &Connection) -> Read<Self> {
        init(db)?;
        let raw: Option<String> = db
            .query_row("SELECT value FROM outlook_state WHERE id=1", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(failure)?;
        match raw {
            Some(data) => serde_json::from_str(&data).map_err(|_| error(500, "邮件状态无效")),
            None => Ok(Self {
                settings: Settings {
                    auth_mode: device(),
                    ..Default::default()
                },
                initial_since: days_ago(30),
                ..Default::default()
            }),
        }
    }

    // A settings change or disconnect fences every in-flight OAuth and Graph response.
    pub fn persist(&mut self, db: &Connection) -> Read<()> {
        let previous = self.revision;
        let revision = previous
            .checked_add(1)
            .ok_or_else(|| error(500, "邮件状态无效"))?;
        let mut next = json!(self);
        next["revision"] = json!(revision);
        let sql = "INSERT INTO outlook_state(id,value) VALUES(1,?)
            ON CONFLICT(id) DO UPDATE SET value=excluded.value
            WHERE COALESCE(json_extract(value,'$.revision'),0)=?";
        let changed = db
            .execute(sql, params![next.to_string(), previous])
            .map_err(failure)?;
        if changed == 0 {
            return Err(error(409, "邮件配置已变更，操作已取消"));
        }
        self.revision = revision;
        Ok(())
    }

    pub fn reset(&mut self, db: &Connection, keep_auth: bool) -> Read<()> {
        self.cursor = None;
        self.initial_since = days_ago(30);
        self.initial_complete = false;
        self.last_success_at = None;
        self.login = None;
        self.next_sync = 0;
        self.retry_until = 0;
        self.error.clear();
        if !keep_auth {
            self.tokens = None;
            self.account_key = None;
            self.account_login_blocked = false;
        }
        let tx = db.unchecked_transaction().map_err(failure)?;
        self.persist(&tx)?;
        tx.execute_batch(
            "DELETE FROM outlook_messages; DELETE FROM outlook_notices;
            DELETE FROM outlook_delivery_members; DELETE FROM outlook_deliveries;
            DELETE FROM outlook_delivery_clients; DELETE FROM outlook_delivery_activation;",
        )
        .map_err(failure)?;
        tx.commit().map_err(failure)
    }

    pub fn configure(&mut self, db: &Connection, b: &Value) -> Read<()> {
        let enabled = b["enabled"]
            .as_bool()
            .ok_or_else(|| error(400, "邮件配置格式无效"))?;
        let tenant = text(&b["tenantId"]).trim();
        let client = text(&b["clientId"]).trim();
        valid_ids(tenant, client)?;
        self.settings.enabled = enabled;
        if self.settings.tenant_id != tenant || self.settings.client_id != client {
            self.settings.tenant_id = tenant.into();
            self.settings.client_id = client.into();
            self.settings.auth_mode = "device".into();
            return self.reset(db, false);
        }
        self.login = None;
        self.next_sync = 0;
        if !self.account_login_blocked {
            self.error.clear();
        }
        self.persist(db)
    }

    pub fn status(&self, offline: bool, available: bool, workspace: bool) -> Value {
        let mut status = json!({"enabled":self.settings.enabled,"offline":offline,"connected":self.tokens.is_some(),
            "syncing":self.settings.enabled && RUNNING.try_lock().is_err(),"lastSuccessAt":self.last_success_at,"error":self.error});
        if !workspace {
            status["tenantId"] = json!(self.settings.tenant_id);
            status["clientId"] = json!(self.settings.client_id);
            status["authMode"] = json!(self.settings.auth_mode);
            status["savedAccountAvailable"] = json!(available);
            status["initialComplete"] = json!(self.initial_complete);
            let login = self
                .login
                .as_ref()
                .filter(|l| l.expires_at > ms() && auth::trusted(&l.verification_uri));
            status["login"] = json!(login.map(|l| json!({
                "userCode":l.user_code,"verificationUri":l.verification_uri,"expiresAt":l.expires_at
            })));
        }
        status
    }
}

pub(super) fn valid_ids(tenant: &str, client: &str) -> Read<()> {
    if [tenant, client]
        .iter()
        .all(|s| s.len() == 36 && uuid::Uuid::parse_str(s).is_ok())
    {
        Ok(())
    } else {
        Err(error(
            400,
            "Tenant ID 和 Client ID 必须是 Entra 应用中的 UUID",
        ))
    }
}

pub(super) fn message(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let mut item: Value =
        serde_json::from_str(&r.get::<_, String>(0)?).map_err(|_| rusqlite::Error::InvalidQuery)?;
    item.as_object_mut()
        .ok_or(rusqlite::Error::InvalidQuery)?
        .retain(|k, _| {
            matches!(
                k.as_str(),
                "id" | "receivedAt"
                    | "sender"
                    | "address"
                    | "subject"
                    | "preview"
                    | "isRead"
                    | "hasAttachments"
                    | "importance"
            )
        });
    Ok(item)
}

pub(super) fn recent(db: &Connection) -> Read<Vec<Value>> {
    db.prepare("SELECT value FROM outlook_messages ORDER BY received_at DESC,id LIMIT 6")
        .map_err(failure)?
        .query_map([], message)
        .map_err(failure)?
        .collect::<rusqlite::Result<_>>()
        .map_err(failure)
}
