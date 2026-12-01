use super::*;

#[test]
fn elevation_outcomes_fall_back_to_http_with_the_csharp_messages() {
    for (behaviour, needle) in [
        (
            Behaviour::ExitOkWithoutTrust,
            "HTTPS setup did not complete; falling back to HTTP relay.",
        ),
        (
            Behaviour::TimedOut,
            "HTTPS elevation child still running after 60s -- falling back to HTTP.",
        ),
    ] {
        let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
        let host = FakeHost::new(behaviour, &dir);
        let clock = ManualClock::utc(NOW);
        let (relay_tls, output) = manager(&host, &clock);
        assert!(relay_tls.ensure_ready(51234).is_none());
        assert!(output.logs().contains(needle), "{}", output.logs());
    }
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let host = FakeHost::new(Behaviour::ExitCode(1), &dir);
    let clock = ManualClock::utc(NOW);
    let (relay_tls, output) = manager(&host, &clock);
    assert!(relay_tls.ensure_ready(51234).is_none());
    assert!(!output.logs().contains("falling back"), "{}", output.logs());
}

#[test]
fn privileged_ports_never_prompt() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let host = FakeHost::new(Behaviour::RunChild, &dir);
    let clock = ManualClock::utc(NOW);
    let (relay_tls, _) = manager(&host, &clock);
    assert!(relay_tls.ensure_ready(443).is_none());
    assert_eq!(host.elevations(), <[std::string::String; 0]>::default());
}

#[test]
fn bootstrap_child_refuses_bad_input_without_touching_the_store() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let host = FakeHost::new(Behaviour::RunChild, &dir);
    let good = hex::encode(
        tls::generate(now())
            .unwrap_or_else(|error| panic!("{error}"))
            .cert_der,
    );
    let ca = hex::encode(custom_cert(
        "localhost.youtube.com",
        &["localhost.youtube.com"],
        true,
        ExtendedKeyUsagePurpose::ServerAuth,
    ));
    for (arguments, needle) in [
        (vec![], "invalid port."),
        (vec!["80".to_owned(), good.clone()], "invalid port."),
        (vec!["x".to_owned(), good], "invalid port."),
        (vec!["51234".to_owned()], "invalid certificate."),
        (
            vec!["51234".to_owned(), "zz".to_owned()],
            "invalid certificate.",
        ),
        (vec!["51234".to_owned(), ca], "certificate is a CA"),
    ] {
        let (console, output) = capture_console();
        assert_eq!(
            tls::run_bootstrap(&arguments, &host, &host.paths, &console, now()),
            2,
            "{arguments:?}"
        );
        assert!(
            output.logs().contains(needle),
            "{arguments:?}: {}",
            output.logs()
        );
        assert_eq!(
            output.text(),
            "  Secure video setup failed.\n",
            "{arguments:?}"
        );
    }
    assert_eq!(
        host.certs(MachineStore::Root),
        <[std::vec::Vec<u8>; 0]>::default()
    );
}

#[test]
fn removal_check_only_asks_for_elevation_when_something_is_left() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let mut host = FakeHost::new(Behaviour::RunChild, &dir);
    let foreign = custom_cert(
        "Some Vendor Root",
        &["vendor.example"],
        true,
        ExtendedKeyUsagePurpose::ServerAuth,
    );
    host.seed(MachineStore::Root, foreign);
    fs::create_dir_all(&host.paths.state_dir).unwrap_or_else(|error| panic!("{error}"));
    fs::write(host.paths.state_dir.join("relay_last_port.txt"), "51234")
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(!tls::needs_removal(&host, &host.paths));
    assert_eq!(tls::run_check(&host, &host.paths), tls::CHECK_CLEAN);

    host.seed(
        MachineStore::My,
        tls::generate(now())
            .unwrap_or_else(|error| panic!("{error}"))
            .cert_der,
    );
    assert_eq!(tls::run_check(&host, &host.paths), tls::CHECK_NEEDS_REMOVAL);
    host.stores
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
    assert!(!tls::needs_removal(&host, &host.paths));

    fs::create_dir_all(&host.paths.program_data_root).unwrap_or_else(|error| panic!("{error}"));
    fs::write(host.paths.program_data_root.join(LEGACY_PFX_FILE), "x")
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(tls::needs_removal(&host, &host.paths));
    fs::remove_file(host.paths.program_data_root.join(LEGACY_PFX_FILE))
        .unwrap_or_else(|error| panic!("{error}"));
    fs::create_dir_all(&host.paths.legacy_program_data_root)
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(tls::needs_removal(&host, &host.paths));
    fs::remove_dir(&host.paths.legacy_program_data_root).unwrap_or_else(|error| panic!("{error}"));
    assert!(!tls::needs_removal(&host, &host.paths));

    host.store_read_fails = true;
    assert!(tls::needs_removal(&host, &host.paths));
    assert_eq!(host.elevations(), <[std::string::String; 0]>::default());
}
