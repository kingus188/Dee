use crate::{business::Business, config::Catalog};
use rusqlite::Connection;
use std::{path::PathBuf, sync::Mutex};
use tokio::sync::watch;

pub struct App {
    pub db: Mutex<Connection>,
    pub models: Catalog,
    pub business: Option<Business>,
    pub changed: watch::Sender<u64>,
    pub peer_changed: watch::Sender<u64>,
    pub root: PathBuf,
    pub started: String,
    pub boots: i64,
    pub auth: crate::auth::Auth,
}

impl App {
    pub fn locked(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().expect("数据库锁异常")
    }
    pub fn notify(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }
}
