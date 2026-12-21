//! Local two-parent merge of a reviewed, direct child. The caller owns authorization.
use serde_json::Value;
use std::path::Path;

#[cfg(unix)]
mod local;
#[cfg(all(test, unix))]
mod tests;

pub(super) async fn merge(
    root: &Path,
    branch: &str,
    base: &str,
    head: &str,
) -> Result<Value, String> {
    let hex = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    };
    let task = branch
        .strip_prefix("fix/pi-")
        .or_else(|| branch.strip_prefix("feat/pi-"));
    if !task.is_some_and(|s| s.len() == 12 && hex(s))
        || !matches!(base.len(), 40 | 64)
        || base.len() != head.len()
        || base == head
        || !hex(base)
        || !hex(head)
    {
        return Err("合并分支或完整提交编号无效".into());
    }
    #[cfg(unix)]
    return local::integrate(root, branch, base, head)
        .await
        .map_err(str::to_owned);
    #[cfg(not(unix))]
    {
        let _ = root;
        Err("当前平台不支持隔离的本地 Git 合并".into())
    }
}
