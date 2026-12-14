#[cfg(windows)]
use std::ptr::{self, null_mut};

use tokio_util::sync::CancellationToken;
#[cfg(windows)]
use vrcr_shared::console::Component;
use vrcr_shared::console::Console;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{HWND, LPARAM, S_OK, WPARAM};
#[cfg(windows)]
use windows_sys::Win32::UI::Controls::{
    TASKDIALOG_BUTTON, TASKDIALOG_FLAGS, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TD_INFORMATION_ICON,
    TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDF_USE_COMMAND_LINKS, TDM_CLICK_BUTTON,
    TDN_BUTTON_CLICKED, TDN_CREATED, TDN_TIMER, TaskDialogIndirect,
};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;
#[cfg(windows)]
use windows_sys::core::HRESULT;

#[cfg(windows)]
use super::dialog_owner::{attach_to_console, detach};
use super::update_dialog::DialogButton;

pub const TITLE: &str = "VRCResolver Error Reports";
pub const INSTRUCTION: &str = "Send error reports to help fix bugs?";
pub const CONTENT: &str = "Error reports are off by default. If you turn them on, VRCResolver sends the video links you play, whether they load, and error details to the server under a random install ID so bugs can be found and fixed. You can change this anytime by typing reports in the VRCResolver window.";
pub const ENABLE_BUTTON: i32 = 1101;
pub const KEEP_OFF_BUTTON: i32 = 1102;
#[cfg(windows)]
pub const FLAGS: TASKDIALOG_FLAGS =
    TDF_USE_COMMAND_LINKS | TDF_ALLOW_DIALOG_CANCELLATION | TDF_CALLBACK_TIMER;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportsDecision {
    Enable,
    KeepOff,
    Dismissed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogCopy {
    pub title: String,
    pub instruction: String,
    pub content: String,
    pub buttons: Vec<DialogButton>,
    pub default_button: i32,
}

pub fn dialog_copy() -> DialogCopy {
    let button = |id: i32, text: &str| DialogButton {
        id,
        text: text.to_owned(),
    };
    DialogCopy {
        title: TITLE.to_owned(),
        instruction: INSTRUCTION.to_owned(),
        content: CONTENT.to_owned(),
        buttons: vec![
            button(
                ENABLE_BUTTON,
                "Enable error reports\nSend played video links, load status, and error details to help fix bugs.",
            ),
            button(
                KEEP_OFF_BUTTON,
                "Keep off\nDon't send error reports to the server.",
            ),
        ],
        default_button: KEEP_OFF_BUTTON,
    }
}

#[cfg(windows)]
pub fn dialog_flags() -> TASKDIALOG_FLAGS {
    FLAGS
}

pub fn decision_for(button: i32) -> ReportsDecision {
    if button == ENABLE_BUTTON {
        ReportsDecision::Enable
    } else {
        ReportsDecision::KeepOff
    }
}

#[cfg(not(windows))]
pub fn ask(closing: &CancellationToken, console: &Console) -> ReportsDecision {
    use std::io::{self, IsTerminal as _, Write as _};

    let _ = console;
    if closing.is_cancelled() || !io::stdin().is_terminal() {
        return ReportsDecision::Dismissed;
    }
    let mut stdout = io::stdout();
    let _ = writeln!(stdout, "\n{INSTRUCTION}");
    let _ = writeln!(stdout, "{CONTENT}");
    let _ = write!(stdout, "Enable optional error reports? [y/N]: ");
    let _ = stdout.flush();
    let mut line = String::new();
    if io::stdin().read_line(&mut line).is_err() || closing.is_cancelled() {
        return ReportsDecision::Dismissed;
    }
    let trimmed = line.trim();
    if trimmed.eq_ignore_ascii_case("y") || trimmed.eq_ignore_ascii_case("yes") {
        ReportsDecision::Enable
    } else {
        ReportsDecision::KeepOff
    }
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

#[cfg(windows)]
struct CallbackContext<'dialog> {
    closing: &'dialog CancellationToken,
    console: &'dialog Console,
}

#[cfg(windows)]
pub fn ask(closing: &CancellationToken, console: &Console) -> ReportsDecision {
    if closing.is_cancelled() {
        return ReportsDecision::Dismissed;
    }
    let copy = dialog_copy();
    let context = CallbackContext { closing, console };
    let title = wide(&copy.title);
    let instruction = wide(&copy.instruction);
    let content = wide(&copy.content);
    let labels: Vec<Vec<u16>> = copy
        .buttons
        .iter()
        .map(|button| wide(&button.text))
        .collect();
    let buttons: Vec<TASKDIALOG_BUTTON> = copy
        .buttons
        .iter()
        .zip(&labels)
        .map(|(button, label)| TASKDIALOG_BUTTON {
            nButtonID: button.id,
            pszButtonText: label.as_ptr(),
        })
        .collect();
    let config = TASKDIALOGCONFIG {
        cbSize: u32::try_from(std::mem::size_of::<TASKDIALOGCONFIG>())
            .expect("dialog config size fits a u32"),
        dwFlags: dialog_flags(),
        pszWindowTitle: title.as_ptr(),
        pszMainInstruction: instruction.as_ptr(),
        pszContent: content.as_ptr(),
        cButtons: u32::try_from(buttons.len()).expect("two buttons fit a u32"),
        pButtons: buttons.as_ptr(),
        nDefaultButton: copy.default_button,
        Anonymous1: TASKDIALOGCONFIG_0 {
            pszMainIcon: TD_INFORMATION_ICON,
        },
        pfCallback: Some(dialog_callback),
        lpCallbackData: ptr::from_ref(&context).expose_provenance().cast_signed(),
        ..TASKDIALOGCONFIG::default()
    };
    let mut button = 0;
    // SAFETY: The config, NUL-terminated strings, button array, callback context and button output live until this modal call returns.
    let result = unsafe { TaskDialogIndirect(&config, &mut button, null_mut(), null_mut()) };
    if result < 0 {
        console.log_warn(
            Component::Report,
            &format!(
                "Could not open the error reports dialog: 0x{:08X}",
                result.cast_unsigned()
            ),
        );
        return ReportsDecision::Dismissed;
    }
    if closing.is_cancelled() {
        return ReportsDecision::Dismissed;
    }
    decision_for(button)
}

#[cfg(windows)]
unsafe extern "system" fn dialog_callback(
    window: HWND,
    notification: u32,
    _wparam: WPARAM,
    _lparam: LPARAM,
    callback_data: isize,
) -> HRESULT {
    // SAFETY: TaskDialogIndirect passes back the exposed pointer to the context that outlives the modal call.
    let context = unsafe {
        &*ptr::with_exposed_provenance::<CallbackContext<'_>>(callback_data.cast_unsigned())
    };
    match notification.cast_signed() {
        TDN_CREATED => {
            let owner = attach_to_console(window);
            context.console.log_write(
                Component::Report,
                &format!("error reports dialog owner: {owner:?}"),
            );
        }
        TDN_TIMER if context.closing.is_cancelled() => {
            let keep_off = WPARAM::try_from(KEEP_OFF_BUTTON).expect("button ID fits WPARAM");
            // SAFETY: The timer supplies a live task dialog and TDM_CLICK_BUTTON takes a scalar button ID.
            unsafe { SendMessageW(window, TDM_CLICK_BUTTON.cast_unsigned(), keep_off, 0) };
        }
        TDN_BUTTON_CLICKED => detach(window),
        _ => {}
    }
    S_OK
}
