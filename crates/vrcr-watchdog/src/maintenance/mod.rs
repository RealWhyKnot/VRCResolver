pub mod codec;
#[cfg(windows)]
pub mod dialog_owner;
pub mod patch;
pub mod reports_dialog;
pub mod reports_prompt;
pub mod shutdown;
pub mod update;
pub mod update_dialog;
pub mod update_prompt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupError {
    Declined,
    Failed,
}

pub fn describe_parent_process() -> Option<String> {
    vrcr_shared::windows::describe_parent(
        &vrcr_shared::windows::list_processes(),
        std::process::id(),
    )
}
