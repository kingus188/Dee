mod daylight;
mod documents;
mod import;
#[cfg(test)]
mod tests;
mod tools;
mod triage;

use chrono::NaiveDate;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::Mutex;
use tokio_postgres::{Client, Config, NoTls};

pub struct Business {
    config: Config,
    client: Mutex<Client>,
}

#[derive(Debug)]
struct Error(u16, &'static str);

type Result<T, E = Error> = std::result::Result<T, E>;

const DB_ERROR: Error = Error(500, "业务数据读写失败，请稍后重试");
const INVALID: Error = Error(400, "请求参数不合法");

impl From<tokio_postgres::Error> for Error {
    fn from(_: tokio_postgres::Error) -> Self {
        DB_ERROR
    }
}

fn integer(value: &Value) -> Option<i64> {
    let n = value.as_f64()?;
    (n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0).then_some(n as i64)
}

fn date_valid(date: &str) -> bool {
    date.len() == 10
        && NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok_and(|d| d.to_string() == date)
}

async fn connect(config: &Config) -> Result<Client> {
    let (client, connection) = config.connect(NoTls).await?;
    tokio::spawn(async move {
        if connection.await.is_err() {
            eprintln!("PostgreSQL 业务连接已中断");
        }
    });
    client
        .batch_execute(include_str!("business/schema.sql"))
        .await?;
    Ok(client)
}

impl Business {
    pub async fn open(database_url: &str) -> Result<Self, String> {
        if database_url.trim().is_empty() {
            return Err("待办与日报需要配置 DATABASE_URL（PostgreSQL）。".into());
        }
        let mut config: Config = database_url.parse().map_err(|_| "业务数据库连接配置无效")?;
        config.connect_timeout(Duration::from_secs(10));
        let client = connect(&config)
            .await
            .map_err(|_| "无法连接或初始化业务 PostgreSQL 数据库")?;
        Ok(Self {
            config,
            client: Mutex::new(client),
        })
    }

    pub async fn dispatch(&self, method: &str, path: &str, body: &Value) -> Option<(u16, Value)> {
        let path = path.split('?').next()?;
        let mut report;
        let (action, args) = match (method, path) {
            ("GET", "/api/daylight/storage") => {
                return Some((200, json!({"location":"PostgreSQL · Daylight"})));
            }
            ("GET", "/api/daylight") => ("snapshot", body),
            ("POST", "/api/daylight/tasks/save") => ("save_task", &body["task"]),
            ("POST", "/api/daylight/projects/save") => ("save_project", &body["project"]),
            ("POST", "/api/daylight/tasks/move") => ("move_task", body),
            ("POST", "/api/daylight/tasks/delete") => ("delete_task", body),
            ("POST", "/api/daylight/projects/delete") => ("delete_project", body),
            ("GET", "/api/notes") => ("get_notes", body),
            ("GET", "/api/notes/export.md") => ("export_notes", body),
            ("POST", "/api/notes") => ("edit_note", body),
            ("GET", "/api/daily-reports") => ("list_daily_reports", body),
            ("GET" | "POST", _) => {
                let date = path
                    .strip_prefix("/api/daily-reports/")
                    .filter(|s| !s.is_empty() && !s.contains('/'))?;
                report = if method == "GET" {
                    json!({})
                } else {
                    body.clone()
                };
                if !report.is_object() {
                    return Some((400, json!({"error":INVALID.1})));
                }
                report["date"] = json!(date);
                (
                    if method == "GET" {
                        "get_daily_report"
                    } else {
                        "save_daily_report"
                    },
                    &report,
                )
            }
            _ => return None,
        };
        Some(match self.run(action, args).await {
            Ok(_) if method == "POST" && path.starts_with("/api/daylight/") => {
                (200, json!({"ok":true}))
            }
            Ok(data) => (200, data),
            Err(Error(status, message)) => (status, json!({"error":message})),
        })
    }

    pub fn tools(&self) -> Vec<Value> {
        tools::definitions()
    }

    pub async fn tool(&self, name: &str, args: &Value) -> Option<Result<Value, String>> {
        let tool = self.tools().into_iter().find(|tool| tool["name"] == name)?;
        if !tools::matches_schema(&tool["parameters"], args) {
            return Some(Err("工具参数不合法，请检查必填项及字段类型".into()));
        }
        Some(self.run(name, args).await.map_err(|err| err.1.to_owned()))
    }

    async fn run(&self, action: &str, args: &Value) -> Result<Value> {
        let mut client = self.client.lock().await;
        if client.is_closed() {
            *client = connect(&self.config).await?;
        }
        let tx = client.transaction().await?;
        let data = match action {
            "get_notes" | "export_notes" | "edit_note" => {
                documents::notes(&tx, action, args).await?
            }
            "list_daily_reports" | "get_daily_report" | "save_daily_report" => {
                documents::reports(&tx, action, args).await?
            }
            _ => {
                // Use the same lock as the TS store, including during a rolling migration.
                tx.query_one("SELECT pg_advisory_xact_lock(hashtextextended(current_schema() || ':daylight:mutations',0))", &[]).await?;
                daylight::run(&tx, action, args).await?
            }
        };
        tx.commit().await?;
        Ok(data)
    }
}
