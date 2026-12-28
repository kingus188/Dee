use super::{Failure::Presentation, Result};
use serde_json::json;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

// Keep the notification content out of process arguments and script source. The
// helper confirms its own ID in Notification Center, then retires only that ID.
const SCRIPT: &str = r#"
ObjC.import('Foundation');
function run() {
    const input = $.NSFileHandle.fileHandleWithStandardInput.readDataToEndOfFile;
    const data = JSON.parse(ObjC.unwrap($.NSString.alloc.initWithDataEncoding(input, $.NSUTF8StringEncoding)));
    const center = $.NSUserNotificationCenter.defaultUserNotificationCenter;
    const note = $.NSUserNotification.alloc.init;
    note.identifier = data.id;
    note.title = data.title;
    note.informativeText = data.body;
    function delivered() {
        const list = center.deliveredNotifications;
        for (let i = 0; i < list.count; i++) {
            const current = list.objectAtIndex(i);
            if (ObjC.unwrap(current.identifier) === data.id) return current;
        }
    }
    function wait() {
        $.NSRunLoop.currentRunLoop.runUntilDate($.NSDate.dateWithTimeIntervalSinceNow(0.1));
    }
    center.deliverNotification(note);
    const end = Date.now() + 3800;
    while (Date.now() < end) {
        const current = delivered();
        if (current && current.isPresented) {
            $.NSFileHandle.fileHandleWithStandardOutput.writeData($('1').dataUsingEncoding($.NSUTF8StringEncoding));
            const close = Date.now() + 5000;
            while (Date.now() < close && delivered()) wait();
            if (delivered()) center.removeDeliveredNotification(current);
            return;
        }
        wait();
    }
    center.removeDeliveredNotification(note);
}
"#;

pub(super) async fn show(title: String, body: String) -> Result<()> {
    let payload = json!({"id":uuid::Uuid::new_v4().to_string(), "title":title, "body":body});
    let mut command = Command::new("/usr/bin/osascript");
    command.env_clear().args(["-l", "JavaScript", "-e", SCRIPT]);
    timeout(
        Duration::from_secs(4),
        confirm(command, payload.to_string()),
    )
    .await
    .map_err(|_| Presentation)?
}

async fn confirm(mut command: Command, data: String) -> Result<()> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| Presentation)?;
    let mut input = child.stdin.take().ok_or(Presentation)?;
    input
        .write_all(data.as_bytes())
        .await
        .map_err(|_| Presentation)?;
    drop(input);
    let mut output = child.stdout.take().ok_or(Presentation)?;
    if output.read_u8().await.map_err(|_| Presentation)? != b'1' {
        return Err(Presentation);
    }
    tokio::spawn(async move {
        if !matches!(timeout(Duration::from_secs(6), child.wait()).await, Ok(Ok(status)) if status.success())
        {
            eprintln!("邮件提醒未能按时关闭");
        }
    });
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn a_successful_exit_alone_does_not_confirm_display() {
    for (output, expected) in [
        ("", Err(Presentation)),
        ("0", Err(Presentation)),
        ("1", Ok(())),
    ] {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "cat >/dev/null && printf '%s' \"$1\"",
            "fixture",
            output,
        ]);
        assert_eq!(confirm(command, "fixture".into()).await, expected);
    }
}
