use super::*;

#[test]
fn versions_parse_like_dotnet() {
    assert!(Version::parse("1").is_none());
    assert!(Version::parse("1.2.3.4.5").is_none());
    assert!(Version::parse("1.x").is_none());
    assert!(Version::parse("1.-2").is_none());
    assert!(Version::parse("1..2").is_none());
    assert!(Version::parse("1.2147483648").is_none());
    assert!(Version::parse("1.2") < Version::parse("1.2.0"));
    assert!(Version::parse("1.2.0") < Version::parse("1.2.0.0"));
    assert!(Version::parse("2026.5.10.5") < Version::parse("2026.6.0.0"));
    assert!(Version::parse("2026.10.1.0") > Version::parse("2026.9.30.9"));
    assert_eq!(
        Version::from_tag("vV2026.5.10.0-AAAA"),
        Version::parse("2026.5.10.0")
    );
    assert_eq!(Version::from_tag("garbage-tag"), None);
}

#[test]
fn pick_highest_picks_the_highest_version_not_the_newest() {
    let release = pick(&json!([
        {"tag_name": "v2026.6.0.0-beta", "html_url": "https://example.test/beta", "prerelease": true},
        {"tag_name": "v2026.5.10.5", "html_url": "https://example.test/p5", "prerelease": false}
    ]))
    .unwrap_or_else(|| panic!("none"));
    assert_eq!(release.tag, "v2026.6.0.0-beta");
    assert!(release.prerelease);
}

#[test]
fn pick_highest_prefers_stable_on_a_tie_in_either_order() {
    for list in [
        json!([
            {"tag_name": "v2026.5.10.0-pre1", "html_url": "a", "prerelease": true},
            {"tag_name": "v2026.5.10.0", "html_url": "b", "prerelease": false}
        ]),
        json!([
            {"tag_name": "v2026.5.10.0", "html_url": "b", "prerelease": false},
            {"tag_name": "v2026.5.10.0-pre1", "html_url": "a", "prerelease": true}
        ]),
    ] {
        let release = pick(&list).unwrap_or_else(|| panic!("none"));
        assert_eq!(release.tag, "v2026.5.10.0");
        assert!(!release.prerelease);
    }
}

#[test]
fn pick_highest_keeps_the_first_of_equal_releases() {
    let release = pick(&json!([
        {"tag_name": "v2026.5.10.0", "html_url": "first", "prerelease": false},
        {"tag_name": "V2026.5.10.0", "html_url": "second", "prerelease": false},
        {"tag_name": "v2026.5.10.0-rc", "html_url": "third", "prerelease": true}
    ]))
    .unwrap_or_else(|| panic!("none"));
    assert_eq!(release.html_url, "first");
}

#[test]
fn pick_highest_skips_junk_and_handles_empty() {
    assert_eq!(pick(&json!([])), None);
    assert_eq!(pick(&json!({"tag_name": "v1.0"})), None);
    let release = pick(&json!([
        {"tag_name": "garbage-tag", "html_url": "x", "prerelease": false},
        "not an object",
        {"html_url": "no tag"},
        {"tag_name": "v2026.5.10.0", "html_url": "y", "prerelease": false}
    ]))
    .unwrap_or_else(|| panic!("none"));
    assert_eq!(release.tag, "v2026.5.10.0");
    let release = pick(&json!([
        {"tag_name": "v2026.5.10.0-AAAA", "html_url": "x", "prerelease": true},
        {"tag_name": "v2026.5.9.5", "html_url": "y", "prerelease": false}
    ]))
    .unwrap_or_else(|| panic!("none"));
    assert_eq!(release.tag, "v2026.5.10.0-AAAA");
}

