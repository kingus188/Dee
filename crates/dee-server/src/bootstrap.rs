use crate::{
    auth::Auth,
    business::Business,
    config::{Catalog, env_value},
    conversations,
    state::App,
};
use rusqlite::Connection;
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;

pub async fn serve(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let (import, business_import) = match args {
        [] => (false, false),
        [arg] if arg == "--import-legacy" => (true, false),
        [arg] if arg == "--import-business" => (false, true),
        _ => return Err("用法：dee-server [--import-legacy | --import-business]".into()),
    };
    let disabled = env_value("AUTH_DISABLED") == "1";
    let pass = if disabled {
        String::new()
    } else {
        env_value("DEMO_PASSWORD")
    };
    if !import
        && !business_import
        && env_value("NODE_ENV") == "production"
        && !disabled
        && pass.is_empty()
    {
        return Err("生产环境必须设置 DEMO_PASSWORD 或显式启用 AUTH_DISABLED".into());
    }
    let address = if pass.is_empty() && !disabled {
        "127.0.0.1"
    } else {
        "0.0.0.0"
    };
    let port = std::env::var("PORT")
        .unwrap_or_else(|_| "3000".into())
        .parse::<u16>()?;
    let data = PathBuf::from(std::env::var_os("DATA_DIR").unwrap_or_else(|| "data".into()));
    if import && !data.join("agent.sqlite").is_file() {
        return Err("DATA_DIR 缺少 agent.sqlite".into());
    }
    if business_import
        && !data.join("agent.sqlite").is_file()
        && !data.join("daylight.sqlite").is_file()
    {
        return Err("DATA_DIR 缺少业务源库".into());
    }
    fs::create_dir_all(&data)?;
    let file = data.join("dee.sqlite");
    let mut options = fs::OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(data.join("dee.lock"))?;
    fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| "已有服务使用这个数据目录")?;
    if business_import {
        let database = env_value("DATABASE_URL");
        if database.is_empty() {
            return Err("导入业务数据需要显式设置 DATABASE_URL".into());
        }
        let business = Business::open(&database).await?;
        let counts = business.import_legacy(&data).await?;
        println!("业务导入已提交 {counts}");
        return Ok(());
    }
    options.open(&file)?;
    let db = Connection::open(file)?;
    if import {
        conversations::init_schema(&db)?;
        crate::legacy::import(&db, &data)?;
        let count: i64 = db.query_row("SELECT count(*) FROM conversations", [], |r| r.get(0))?;
        println!("已核对旧版导入记录，目标库共有 {count} 个会话");
        return Ok(());
    }
    let listener = tokio::net::TcpListener::bind((address, port)).await?;
    let boots = conversations::init(&db)?;
    crate::channels::wechat::init(&db)?;
    crate::notifications::init(&db)?;
    let models = Catalog::load(&db)?;
    let database = env_value("DATABASE_URL");
    let business = if database == "sqlite" {
        let path = data.join("business.sqlite");
        options.open(&path)?;
        Some(Business::sqlite(path)?)
    } else if database.is_empty() {
        None
    } else {
        Some(Business::open(&database).await?)
    };
    let root = std::env::var_os("DEE_WEB_DIST")
        .map_or_else(|| PathBuf::from("apps/web/dist"), PathBuf::from);
    let mut auth = Auth::new(&pass);
    let token = env_value("PEER_TOKEN");
    auth.configure_peer(&token)?;
    let self_chat =
        crate::channels::teams::self_chat::configured(&data, &models).map_err(|e| e.to_string())?;
    let app = Arc::new(App {
        db: Mutex::new(db),
        business,
        models,
        boots,
        root,
        started: crate::clock::now(),
        auth,
        peer_changed: watch::channel(0).0,
        changed: watch::channel(0).0,
    });
    let router = crate::api::router(app.clone());
    if let Some(worker) = self_chat {
        let service = app.clone();
        tokio::spawn(async move {
            if let Some(model) = service.models.model() {
                worker.run(model).await;
            }
        });
    }
    tokio::spawn(crate::channels::wechat::work(app.clone()));
    if app.auth.peers_enabled() {
        tokio::spawn(crate::peers::work(app.clone()));
    }
    tokio::spawn(crate::notifications::work(app.clone()));
    tokio::spawn(crate::history::work(app.clone()));
    tokio::spawn(crate::channels::mail::work(app.clone()));
    tokio::spawn(crate::channels::teams::triage::work(app.clone()));
    tokio::spawn(app.clone().work_tasks());
    for _ in 0..2 {
        tokio::spawn(app.clone().work_chats());
    }
    println!("Dee listening on http://{}", listener.local_addr()?);
    axum::serve(listener, router).await?;
    Ok(())
}
