use vrcr_watchdog::maintenance::reports_dialog::{
    ENABLE_BUTTON, KEEP_OFF_BUTTON, ReportsDecision, decision_for, dialog_copy, dialog_flags,
};
use vrcr_watchdog::maintenance::update_dialog::DialogButton;
use windows_sys::Win32::UI::Controls::{
    TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDF_ENABLE_HYPERLINKS,
    TDF_EXPANDED_BY_DEFAULT, TDF_USE_COMMAND_LINKS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{IDCANCEL, IDCLOSE};

#[test]
fn dialog_copy_asks_plainly_and_offers_two_choices() {
    let copy = dialog_copy();
    assert_eq!(copy.title, "VRCResolver Error Reports");
    assert_eq!(copy.instruction, "Send error reports to help fix bugs?");
    assert_eq!(
        copy.content,
        "Error reports are off by default. If you turn them on, VRCResolver sends the video links you play, whether they load, and error details to the server under a random install ID so bugs can be found and fixed. You can change this anytime by typing reports in the VRCResolver window."
    );
    assert_eq!(
        copy.buttons,
        vec![
            DialogButton {
                id: ENABLE_BUTTON,
                text: "Enable error reports\nSend played video links, load status, and error details to help fix bugs."
                    .to_owned(),
            },
            DialogButton {
                id: KEEP_OFF_BUTTON,
                text: "Keep off\nDon't send error reports to the server.".to_owned(),
            },
        ]
    );
    assert_eq!(copy.default_button, KEEP_OFF_BUTTON);
}

#[test]
fn dialog_looks_like_the_update_dialog_without_links_or_notes() {
    let flags = dialog_flags();
    assert_eq!(
        flags,
        TDF_USE_COMMAND_LINKS | TDF_ALLOW_DIALOG_CANCELLATION | TDF_CALLBACK_TIMER
    );
    assert_eq!(flags & TDF_ENABLE_HYPERLINKS, 0);
    assert_eq!(flags & TDF_EXPANDED_BY_DEFAULT, 0);
}

#[test]
fn only_the_enable_button_turns_reports_on() {
    let ids: Vec<i32> = dialog_copy()
        .buttons
        .iter()
        .map(|button| button.id)
        .collect();
    assert!(
        ids.iter()
            .all(|id| *id != IDCANCEL && *id != IDCLOSE && *id != 0)
    );
    assert_eq!(decision_for(ENABLE_BUTTON), ReportsDecision::Enable);
    assert_eq!(decision_for(KEEP_OFF_BUTTON), ReportsDecision::KeepOff);
    for other in [IDCANCEL, IDCLOSE, 0, -1, 9999] {
        assert_eq!(decision_for(other), ReportsDecision::KeepOff, "{other}");
    }
}
