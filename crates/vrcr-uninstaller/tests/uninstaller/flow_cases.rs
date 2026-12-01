use super::*;

#[test]
fn clean_uninstall_runs_every_step_in_order() {
    let installation = install(true);
    let mut fake = Fake::new();
    fake.pids = vec![11];
    fake.images = HashMap::from([(11, Some(installation.path.join("vrcresolver.exe")))]);
    fake.hosts_entry = true;
    fake.existing = RefCell::new(roots()[..2].iter().cloned().collect());

    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_OK,
        "{}",
        fake.errors()
    );
    let command = self_delete_command(&installation);
    assert_eq!(
        fake.events(),
        vec![
            "stop 11".to_owned(),
            "settle".to_owned(),
            r"sweep C:\Tools".to_owned(),
            r"restore C:\Tools".to_owned(),
            r"sweep C:\Tools".to_owned(),
            "elevate vrcresolver.exe --remove-hosts-entry 10".to_owned(),
            "check --local-relay-tls-check".to_owned(),
            "elevate vrcresolver.exe --local-relay-tls-remove 30".to_owned(),
            "wininet".to_owned(),
            "close-log".to_owned(),
            command,
        ]
    );
    let output = fake.output();
    for step in [
        "close-watchdog",
        "restore-yt-dlp",
        "remove-hosts",
        "remove-relay-tls",
        "restore-wininet-limit",
        "wipe-state",
        "remove-files",
        "schedule-self-delete",
    ] {
        assert!(
            output.contains(&format!("[uninstall] {step} start\n")),
            "{step}"
        );
        assert!(output.contains(&format!("[uninstall] {step} ok")), "{step}");
    }
    assert!(output.contains("[uninstall] restore-yt-dlp Restored: moved yt-dlp-og.exe back"));
    assert!(output.contains("[uninstall] wipe-state directories_wiped=2"));
    assert!(output.contains("[uninstall] remove-files removed=1"));
    assert!(output.starts_with(&format!(
        "[uninstall] start installDir={}",
        installation.path.display()
    )));
    assert_eq!(
        fake.output.borrow().last().map(String::as_str),
        Some("VRCResolver uninstalled. The install folder will disappear in a moment.")
    );
}

#[test]
fn nothing_to_elevate_means_no_uac_prompt() {
    let installation = install(true);
    let mut fake = Fake::new();
    fake.check = Some(relay_tls::CHECK_CLEAN);
    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_OK
    );
    assert!(
        !fake.events().iter().any(|text| text.starts_with("elevate")),
        "{:?}",
        fake.events()
    );
    let output = fake.output();
    assert!(output.contains("[uninstall] remove-hosts skipped: entry already absent"));
    assert!(output.contains(
        "[uninstall] remove-relay-tls skipped: no relay certificate or legacy binding left"
    ));
}

#[test]
fn a_failed_tls_check_still_elevates() {
    let installation = install(true);
    let mut fake = Fake::new();
    fake.check = None;
    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_OK
    );
    assert!(
        fake.events()
            .contains(&"elevate vrcresolver.exe --local-relay-tls-remove 30".to_owned())
    );
}

#[test]
fn declined_uac_is_not_an_error_but_a_failed_child_is() {
    let installation = install(true);
    let mut fake = Fake::new();
    fake.hosts_entry = true;
    fake.elevation = Elevated::Declined;
    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_OK
    );
    let output = fake.output();
    assert!(output.contains(
        "UAC declined \u{2014} hosts entry left in place. Remove it manually if desired."
    ));
    assert!(output.contains(
        "UAC declined -- localhost.youtube.com HTTPS certificate/bindings may be left in place."
    ));

    let installation = install(true);
    let mut fake = Fake::new();
    fake.elevation = Elevated::TimedOut;
    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_OK
    );
    assert!(
        fake.output()
            .contains("[uninstall] remove-relay-tls elevation child still running after 30s")
    );

    let installation = install(true);
    let mut fake = Fake::new();
    fake.hosts_entry = true;
    fake.elevation = Elevated::Exited(1);
    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_ERRORS
    );
    assert!(
        fake.errors()
            .contains("[uninstall] remove-hosts ERROR elevated remove-hosts exited with code 1")
    );
    assert!(fake.errors().contains(
        "[uninstall] remove-relay-tls ERROR elevated remove-relay-tls exited with code 1"
    ));
    assert_eq!(
        fake.output.borrow().last().map(String::as_str),
        Some("Uninstall finished with 2 non-fatal error(s) \u{2014} see messages above.")
    );
}

#[test]
fn restore_outcomes_are_reported_like_the_csharp_uninstaller() {
    let installation = install(false);
    let mut fake = Fake::new();
    fake.restore = (RestoreOutcome::Failed, "access denied".to_owned());
    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_ERRORS
    );
    assert!(fake.errors().contains(
        "[uninstall] WARNING: yt-dlp.exe was not restored (access denied) -- check Tools/yt-dlp.exe by hand"
    ));
    assert!(fake.errors().contains(
        "[uninstall] restore-yt-dlp ERROR Tools/yt-dlp.exe could not be restored -- access denied"
    ));
    assert_eq!(
        fake.events()
            .iter()
            .filter(|text| text.starts_with("sweep"))
            .count(),
        2
    );

    let mut fake = Fake::new();
    fake.restore = (RestoreOutcome::RemovedOrphanWrapper, String::new());
    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_OK
    );
    assert!(fake.output().contains(
        "removed our Tools/yt-dlp.exe so VRChat redownloads its yt-dlp on next session."
    ));

    let mut fake = Fake::new();
    fake.tools = None;
    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_OK
    );
    assert!(
        fake.output()
            .contains("[uninstall] restore-yt-dlp skipped: VRChat Tools dir not found")
    );
    assert!(!fake.events().iter().any(|text| text.starts_with("restore")));
}

#[test]
fn wipe_and_wininet_failures_are_counted_but_do_not_stop_later_steps() {
    let installation = install(false);
    let mut fake = Fake::new();
    fake.wininet = Err("registry denied".to_owned());
    fake.locked = HashSet::from([PathBuf::from(r"C:\pd")]);
    fake.existing = RefCell::new(roots().into_iter().collect());
    fake.spawn_ok = false;
    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_ERRORS
    );
    let errors = fake.errors();
    assert!(errors.contains("[uninstall] restore-wininet-limit ERROR registry denied"));
    assert!(errors.contains(r"[uninstall] could not wipe C:\pd: access denied"));
    assert!(
        errors.contains("[uninstall] schedule-self-delete ERROR could not start cmd.exe: denied")
    );
    assert!(
        fake.output()
            .contains("[uninstall] wipe-state directories_wiped=2")
    );
    assert!(fake.output().contains("[uninstall] wipe-state ok"));
    assert_eq!(
        fake.output.borrow().last().map(String::as_str),
        Some("Uninstall finished with 2 non-fatal error(s) \u{2014} see messages above.")
    );
}
