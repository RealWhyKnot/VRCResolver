use super::*;

#[test]
fn up_to_date_install_exits_cleanly_without_prompting() {
    let world = world();
    let mut fake = Fake::new(&world.install, &world.temporary_directory);
    fake.latest("v2026.10.1.0", "");
    assert_eq!(fake.run(), EXIT_OK);
    assert_eq!(
        *fake.output.borrow(),
        vec![
            "Current version: 2026.10.1.0".to_owned(),
            "You're on the latest version.".to_owned()
        ]
    );
    assert!(!fake.prompted.get());
}

#[test]
fn missing_watchdog_fails_with_the_install_dir_hint() {
    let world = world();
    fs::remove_file(world.install.join("vrcresolver.exe"))
        .unwrap_or_else(|error| panic!("{error}"));
    let fake = Fake::new(&world.install, &world.temporary_directory);
    assert_eq!(fake.run(), EXIT_FAILED);
    assert!(
        fake.errors()
            .starts_with("Updater failed: vrcresolver.exe was not found next to the updater"),
        "{}",
        fake.errors()
    );
}

#[test]
fn declined_prompt_skips_without_touching_the_install() {
    let world = world();
    let mut fake = Fake::new(&world.install, &world.temporary_directory);
    fake.latest("v2026.10.2.0", &format!("SHA256: {FIRST_SHA}"));
    fake.answer = false;
    assert_eq!(fake.run(), EXIT_OK);
    assert_eq!(
        fake.output.borrow().last().map(String::as_str),
        Some("Skipped.")
    );
    assert_eq!(
        names(&world.temporary_directory),
        <[std::string::String; 0]>::default()
    );
    assert!(!fake.stopped.get());
}

#[test]
fn checksum_mismatch_refuses_and_deletes_the_download() {
    let world = world();
    let (bytes, _) = release_zip(&world.temporary_directory);
    let mut fake = Fake::new(&world.install, &world.temporary_directory);
    fake.latest("v2026.10.2.0", &format!("SHA256: {FIRST_SHA}"));
    fake.zip_bytes = bytes;
    assert_eq!(fake.run(), EXIT_SHA_MISMATCH);
    assert!(
        fake.errors().starts_with(
            "Refusing to install: SHA256 mismatch.\n  url=https://dl/vrcresolver.zip\n  expected="
        ),
        "{}",
        fake.errors()
    );
    assert_eq!(
        names(&world.temporary_directory),
        <[std::string::String; 0]>::default()
    );
    assert!(!fake.stopped.get());
    assert_eq!(read(&world.install.join("vrcresolver.exe")), "old watchdog");
}

#[test]
fn full_update_installs_stages_the_updater_and_relaunches() {
    let world = world();
    let (bytes, sha) = release_zip(&world.temporary_directory);
    let mut fake = Fake::new(&world.install, &world.temporary_directory);
    fake.latest(
        "v2026.10.2.0",
        &format!("SHA256: {}", sha.to_ascii_lowercase()),
    );
    fake.zip_bytes = bytes;
    assert_eq!(fake.run(), EXIT_OK, "{}", fake.errors());
    assert!(fake.stopped.get());
    assert_eq!(
        *fake.launched.borrow(),
        Some((world.install.join("vrcresolver.exe"), world.install.clone()))
    );
    assert_eq!(read(&world.install.join("vrcresolver.exe")), "new watchdog");
    assert_eq!(read(&world.install.join("tools/yt-dlp.exe")), "new shim");
    assert_eq!(
        read(&world.install.join("vrcresolver.Updater.exe")),
        "running updater"
    );
    assert_eq!(
        read(&world.install.join("vrcresolver.Updater.next.exe")),
        "new updater"
    );
    assert!(
        names(&world.temporary_directory).is_empty(),
        "{:?}",
        names(&world.temporary_directory)
    );
    assert_eq!(
        fake.output.borrow().last().map(String::as_str),
        Some("Update installed. Relaunching watchdog...")
    );
    assert!(
        fake.logs
            .borrow()
            .iter()
            .any(|line| line == "[updater] expected-sha256 matched (64 chars)")
    );
}

#[test]
fn non_json_and_error_responses_fail_with_a_clear_message() {
    let world = world();
    let mut fake = Fake::new(&world.install, &world.temporary_directory);
    fake.respond(
        STABLE_LATEST_URL,
        200,
        "text/html",
        "<html>maintenance</html>",
    );
    assert_eq!(fake.run(), EXIT_FAILED);
    assert!(
        fake.errors()
            .contains("returned non-JSON content (Content-Type: text/html)"),
        "{}",
        fake.errors()
    );

    let mut fake = Fake::new(&world.install, &world.temporary_directory);
    fake.respond(STABLE_LATEST_URL, 503, "application/json", "{}");
    assert_eq!(fake.run(), EXIT_FAILED);
    assert_eq!(
        fake.errors(),
        "Updater failed: GitHub releases API returned HTTP 503."
    );
}