#[test]
fn available_message_only_for_a_newer_remote() {
    let stable = json!({"tag_name": "v2026.10.14.0", "html_url": "https://example.test/r", "prerelease": false});
    assert_eq!(
        update::available_message(&stable, false, "2026.10.13.2").as_deref(),
        Some("version v2026.10.14.0 is available; type update to install (https://example.test/r)")
    );
    assert_eq!(
        update::available_message(&stable, false, "2026.10.14.0"),
        None
    );
    assert_eq!(
        update::available_message(&stable, false, "2026.10.15.0"),
        None
    );
    assert_eq!(
        update::available_message(&stable, false, "not-a-version"),
        None
    );
    assert!(update::available_message(&stable, false, "2026.10.13.2-C0A0").is_some());
    assert_eq!(
        update::available_message(&stable, false, "2026.10.14.0-C0A0"),
        None
    );
    let bare = json!({"tag_name": "v9.0", "prerelease": true});
    assert_eq!(
        update::available_message(&bare, false, "1.0").as_deref(),
        Some("version v9.0 (prerelease) is available; type update to install")
    );
    let list = json!([{"tag_name": "v9.0-rc", "html_url": "u", "prerelease": true}]);
    assert_eq!(
        update::available_message(&list, true, "1.0").as_deref(),
        Some("version v9.0-rc (prerelease) is available; type update to install (u)")
    );
    assert_eq!(update::available_message(&list, false, "1.0"), None);
}

