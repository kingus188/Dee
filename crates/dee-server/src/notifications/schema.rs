use super::*;

pub(super) fn install(db: &Connection, c: &Config) -> Sql<()> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    tx.execute_batch("
        CREATE TABLE IF NOT EXISTS notification_read_marks(sequence INTEGER PRIMARY KEY AUTOINCREMENT,version_key TEXT NOT NULL UNIQUE);
        CREATE TABLE IF NOT EXISTS notification_preferences(key TEXT PRIMARY KEY,value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS notification_attention_claims(target TEXT NOT NULL,event_id TEXT NOT NULL,attempted_at INTEGER NOT NULL,PRIMARY KEY(target,event_id));
        CREATE INDEX IF NOT EXISTS notification_attention_recent ON notification_attention_claims(target,attempted_at);
        CREATE TABLE IF NOT EXISTS source_lifecycle(source TEXT PRIMARY KEY,revision INTEGER NOT NULL DEFAULT 0,revoked_at TEXT);
        CREATE TABLE IF NOT EXISTS source_message_revocations(source TEXT NOT NULL,message_id TEXT NOT NULL,revoked_at TEXT NOT NULL,PRIMARY KEY(source,message_id));
        CREATE TABLE IF NOT EXISTS notification_outbox(
            target TEXT NOT NULL,id TEXT NOT NULL,body TEXT NOT NULL,status TEXT NOT NULL DEFAULT 'pending',
            attempts INTEGER NOT NULL DEFAULT 0,next_at INTEGER NOT NULL,created_at INTEGER NOT NULL,
            finished_at INTEGER,last_error TEXT,PRIMARY KEY(target,id));
        CREATE INDEX IF NOT EXISTS notification_outbox_due ON notification_outbox(target,status,next_at);")?;
    let cols = tx
        .prepare("PRAGMA table_info(notification_outbox)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<Sql<Vec<_>>>()?;
    for (name, decl) in [
        ("priority", "TEXT NOT NULL DEFAULT 'normal'"),
        ("claim_epoch", "INTEGER NOT NULL DEFAULT 0"),
        ("digest_id", "TEXT"),
        ("digest_eligible", "INTEGER NOT NULL DEFAULT 0"),
        ("member_ids", "TEXT"),
        ("sources_json", "TEXT"),
        ("attention_class", "TEXT NOT NULL DEFAULT 'normal'"),
    ] {
        if !cols.iter().any(|s| s == name) {
            tx.execute_batch(&format!(
                "ALTER TABLE notification_outbox ADD COLUMN {name} {decl}"
            ))?;
        }
    }
    if !cols.iter().any(|s| s == "priority") {
        tx.execute_batch(
            "UPDATE notification_outbox SET priority=CASE
            WHEN NOT json_valid(body) THEN 'normal' WHEN body->>'type'='approval' THEN 'approval'
            WHEN body->>'failed'=1 THEN 'urgent' ELSE 'normal' END",
        )?;
    }
    if !cols.iter().any(|s| s == "attention_class") {
        tx.execute_batch("UPDATE notification_outbox SET attention_class=CASE
            WHEN NOT json_valid(body) THEN 'unclassified' WHEN body->>'type' IN ('reminder','schedule') THEN 'requested'
            WHEN body->>'msg_type' IS NOT NULL THEN 'unclassified' ELSE 'normal' END;
            UPDATE notification_outbox AS d SET attention_class='unclassified' WHERE member_ids IS NOT NULL AND EXISTS
            (SELECT 1 FROM notification_outbox m WHERE m.target=d.target AND m.digest_id=d.id AND m.attention_class!='normal');")?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS notification_members ON notification_outbox(target,digest_id);
        DROP TRIGGER IF EXISTS temp.notification_on_finish;
        CREATE TEMP TABLE IF NOT EXISTS notification_config(target TEXT,kind TEXT,mode TEXT);
        DELETE FROM notification_config;",
    )?;
    if tx.table_exists(None, "conversations")? {
        tx.execute_batch("CREATE TEMP TRIGGER IF NOT EXISTS notification_on_archive AFTER UPDATE OF archived_at,removed ON main.conversations
            WHEN (new.archived_at IS NOT NULL OR new.removed!=0) AND old.archived_at IS NULL AND old.removed=0
            BEGIN
                INSERT INTO source_lifecycle(source,revision) VALUES('conv:'||new.id,1)
                ON CONFLICT(source) DO UPDATE SET revision=revision+1;
            END;")?;
    }
    if c.enabled()
        && tx.table_exists(None, "task_runs")?
        && tx.table_exists(None, "conversations")?
    {
        tx.execute(
            "INSERT INTO notification_config VALUES(?,?,?)",
            params![c.target, c.kind, c.mode],
        )?;
        // Connection-local target, same commit as task completion. Never backfill older work.
        tx.execute_batch("
        CREATE TEMP TRIGGER notification_on_finish AFTER UPDATE OF data ON main.task_runs
        WHEN old.data->>'status'='running' AND new.data->>'status' IN ('done','failed')
          AND new.data->>'kind' IN ('background','schedule','reminder')
        BEGIN
          INSERT INTO notification_outbox(target,id,body,priority,created_at,next_at,digest_eligible,sources_json,attention_class)
          SELECT target,event_id,
            CASE kind WHEN 'feishu' THEN json_object('msg_type','text','content',json_object('text',message))
              ELSE json_object('id',event_id,'type',event_type,'text',message,'failed',json(iif(failed,'true','false')),
                  'at',strftime('%Y-%m-%dT%H:%M:%fZ',at/1000.0,'unixepoch')) END,
            iif(failed,'urgent','normal'),at,iif(window_ms>0,(at/window_ms+1)*window_ms,at),window_ms>0,
            json_array(json_object('source',src,'revision',coalesce((SELECT revision FROM source_lifecycle WHERE source=src),0))),
            iif(event_type IN ('schedule','reminder'),'requested','normal')
          FROM (
            SELECT new.id||iif(event_type='schedule',':result','') AS event_id,
              CASE event_type WHEN 'reminder' THEN '定时提醒：' WHEN 'schedule' THEN iif(failed,'计划任务失败：','计划任务本轮执行结束：')
                ELSE iif(failed,'后台任务失败：','后台任务完成：') END || (new.data->>'text') ||
                iif(event_type='background',char(10)||coalesce(new.data->>'result',new.data->>'error',''),'') AS message,
              iif(not failed,coalesce((SELECT (value->>'windowSeconds')*1000 FROM notification_preferences
                    WHERE key='webhook-digest' AND value->>'enabled'=1),0),0) AS window_ms,*
            FROM (SELECT new.data->>'kind' AS event_type,new.data->>'status'='failed' AS failed,
              new.data->>'finishedAt' AS at,'conv:'||c.id AS src
              FROM conversations c WHERE c.id=new.data->>'conversationId' AND c.archived_at IS NULL AND c.removed=0)
          ) CROSS JOIN notification_config
          WHERE mode='all' OR failed
          ON CONFLICT(target,id) DO NOTHING;
        END;")?;
    }
    tx.commit()
}
