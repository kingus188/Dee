use super::{config, valid_id, valid_uuid};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind::InvalidData, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use url::form_urlencoded::{self, Serializer};

pub(super) struct Session {
    pub config: Value,
    pub records: Value,
    pub agent: String,
    pub workspace: String,
    pub thread: String,
    pub status: String,
    pub messages: Vec<(String, String)>,
}

impl Session {
    pub(super) fn new(agent: String, workspace: String) -> Self {
        Self {
            config: config::defaults(&agent),
            records: json!({}),
            agent,
            workspace,
            thread: String::new(),
            status: "idle".into(),
            messages: vec![],
        }
    }

    pub fn encode(&self) -> String {
        let mut fields = Serializer::new(String::new());
        fields
            .append_pair("agent", &self.agent)
            .append_pair("workspace", &self.workspace)
            .append_pair("thread", &self.thread)
            .append_pair("status", &self.status);
        if self.config != config::defaults(&self.agent) || self.records != json!({}) {
            fields
                .append_pair("settings", &self.config.to_string())
                .append_pair("records", &self.records.to_string());
        }
        fields.extend_pairs(&self.messages);
        fields.finish()
    }

    fn decode(line: &str) -> io::Result<Self> {
        let mut fields = form_urlencoded::parse(line.as_bytes()).into_owned();
        let mut get = |key: &str| {
            fields
                .next()
                .filter(|(name, _)| name == key)
                .map(|(_, value)| value)
                .ok_or(InvalidData)
        };
        let agent = get("agent")?;
        let mut session = Self {
            config: config::defaults(&agent),
            records: json!({}),
            agent,
            workspace: get("workspace")?,
            thread: get("thread")?,
            status: get("status")?,
            messages: fields.collect(),
        };
        if session.messages.first().is_some_and(|p| p.0 == "settings") {
            session.config = serde_json::from_str(&session.messages.remove(0).1)?;
            if !session.messages.first().is_some_and(|p| p.0 == "records") {
                return Err(InvalidData.into());
            }
            session.records = serde_json::from_str(&session.messages.remove(0).1)?;
        }
        if !config::valid(&session.agent, &session.config)
            || !valid_records(&session.records)
            || !Path::new(&session.workspace).is_absolute()
            || session.workspace.contains('\0')
            || !(session.thread.is_empty() || valid_thread(&session.agent, &session.thread))
            || !matches!(
                session.status.as_str(),
                "idle" | "running" | "done" | "failed" | "cancelled" | "interrupted"
            )
            || session.messages.iter().any(|(key, text)| {
                !matches!(key.split_once(':'), Some(("user" | "assistant", id)) if valid_id(id))
                    || text.is_empty()
            })
            || session.encode() != line
        {
            return Err(InvalidData.into());
        }
        if session.status == "running" {
            session.status = "interrupted".into();
            if let Some(id) = session
                .messages
                .last()
                .and_then(|m| m.0.strip_prefix("user:"))
            {
                session.records[id]["status"] = json!("interrupted");
            }
        }
        Ok(session)
    }
}

fn valid_records(value: &Value) -> bool {
    let Some(records) = value.as_object() else {
        return false;
    };
    for (id, record) in records {
        if !valid_id(id)
            || !matches!(
                record["status"].as_str(),
                Some("done" | "failed" | "interrupted" | "cancelled")
            )
        {
            return false;
        }
        let Some(reviews) = record.get("reviews") else {
            continue;
        };
        let Some(items) = reviews.as_array() else {
            return false;
        };
        for (i, item) in items.iter().enumerate() {
            if item["revision"] != i + 1
                || !matches!(item["decision"].as_str(), Some("accepted" | "rejected"))
                || !item["resultVersion"]
                    .as_str()
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                || !item["reviewedAt"]
                    .as_u64()
                    .is_some_and(|ts| ts <= 8_640_000_000_000_000)
                || item
                    .get("reason")
                    .is_some_and(|v| v.as_str().is_none_or(|s| s.encode_utf16().count() > 2000))
            {
                return false;
            }
        }
    }
    true
}

pub(super) fn valid_thread(kind: &str, id: &str) -> bool {
    if matches!(kind, "acp" | "omp") {
        !id.trim().is_empty() && id.len() <= 512 && !id.contains(char::is_control)
    } else {
        valid_uuid(id)
    }
}

// First record is active. Keep previous sessions so old request IDs cannot be replayed.
pub(super) struct Store {
    path: PathBuf,
    lock: File,
    sessions: Vec<Session>,
}

