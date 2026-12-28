//! Digest evidence. The transport has no receipt lookup or safe retry.
use super::*;
use crate::api::reply::failure;

mod evidence;
mod message;
pub(super) use message::legacy_text;

const LIST: &str = "/api/teams/delivery-issues";
const CHECK: &str = "/api/teams/delivery-issues/recheck";

fn incomplete() -> Reply {
    error(503, "来源重新核对未完成，送达仍未确认；没有重发")
}

fn valid_id(value: &str) -> bool {
    value
        .strip_prefix("teams-digest:")
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

pub(crate) async fn dispatch(app: &App, method: &str, url: &str, b: &Value) -> Option<Reply> {
    let path = url.split('?').next()?;
    if !matches!((method, path), ("GET", LIST) | ("POST", CHECK)) {
        return None;
    }
    let data = app
        .locked()
        .path()
        .filter(|p| !p.is_empty())
        .map(|p| Path::new(p).with_file_name("agent.sqlite"))
        .unwrap_or_default();
    let store = Store {
        local: &app.db,
        legacy: &data,
    };
    let file = env::var_os("TEAMS_CONFIG_DIR")
        .filter(|dir| !dir.is_empty() && env::var("PI_OFFLINE").as_deref() != Ok("1"))
        .map(|dir| PathBuf::from(dir).join("teams-forward-config.json"))
        .filter(|p| p.is_file());
    let result = if path == LIST {
        evidence::list(&store, file.is_some())
    } else {
        check(&store, b, file.as_deref()).await
    };
    Some(result.map(|data| (200, data)).unwrap_or_else(|reply| reply))
}

async fn check(store: &Store<'_>, body: &Value, file: Option<&Path>) -> Read<Value> {
    let key = text(&body["id"]);
    if !valid_id(key) {
        return Err(error(400, "Teams 提醒编号无效"));
    }
    let Some(file) = file else {
        return Err(error(503, "Teams 来源读取未连接，未重新发送任何消息"));
    };
    let mut guard = TEAMS.lock().await;
    let before = evidence::issue(store, key, None)?;
    if before.messages.is_empty() {
        return Ok(before.result(false));
    }
    let a = account(file).map_err(|_| incomplete())?;
    store.init()?;
    let client = Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| incomplete())?;
    let identity = Sha256::digest(a.to_string()).into();
    let session = guard.get_or_insert_with(Session::default);
    if session.identity != identity {
        *session = Session {
            identity,
            ..Session::default()
        };
    }
    session
        .authenticate(&client, &a, "Chat.Read")
        .await
        .map_err(|_| incomplete())?;
    let mut reader = Graph {
        store,
        session,
        client,
        file,
        account: a,
    };
    recheck(store, key, before, &mut reader).await
}

trait Reader {
    async fn get(&mut self, url: Url) -> Read<Value>;
}

struct Graph<'a> {
    store: &'a Store<'a>,
    session: &'a mut Session,
    client: Client,
    file: &'a Path,
    account: Value,
}

impl Reader for Graph<'_> {
    async fn get(&mut self, url: Url) -> Read<Value> {
        if account(self.file)? != self.account {
            return Err(incomplete());
        }
        let data = self.session.get(&self.client, url, self.store).await?;
        if account(self.file)? != self.account {
            return Err(incomplete());
        }
        Ok(data)
    }
}

async fn recheck(
    store: &Store<'_>,
    key: &str,
    before: evidence::Issue,
    reader: &mut impl Reader,
) -> Read<Value> {
    let profile = reader
        .get(Url::parse(&format!("{GRAPH}/me?$select=id")).map_err(|_| incomplete())?)
        .await
        .map_err(|_| incomplete())?;
    let me = id(&profile["id"]).map_err(|_| incomplete())?;
    let mut current = evidence::issue(store, key, Some(me))?;
    for message in &before.messages {
        if current != before {
            return Ok(current.result(false));
        }
        let data = reader
            .get(message.url.clone())
            .await
            .map_err(|_| incomplete())?;
        current = evidence::issue(store, key, Some(me))?;
        if !message.matches(&data)? {
            return Ok(current.result(false));
        }
    }
    let verified = current == before;
    Ok(current.result(verified))
}

#[cfg(test)]
mod tests;
