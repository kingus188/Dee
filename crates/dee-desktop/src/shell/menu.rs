pub(super) fn install(native: bool, https: bool) -> muda::Result<muda::Menu> {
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
