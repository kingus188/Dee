//! Private, explicitly adopted snapshots of the TypeScript investigator. No job is created.
use super::{Api, MISSING};
use rusqlite::Connection;
use serde_json::Value;

#[cfg(unix)]
mod owner;
#[cfg(unix)]
mod snapshot;
#[cfg(all(test, unix))]
mod tests;

pub(super) fn status(db: &Connection, id: &str, cid: i64) -> Api<Value> {
    #[cfg(unix)]
    {
        if cid <= 1 || id.len() != 12 || !id.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f')) {
            return Err(MISSING);
        }
        let grant = owner::grant(db, id, cid)?;
        let root = snapshot::root(db, &grant)?;
        let dir = snapshot::run_dir(root, id)?;
        let meta = snapshot::meta(&dir, id, &grant)?;
        owner::verify(root, &grant, &meta)?;
        snapshot::response(&dir, &grant, meta)
    }
    #[cfg(not(unix))]
    {
        let _ = (db, id, cid);
        Err(MISSING)
    }
}