#[test]
fn check_asks_the_channel_endpoint() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    for pre in [false, true] {
        let seen = std::sync::Arc::clone(&asked);
        let outcome = block_on(update::check(pre, "1.0", move |url| {
            lock(&seen).push(url);
            async { Some(r#"[{"tag_name":"v2.0"}]"#.to_owned()) }
        }));
        assert_eq!(matches!(outcome, CheckOutcome::UpdateAvailable(_)), pre);
    }
    assert_eq!(
        *lock(&asked),
        vec![update::STABLE_LATEST_URL, update::ANY_RELEASES_URL]
    );
}

#[test]
fn check_tells_failures_apart_from_up_to_date() {
    assert!(matches!(
        block_on(update::check(false, "1.0", |_| async { None })),
        CheckOutcome::Failed(_)
    ));
    assert!(matches!(
        block_on(update::check(false, "1.0", |_| async {
            Some("<html>".to_owned())
        })),
        CheckOutcome::Failed(_)
    ));
    assert_eq!(
        block_on(update::check(false, "1.0", |_| async {
            Some(r#"{"tag_name":"v1.0"}"#.to_owned())
        })),
        CheckOutcome::UpToDate
    );
}

#[test]
fn release_body_is_trimmed_and_blank_becomes_none() {
    let body = |text: &str| {
        update::pick_single(&json!({"tag_name": "v2.0", "body": text}))
            .unwrap_or_else(|| panic!("release"))
            .body
    };
    assert_eq!(
        body("  Faster resolves.\n\n"),
        Some("Faster resolves.".to_owned())
    );
    assert_eq!(body(" \r\n\t "), None);
    assert_eq!(body(""), None);
    let missing =
        update::pick_single(&json!({"tag_name": "v2.0"})).unwrap_or_else(|| panic!("release"));
    assert_eq!(missing.body, None);
    let null = update::pick_single(&json!({"tag_name": "v2.0", "body": null}))
        .unwrap_or_else(|| panic!("release"));
    assert_eq!(null.body, None);
}

#[test]
fn notes_url_prefers_a_github_link_and_falls_back_to_the_tag_page() {
    let release = |url: &str| Release {
        tag: "v2026.11.24.0".to_owned(),
        html_url: url.to_owned(),
        body: None,
        prerelease: false,
    };
    let github = "https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.11.24.0";
    assert_eq!(release(github).notes_url(), github);
    for bad in [
        "",
        "http://github.com/x/y",
        "https://example.test/releases/v1",
        "https://github.com/",
        "https://github.com/a b",
        "https://github.com/a\nb",
    ] {
        assert_eq!(release(bad).notes_url(), github, "{bad}");
    }
    let odd_tag = Release {
        tag: "v1\"><a href=\"x".to_owned(),
        html_url: String::new(),
        body: None,
        prerelease: false,
    };
    assert_eq!(
        odd_tag.notes_url(),
        "https://github.com/RealWhyKnot/VRCResolver/releases"
    );
}

#[test]
fn update_announcement_uses_the_release_tag_and_keeps_the_log_detail() {
    let CheckOutcome::UpdateAvailable(release) = block_on(update::check(true, "1.0", |_| async {
        Some(r#"[{"tag_name":"v2.0-rc","html_url":"https://example.test/releases/v2.0-rc","prerelease":true}]"#.to_owned())
    })) else {
        panic!("newer release");
    };
    assert_eq!(release.tag, "v2.0-rc");
    let (console, output) = capture_console();
    release.announce(&console);
    assert_eq!(
        output.text(),
        "  Version 2.0-rc is available. Type update to install it.\n"
    );
    assert!(output.logs().contains(
        "[update] version v2.0-rc (prerelease) is available; type update to install (example.test"
    ));
}

#[test]
fn updater_command_carries_the_request_env() {
    let install = std::env::temp_dir().join("vrcresolver");
    let command = update::updater_command(&install);
    assert_eq!(
        Path::new(command.get_program()),
        install.join("vrcresolver.Updater.exe")
    );
    assert_eq!(command.get_current_dir(), Some(install.as_path()));
    let env: Vec<_> = command.get_envs().collect();
    assert_eq!(
        env,
        vec![(
            std::ffi::OsStr::new(update::UPDATE_REQUESTED_ENV),
            Some(std::ffi::OsStr::new("1"))
        )]
    );
}

#[test]
fn start_update_reports_missing_failed_and_started() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let gate = UpdateGate::default();
    let missing = gate.start(dir.path(), |_, _| panic!("must not spawn"));
    assert_eq!(missing, UpdateStart::UpdaterMissing);
    fs::write(dir.path().join(update::UPDATER_EXECUTABLE), b"x")
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        gate.start(dir.path(), |_, _| Err(std::io::Error::other("nope"))),
        UpdateStart::Failed
    );
    assert!(!gate.is_running());
    let spawned = Arc::new(Mutex::new(None));
    let slot = std::sync::Arc::clone(&spawned);
    assert_eq!(
        gate.start(dir.path(), move |command, _| {
            *lock(&slot) = Some(command.get_program().to_owned());
            Ok(())
        }),
        UpdateStart::Started
    );
    assert_eq!(
        lock(&spawned).clone().map(std::path::PathBuf::from),
        Some(dir.path().join(update::UPDATER_EXECUTABLE))
    );
}

#[test]
fn update_gate_allows_one_updater_until_it_exits() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    fs::write(dir.path().join(update::UPDATER_EXECUTABLE), b"x")
        .unwrap_or_else(|error| panic!("{error}"));
    let gate = UpdateGate::default();
    let held = Arc::new(Mutex::new(None));
    let slot = std::sync::Arc::clone(&held);
    assert_eq!(
        gate.start(dir.path(), move |_, ticket| {
            *lock(&slot) = Some(ticket);
            Ok(())
        }),
        UpdateStart::Started
    );
    let console_gate = gate.clone();
    assert!(console_gate.is_running());
    assert_eq!(
        console_gate.start(dir.path(), |_, _| panic!("must not spawn twice")),
        UpdateStart::AlreadyRunning
    );
    drop(lock(&held).take());
    assert!(!console_gate.is_running());
    assert_eq!(gate.start(dir.path(), |_, _| Ok(())), UpdateStart::Started);
}

