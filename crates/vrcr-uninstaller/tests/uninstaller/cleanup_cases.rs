use super::*;

#[test]
fn state_roots_cover_current_and_legacy_locations() {
    let paths = AppPaths::new(r"C:\Users\me\AppData\Local", r"C:\ProgramData");
    let roots: Vec<String> = state_roots(&paths)
        .iter()
        .map(|path| path.to_string_lossy().replace('/', "\\"))
        .collect();
    assert_eq!(
        roots,
        vec![
            r"C:\Users\me\AppData\LocalLow\vrcresolver",
            r"C:\Users\me\AppData\LocalLow\WKVRCProxy",
            r"C:\Users\me\AppData\Local\WKVRCProxy",
            r"C:\ProgramData\vrcresolver",
            r"C:\ProgramData\WKVRCProxy",
        ]
    );
}

#[test]
fn self_delete_only_removes_the_uninstaller_and_an_empty_folder() {
    assert_eq!(
        rmdir_log_name(&stamp()),
        "vrcresolver-uninstall-rmdir-20261004070509.log"
    );
    let dir = Path::new(r"C:\My Apps\vrcresolver");
    let executable = dir.join("vrcresolver.Uninstaller.exe");
    let arguments = self_delete_arguments(dir, &executable, Path::new(r"C:\Temp\x.log"));
    assert_eq!(
        arguments.as_deref(),
        Ok(
            r#"/c (ping 127.0.0.1 -n 4 > nul) & (del /f /q "C:\My Apps\vrcresolver\vrcresolver.Uninstaller.exe" & rmdir "C:\My Apps\vrcresolver") > "C:\Temp\x.log" 2>&1"#
        )
    );
    assert!(!arguments.unwrap_or_default().contains("/s"));
    let executable = Path::new(r"C:\a\u.exe");
    assert!(self_delete_arguments(Path::new("C:\\a\"b"), executable, Path::new("x")).is_err());
    assert!(self_delete_arguments(Path::new(r"C:\a"), executable, Path::new("x\"y")).is_err());
    assert!(
        self_delete_arguments(
            Path::new(r"C:\a"),
            Path::new("C:\\a\\u\".exe"),
            Path::new("x")
        )
        .is_err()
    );
    assert!(
        self_delete_arguments(Path::new(r"C:\%USERPROFILE%"), executable, Path::new("x")).is_err()
    );
}

#[test]
fn install_files_merge_the_shipped_list_with_the_manifest() {
    let relative = |part: &str| part.split('/').collect::<PathBuf>();
    let bare = install_files(None);
    assert_eq!(bare.len(), SHIPPED_FILES.len());
    for name in SHIPPED_FILES {
        assert!(bare.contains(&relative(name)), "{name}");
    }
    let manifest = "aa\t1\tVRCResolver.exe\naa\t2\tdata/extra/new.bin\naa\t3\t../outside.txt\naa\t4\tC:\\evil.txt\nbroken\n";
    let files = install_files(Some(manifest));
    assert_eq!(files.len(), SHIPPED_FILES.len() + 1);
    assert!(files.contains(&relative("data/extra/new.bin")));
    assert!(!files.iter().any(|path| {
        let text = path.to_string_lossy();
        text.contains("outside") || text.contains("evil")
    }));
    assert_eq!(
        install_subdirs(&files),
        vec![relative("data/extra"), relative("data"), relative("tools")]
    );
}

#[test]
fn extracted_into_a_shared_folder_only_our_files_go() {
    let installation = full_install(&["data/extra.bin"]);
    let user_files = [
        "holiday.jpg",
        "Projects/report.docx",
        "data/notes.txt",
        "tools/other.exe",
    ];
    for name in user_files {
        put(&installation.path.join(name), "mine");
    }
    let fake = Fake::new();
    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_OK,
        "{}",
        fake.errors()
    );

    for name in user_files {
        assert!(installation.path.join(name).is_file(), "{name} was deleted");
    }
    for name in SHIPPED_FILES.iter().chain(&["data/extra.bin"]) {
        if *name != "vrcresolver.Uninstaller.exe" {
            assert!(
                !installation.path.join(name).exists(),
                "{name} was left behind"
            );
        }
    }
    assert_eq!(
        entries(&installation.path),
        vec![
            "Projects",
            "data",
            "holiday.jpg",
            "tools",
            "vrcresolver.Uninstaller.exe"
        ]
    );
    assert_eq!(
        fake.events().last(),
        Some(&self_delete_command(&installation))
    );
    assert!(!fake.events().iter().any(|text| text.contains("rmdir /s")));
    assert!(fake.output().contains("[uninstall] remove-files removed=7"));
    assert_eq!(
        fake.output.borrow().last().cloned(),
        Some(format!(
            "VRCResolver uninstalled. Files it didn't install were left in {}.",
            installation.path.display()
        ))
    );
}

#[test]
fn a_folder_with_only_our_files_is_emptied_for_the_self_delete() {
    let installation = full_install(&["data/extra/deep.bin"]);
    let fake = Fake::new();
    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_OK,
        "{}",
        fake.errors()
    );
    assert_eq!(
        entries(&installation.path),
        vec!["vrcresolver.Uninstaller.exe"]
    );
    assert_eq!(
        fake.events().last(),
        Some(&self_delete_command(&installation))
    );
    assert_eq!(
        fake.output.borrow().last().map(String::as_str),
        Some("VRCResolver uninstalled. The install folder will disappear in a moment.")
    );
}

#[test]
fn manifest_paths_outside_the_install_folder_are_never_touched() {
    let installation = full_install(&[]);
    let outside = installation
        .path
        .parent()
        .map(|path| path.join("outside.txt"))
        .unwrap_or_default();
    put(&outside, "mine");
    put(
        &installation.path.join("data/release-manifest.tsv"),
        "AAAA\t1\t../outside.txt\nAAAA\t1\tvrcresolver.exe\n",
    );
    let fake = Fake::new();
    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_OK,
        "{}",
        fake.errors()
    );
    assert!(outside.is_file());
    assert_eq!(
        entries(&installation.path),
        vec!["vrcresolver.Uninstaller.exe"]
    );
}

#[test]
fn a_file_we_cannot_remove_is_reported_and_the_folder_stays() {
    let installation = full_install(&[]);
    let mut fake = Fake::new();
    fake.locked = HashSet::from([installation.path.join("tools").join("yt-dlp.exe")]);
    assert_eq!(
        flow::run(&fake, &installation.executable, &roots()),
        EXIT_ERRORS
    );
    let errors = fake.errors();
    assert!(errors.contains("[uninstall] could not remove"), "{errors}");
    assert!(
        errors.contains("[uninstall] remove-files ERROR 1 file(s) could not be removed"),
        "{errors}"
    );
    assert!(installation.path.join("tools").join("yt-dlp.exe").is_file());
    assert_eq!(
        entries(&installation.path),
        vec!["tools", "vrcresolver.Uninstaller.exe"]
    );
    assert_eq!(
        fake.events().last(),
        Some(&self_delete_command(&installation))
    );
}
