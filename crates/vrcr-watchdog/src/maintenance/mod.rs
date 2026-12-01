pub mod codec;
pub mod dialog_owner;
pub mod patch;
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
