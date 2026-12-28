#![forbid(unsafe_code)]

#[cfg(target_os = "macos")]
mod agent;
#[cfg(target_os = "macos")]
mod connection;
#[cfg(target_os = "macos")]
mod credentials;
mod local;
#[cfg(target_os = "macos")]
mod mail;
mod policy;

use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::WindowBuilder,
};
use wry::{NewWindowResponse, PermissionResponse, WebViewBuilder};

#[cfg(target_os = "macos")]
use {
    tao::dpi::LogicalPosition, tao::platform::macos::WindowBuilderExtMacOS,
    wry::WebViewBuilderExtDarwin,
};

enum DesktopEvent {
    ServerStopped(bool),
    #[cfg(target_os = "macos")]
    Connection(String),
    #[cfg(target_os = "macos")]
    Login(Box<wry::cookie::Cookie<'static>>),
    #[cfg(target_os = "macos")]
    MailReady,
    #[cfg(target_os = "macos")]
    MailSession(
        tokio::sync::oneshot::Sender<Result<Option<reqwest::header::HeaderValue>, mail::Failure>>,
    ),
    #[cfg(target_os = "macos")]
    MailStatus(&'static str),
    #[cfg(target_os = "macos")]
    Script(String),
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|s| s == "--peer-mcp")
    {
        return Ok(agent::mcp_stdio()?);
    }
    let packaged = local::bundled_web(&std::env::current_exe()?).is_some();
    let configured = ["ASSISTANT_SERVER_URL", "ASSISTANT_WEB_URL"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()));
    let force_local = std::env::args_os().skip(1).any(|arg| arg == "--local");
    #[cfg(target_os = "macos")]
    let saved = if configured || force_local {
        None
    } else {
        connection::saved().unwrap_or_else(|_| {
            eprintln!("服务器地址记录无效，请在连接设置中重新选择。");
            None
        })
    };
    #[cfg(not(target_os = "macos"))]
    let saved: Option<url::Url> = None;
    let (server, mut local) = if force_local || (packaged && !configured && saved.is_none()) {
        let (url, child) = local::start()?;
        (url, Some(child))
    } else if let Some(url) = saved {
        (url, None)
    } else {
        (policy::server_url()?, None)
    };
    let events = EventLoopBuilder::<DesktopEvent>::with_user_event().build();
    if let Some(child) = local.as_mut() {
        let proxy = events.create_proxy();
        child.monitor(move |failed| {
            // The event loop may already be shutting down.
            let _ = proxy.send_event(DesktopEvent::ServerStopped(failed));
        });
    }
    #[cfg(target_os = "macos")]
    let native = local.as_ref().filter(|_| {
        std::env::var_os("DEE_SERVER_BIN").is_none()
            && (packaged || std::env::var_os("DEE_WEB_DIST").is_none())
    });
    #[cfg(target_os = "macos")]
    let _menu = install_menu(native.is_some(), server.scheme() == "https")?;
    #[cfg(target_os = "macos")]
    {
        let menu = events.create_proxy();
        let root = server.clone();
        muda::MenuEvent::set_event_handler(Some(move |event: muda::MenuEvent| {
            if event.id == "connection" {
                connection::handle(&menu, &root, root.as_str(), "dee-connect\n");
            } else if event.id == "login" {
                credentials::login(menu.clone(), root.clone());
            } else if event.id == "workspace" {
                let _=menu.send_event(DesktopEvent::Script(
                    "window.desktopAgent?.chooseWorkspace().catch(error => window.alert(error.message))".into()));
            }
        }));
    }

    let window = WindowBuilder::new()
        .with_title("Dee · 你的个人智能助手")
        .with_inner_size(LogicalSize::new(1440, 920))
        .with_min_inner_size(LogicalSize::new(720, 560))
        .with_background_color((246, 248, 252, 255));
    #[cfg(target_os = "macos")]
    let inset = LogicalPosition::new(20, 19);
    #[cfg(target_os = "macos")]
    let window = window
        .with_title_hidden(true)
        .with_titlebar_transparent(true)
        .with_fullsize_content_view(true)
        .with_traffic_light_inset(inset);
    let window = window.build(&events)?;