impl Drop for Store {
    fn drop(&mut self) {
        // A concurrently spawned process may briefly hold another descriptor until exec.
        if let Err(err) = self.lock.unlock() {
            eprintln!("释放本机会话锁失败：{err}");
        }
    }
}

const MAX_STATE: u64 = 64 * 1024 * 1024;

impl Store {
    pub fn open(dir: &Path) -> io::Result<Self> {
        let workspace = dir.join("workspace");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&workspace)?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join("lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let path = dir.join("sessions-v1");
        let sessions = match path.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_STATE => {
                let raw = fs::read_to_string(&path)?;
                if !raw.ends_with('\n') {
                    return Err(InvalidData.into());
                }
                raw.lines()
                    .map(Session::decode)
                    .collect::<io::Result<_>>()?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => vec![Session::new(
                "codex".into(),
                workspace
                    .canonicalize()?
                    .to_str()
                    .ok_or(InvalidData)?
                    .into(),
            )],
            Err(e) => return Err(e),
            _ => return Err(InvalidData.into()),
        };
        Ok(Self {
            path,
            lock,
            sessions,
        })
    }

    pub(super) fn save(&self) -> io::Result<()> {
        let next = self.path.with_extension("tmp");
        match fs::remove_file(&next) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&next)?;
        for session in &self.sessions {
            writeln!(file, "{}", session.encode())?;
        }
        if file.metadata()?.len() > MAX_STATE {
            return Err(io::Error::other("会话存储空间不足"));
        }
        file.sync_all()?;
        fs::rename(next, &self.path)
    }

    pub fn active(&self) -> &Session {
        &self.sessions[0]
    }

    pub(super) fn active_mut(&mut self) -> &mut Session {
        &mut self.sessions[0]
    }

    pub(super) fn bind(&mut self, id: &str) -> io::Result<()> {
        let s = self.active_mut();
        if !valid_thread(&s.agent, id) || (!s.thread.is_empty() && s.thread != id) {
            return Err(InvalidData.into());
        }
        if s.thread.is_empty() {
            s.thread = id.to_owned();
            self.save()?;
        }
        Ok(())
    }

    pub(super) fn settings(&self, kind: &str, workspace: &str) -> Value {
        self.sessions
            .iter()
            .find(|s| s.agent == kind && s.workspace == workspace)
            .map_or_else(|| config::defaults(kind), |s| s.config.clone())
    }

    pub(super) fn sessions(&self) -> &[Session] {
        &self.sessions
    }

    pub fn seen(&self, id: &str) -> bool {
        let key = format!("user:{id}");
        self.sessions
            .iter()
            .any(|s| s.messages.iter().any(|(name, _)| name == &key))
    }

    pub fn select(&mut self, agent: String, workspace: String, fresh: bool) -> io::Result<()> {
        let config = self.settings(&agent, &workspace);
        self.select_config(agent, workspace, fresh, config)
    }

    pub fn select_config(
        &mut self,
        agent: String,
        workspace: String,
        fresh: bool,
        config: Value,
    ) -> io::Result<()> {
        let index = self
            .sessions
            .iter()
            .position(|s| {
                s.workspace == workspace && s.agent == agent && s.config["args"] == config["args"]
            })
            .filter(|_| !fresh);
        let mut session = index.map_or_else(
            || Session::new(agent, workspace),
            |i| self.sessions.remove(i),
        );
        let old = std::mem::replace(&mut session.config, config);
        self.sessions.insert(0, session);
        if let Err(err) = self.save() {
            let mut first = self.sessions.remove(0);
            first.config = old;
            if let Some(i) = index {
                self.sessions.insert(i, first);
            }
            return Err(err);
        }
        Ok(())
    }

    pub fn begin(&mut self, id: &str, text: &str) -> io::Result<()> {
        let current = &mut self.sessions[0];
        let old = std::mem::replace(&mut current.status, "running".into());
        current
            .messages
            .push((format!("user:{id}"), text.to_owned()));
        if let Err(err) = self.save() {
            self.sessions[0].messages.pop();
            self.sessions[0].status = old;
            return Err(err);
        }
        Ok(())
    }

    pub fn finish(&mut self, status: &str, response: Option<(String, String)>) -> io::Result<()> {
        let current = &mut self.sessions[0];
        let id = current
            .messages
            .last()
            .and_then(|m| m.0.strip_prefix("user:"))
            .ok_or(InvalidData)?;
        current.records[id]["status"] = json!(status);
        current.status = status.into();
        if let Some((thread, text)) = response {
            current.thread = thread;
            if !text.is_empty() {
                current
                    .messages
                    .push((format!("assistant:reply-{id}"), text));
            }
        }
        self.save()
    }
}