#[test]
fn staged_updater_replaces_the_stale_one() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let root = dir.path();
    fs::write(root.join("vrcresolver.Updater.exe"), "OLD")
        .unwrap_or_else(|error| panic!("{error}"));
    fs::write(root.join("vrcresolver.Updater.next.exe"), "NEW")
        .unwrap_or_else(|error| panic!("{error}"));
    let (console, output) = capture_console();
    assert!(update::apply_staged_updater(
        root,
        &console,
        &Log::disabled()
    ));
    assert_eq!(
        fs::read_to_string(root.join("vrcresolver.Updater.exe")).unwrap_or_default(),
        "NEW"
    );
    assert!(!root.join("vrcresolver.Updater.next.exe").exists());
    let names: Vec<String> = fs::read_dir(root)
        .unwrap_or_else(|error| panic!("{error}"))
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["vrcresolver.Updater.exe".to_owned()]);
    assert!(
        output
            .logs()
            .contains("updater refreshed for future updates.")
    );
}

#[test]
fn staged_updater_installs_when_no_updater_exists_yet() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    fs::write(dir.path().join("vrcresolver.Updater.next.exe"), "NEW")
        .unwrap_or_else(|error| panic!("{error}"));
    let (console, _) = capture_console();
    assert!(update::apply_staged_updater(
        dir.path(),
        &console,
        &Log::disabled()
    ));
    assert_eq!(
        fs::read_to_string(dir.path().join("vrcresolver.Updater.exe")).unwrap_or_default(),
        "NEW"
    );
}

#[test]
fn staged_updater_ignores_pre_rename_names_and_noops_without_a_stage() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let root = dir.path();
    fs::write(root.join("WKVRCProxy.Updater.exe"), "OLD-REAL-UPDATER")
        .unwrap_or_else(|error| panic!("{error}"));
    fs::write(root.join("WKVRCProxy.Updater.next.exe"), "LAUNCHER")
        .unwrap_or_else(|error| panic!("{error}"));
    fs::write(root.join("vrcresolver.Updater.exe"), "OLD")
        .unwrap_or_else(|error| panic!("{error}"));
    let (console, _) = capture_console();
    assert!(!update::apply_staged_updater(
        root,
        &console,
        &Log::disabled()
    ));
    assert_eq!(
        fs::read_to_string(root.join("WKVRCProxy.Updater.exe")).unwrap_or_default(),
        "OLD-REAL-UPDATER"
    );
    assert_eq!(
        fs::read_to_string(root.join("vrcresolver.Updater.exe")).unwrap_or_default(),
        "OLD"
    );
}

#[cfg(windows)]
#[test]
fn staged_updater_keeps_the_old_one_when_the_stage_cannot_move_in() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let root = dir.path();
    fs::write(root.join("vrcresolver.Updater.exe"), "OLD")
        .unwrap_or_else(|error| panic!("{error}"));
    fs::write(root.join("vrcresolver.Updater.next.exe"), "NEW")
        .unwrap_or_else(|error| panic!("{error}"));
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(root.join("vrcresolver.Updater.next.exe"))
        .unwrap_or_else(|error| panic!("{error}"));
    let log_path = root.join("w.log");
    let (console, output) = capture_console();
    let applied = update::apply_staged_updater(root, &console, &Log::to_file(&log_path));
    drop(held);
    assert!(!applied);
    assert_eq!(
        fs::read_to_string(root.join("vrcresolver.Updater.exe")).unwrap_or_default(),
        "OLD"
    );
    assert!(root.join("vrcresolver.Updater.next.exe").is_file());
    assert!(
        output
            .logs()
            .contains("could not refresh updater yet; it will retry on next launch.")
    );
    assert!(
        fs::read_to_string(&log_path)
            .unwrap_or_default()
            .contains("[update] staged updater repair failed: ")
    );
    let leftovers = fs::read_dir(root)
        .unwrap_or_else(|error| panic!("{error}"))
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().contains(".old-"))
        .count();
    assert_eq!(leftovers, 0);
}

#[test]
fn the_update_check_client_builds_with_the_platform_tls_config() {
    let client = vrcr_watchdog::maintenance::update::github_client("v2026.11.25.0");
    assert!(client.is_ok(), "{:?}", client.err());
}