    let navigation = server.clone();
    #[cfg(target_os = "macos")]
    let mail_proxy = events.create_proxy();
    #[cfg(target_os = "macos")]
    let mut notifications = None;
    #[cfg(target_os = "macos")]
    let mut mail_status = "邮件提醒：正在连接";
    let view = WebViewBuilder::new()
        .with_url(server.as_str())
        .with_navigation_handler(move |target| policy::allows_navigation(&navigation, &target))
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_permission_handler(|_| PermissionResponse::Deny)
        .with_download_started_handler(|_, _| false)
        .with_incognito(true)
        .with_devtools(false);
    #[cfg(target_os = "macos")]
    let view = view
        .with_traffic_light_inset(inset)
        .with_allow_link_preview(false)
        .with_on_page_load_handler({
            let proxy = mail_proxy.clone();
            let root = server.clone();
            move |event, url| {
                if matches!(event, wry::PageLoadEvent::Finished) && policy::allows_navigation(&root, &url) {
                    let _ = proxy.send_event(DesktopEvent::MailReady);
                }
            }
        })
        // App.tsx uses this marker to reserve space for the native window buttons.
        .with_initialization_script(r#"
            (() => {
              if (window !== window.top) return;
              let pending;
              function connect(url) {
                if (pending || !navigator.userActivation?.isActive) return Promise.reject(Error("请手动打开连接设置"));
                return new Promise((resolve, reject) => {
                  const timer=setTimeout(() => { pending=null; reject(Error("切换服务器未确认")); }, 100000);
                  pending=value => {clearTimeout(timer); pending=null; resolve(value)};
                  window.webkit.messageHandlers.ipc.postMessage("dee-connect\n"+url);
                });
              }
              Object.defineProperty(window, "__deeConnection", {value: result => pending?.(result)});
              let mailStatus = "邮件提醒：正在连接";
              Object.defineProperty(window, "__deeMailStatus", {value: status => { mailStatus = status; }});
              Object.defineProperty(window, "desktopServer", { value: Object.freeze({
                notificationStatus: async () => mailStatus,
                platform:"darwin", connect, openSettings:async () => {await connect("")}
              }) });
            })();
        "#);

    #[cfg(target_os = "macos")]
    let view = match native {
        Some(child) => agent::attach(view, &server, child.handle(), events.create_proxy())?,
        None => {
            let root = server.clone();
            let proxy = events.create_proxy();
            view.with_ipc_handler(move |msg| {
                connection::handle(&proxy, &root, &msg.uri().to_string(), msg.body());
            })
        }
    };
    #[cfg(target_os = "linux")]
    let _webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        view.build_gtk(window.default_vbox().ok_or("缺少 GTK 窗口容器")?)?
    };
    #[cfg(not(target_os = "linux"))]
    let _webview = view.build(&window)?;

    events.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::Login(cookie)) => {
                if cookie.domain() != server.host_str()
                    || _webview.set_cookie(&cookie).is_err()
                    || _webview.load_url(server.as_str()).is_err()
                {
                    std::thread::spawn(|| credentials::report("未能应用登录会话，请重新登录。"));
                }
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::MailReady) => {
                if notifications.is_none() {
                    match mail::start(server.clone(), mail_proxy.clone()) {
                        Ok(runtime) => notifications = Some(runtime),
                        Err(_) => mail_status = mail::label(Err(mail::Failure::Presentation)),
                    }
                }
                mail::publish(&_webview, &server, mail_status);
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::MailSession(reply)) => {
                if !reply.is_closed() {
                    let _ = reply.send(mail::session(&_webview, &server));
                }
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::MailStatus(status)) => {
                mail_status = status;
                mail::publish(&_webview, &server, status);
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::Connection(script)) => {
                if _webview.evaluate_script(&script).is_err() {
                    eprintln!("未能显示连接结果")
                }
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(DesktopEvent::Script(script)) => {
                if _webview
                    .url()
                    .is_ok_and(|url| agent::trusted(&server, &url))
                    && _webview.evaluate_script(&script).is_err()
                {
                    eprintln!("本机 Agent 响应未送达");
                }
            }
            Event::UserEvent(DesktopEvent::ServerStopped(failed)) => {
                if failed {
                    eprintln!("本机 dee-server 意外退出");
                }
                *flow = ControlFlow::ExitWithCode(i32::from(failed));
            }
            // Tao's run() never returns, including on Cmd+Q.
            Event::LoopDestroyed => {
                #[cfg(target_os = "macos")]
                drop(notifications.take());
                drop(local.take());
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if cfg!(target_os = "macos") {
                    window.set_visible(false);
                } else {
                    *flow = ControlFlow::Exit;
                }
            }
            Event::Reopen { .. } => {
                window.set_visible(true);
                window.set_minimized(false);
                window.set_focus();
            }
            _ => {}
        }
    })
}

#[cfg(target_os = "macos")]
fn install_menu(native: bool, https: bool) -> muda::Result<muda::Menu> {
    use muda::{Menu, PredefinedMenuItem as Item, Submenu};
    let app = Submenu::with_items(
        "Dee",
        true,
        &[
            &muda::MenuItem::with_id(
                "connection",
                "连接设置…",
                true,
                Some(muda::accelerator::Accelerator::new(
                    muda::accelerator::Modifiers::META,
                    muda::accelerator::Code::Comma,
                )),
            ),
            &Item::hide(Some("隐藏 Dee")),
            &Item::close_window(Some("关闭窗口")),
            &Item::quit(Some("退出 Dee")),
        ],
    )?;
    if https {
        app.insert(
            &muda::MenuItem::with_id("login", "登录当前服务器…", true, None),
            1,
        )?;
    }
    if native {
        app.insert(
            &muda::MenuItem::with_id("workspace", "选择本机 Agent 工作目录…", true, None),
            0,
        )?;
    }
    let menu = Menu::with_items(&[
        &app,
        &Submenu::with_items(
            "编辑",
            true,
            &[
                &Item::undo(Some("撤销")),
                &Item::redo(Some("重做")),
                &Item::separator(),
                &Item::cut(Some("剪切")),
                &Item::copy(Some("拷贝")),
                &Item::paste(Some("粘贴")),
                &Item::select_all(Some("全选")),
            ],
        )?,
    ])?;
    menu.init_for_nsapp();
    Ok(menu)
}
