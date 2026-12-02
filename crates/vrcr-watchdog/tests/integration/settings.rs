use std::fs;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;
use vrcr_watchdog::settings::Store;

fn store(dir: &TempDir) -> (Store, Arc<Mutex<Vec<String>>>) {
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let sink = std::sync::Arc::clone(&warnings);
    let store = Store::new(
        dir.path().join("settings.json"),
        Box::new(move |word| {
            if let Ok(mut guard) = sink.lock() {
                guard.push(word.to_owned());
            }
        }),
    );
    (store, warnings)
}

fn names(dir: &TempDir) -> Vec<String> {
    let mut values: Vec<String> = fs::read_dir(dir.path())
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    values.sort();
    values
}

#[test]
fn old_settings_keep_the_beta_choice() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let path = dir.path().join("settings.json");
    let previous = r#"{"schema_version":1,"terminal":{"status_line":false,"animations":false},"relay":{"https":"off"},"maintenance":{"update_check":false,"codec_auto_install":false,"include_prereleases":true},"playback":{"high_quality":true}}"#;
    fs::write(&path, previous).unwrap_or_else(|error| panic!("{error}"));
    let (preferences, warnings) = store(&dir);
    assert!(preferences.include_prereleases());
    assert_eq!(fs::read_to_string(&path).unwrap_or_default(), previous);
    assert_eq!(
        warnings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len(),
        0
    );
}

#[test]
fn channel_changes_rewrite_only_the_remaining_preference() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let (preferences, _) = store(&dir);
    assert!(!preferences.include_prereleases());
    preferences
        .set_include_prereleases(true)
        .unwrap_or_else(|error| panic!("{error}"));
    let (reopened, _) = store(&dir);
    assert!(reopened.include_prereleases());
    assert_eq!(
        fs::read_to_string(dir.path().join("settings.json")).unwrap_or_default(),
        r#"{"schema_version":1,"maintenance":{"include_prereleases":true}}"#
    );
    reopened
        .set_include_prereleases(false)
        .unwrap_or_else(|error| panic!("{error}"));
    let (reopened, _) = store(&dir);
    assert!(!reopened.include_prereleases());
}

#[test]
fn invalid_preferences_fall_back_to_stable() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    fs::write(dir.path().join("settings.json"), "not json")
        .unwrap_or_else(|error| panic!("{error}"));
    let (preferences, warnings) = store(&dir);
    assert!(!preferences.include_prereleases());
    assert_eq!(names(&dir).len(), 1);
    assert!(names(&dir)[0].starts_with("settings.json.invalid."));
    assert_eq!(
        warnings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len(),
        1
    );
}

#[test]
fn failed_channel_write_preserves_the_previous_choice() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let (preferences, _) = store(&dir);
    preferences
        .set_include_prereleases(true)
        .unwrap_or_else(|error| panic!("{error}"));
    fs::create_dir(dir.path().join("settings.json.new")).unwrap_or_else(|error| panic!("{error}"));
    assert!(preferences.set_include_prereleases(false).is_err());
    assert!(preferences.include_prereleases());
    let (reopened, _) = store(&dir);
    assert!(reopened.include_prereleases());
}

#[test]
fn skipped_version_round_trips_with_the_channel() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let (preferences, _) = store(&dir);
    assert_eq!(preferences.skipped_version(), None);
    preferences
        .set_include_prereleases(true)
        .unwrap_or_else(|error| panic!("{error}"));
    preferences
        .set_skipped_version(Some("  2026.11.24.0 \n"))
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        fs::read_to_string(dir.path().join("settings.json")).unwrap_or_default(),
        r#"{"schema_version":1,"maintenance":{"include_prereleases":true,"skipped_version":"2026.11.24.0"}}"#
    );
    let (reopened, warnings) = store(&dir);
    assert!(reopened.include_prereleases());
    assert_eq!(reopened.skipped_version().as_deref(), Some("2026.11.24.0"));
    assert_eq!(
        warnings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len(),
        0
    );
}

#[test]
fn blank_skipped_version_clears_it() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let (preferences, _) = store(&dir);
    preferences
        .set_skipped_version(Some("2026.11.24.0"))
        .unwrap_or_else(|error| panic!("{error}"));
    preferences
        .set_skipped_version(Some("   "))
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(preferences.skipped_version(), None);
    assert_eq!(
        fs::read_to_string(dir.path().join("settings.json")).unwrap_or_default(),
        r#"{"schema_version":1,"maintenance":{"include_prereleases":false}}"#
    );
}

#[test]
fn switching_channels_clears_the_skip_but_resaving_keeps_it() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    fs::write(
        dir.path().join("settings.json"),
        r#"{"schema_version":1,"maintenance":{"include_prereleases":false,"skipped_version":"2026.11.24.0"}}"#,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let (preferences, _) = store(&dir);
    preferences
        .set_include_prereleases(false)
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        preferences.skipped_version().as_deref(),
        Some("2026.11.24.0")
    );
    preferences
        .set_include_prereleases(true)
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(preferences.skipped_version(), None);
    let (reopened, _) = store(&dir);
    assert!(reopened.include_prereleases());
    assert_eq!(reopened.skipped_version(), None);
}

#[test]
fn settings_without_reports_load_as_off_and_not_asked_without_rewriting() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let path = dir.path().join("settings.json");
    for previous in [
        r#"{"schema_version":1,"maintenance":{"include_prereleases":true}}"#,
        r#"{"schema_version":1,"maintenance":{"include_prereleases":true},"reports":null}"#,
        r#"{"schema_version":1,"maintenance":{"include_prereleases":true},"reports":{}}"#,
    ] {
        fs::write(&path, previous).unwrap_or_else(|error| panic!("{error}"));
        let (preferences, warnings) = store(&dir);
        assert!(!preferences.reports_enabled(), "{previous}");
        assert!(!preferences.reports_prompted(), "{previous}");
        assert!(preferences.include_prereleases(), "{previous}");
        assert_eq!(fs::read_to_string(&path).unwrap_or_default(), previous);
        assert!(
            warnings
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty()
        );
    }
}

#[test]
fn a_missing_settings_file_starts_with_reports_off_and_not_asked() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let (preferences, _) = store(&dir);
    assert!(!preferences.reports_enabled());
    assert!(!preferences.reports_prompted());
    assert!(!dir.path().join("settings.json").exists());
}

#[test]
fn the_reports_choice_round_trips_and_keeps_the_update_preferences() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let path = dir.path().join("settings.json");
    fs::write(
        &path,
        r#"{"schema_version":1,"maintenance":{"include_prereleases":true,"skipped_version":"2026.11.24.0"}}"#,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let (preferences, _) = store(&dir);
    preferences
        .record_reports_choice(true)
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        fs::read_to_string(&path).unwrap_or_default(),
        r#"{"schema_version":1,"maintenance":{"include_prereleases":true,"skipped_version":"2026.11.24.0"},"reports":{"enabled":true,"prompted":true}}"#
    );
    let (reopened, _) = store(&dir);
    assert!(reopened.reports_enabled());
    assert!(reopened.reports_prompted());
    assert!(reopened.include_prereleases());
    assert_eq!(reopened.skipped_version().as_deref(), Some("2026.11.24.0"));
    reopened
        .record_reports_choice(false)
        .unwrap_or_else(|error| panic!("{error}"));
    let (reopened, _) = store(&dir);
    assert!(!reopened.reports_enabled());
    assert!(reopened.reports_prompted());
    assert_eq!(
        fs::read_to_string(&path).unwrap_or_default(),
        r#"{"schema_version":1,"maintenance":{"include_prereleases":true,"skipped_version":"2026.11.24.0"},"reports":{"enabled":false,"prompted":true}}"#
    );
}

#[test]
fn a_failed_reports_write_keeps_the_previous_choice() {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let (preferences, _) = store(&dir);
    fs::create_dir(dir.path().join("settings.json.new")).unwrap_or_else(|error| panic!("{error}"));
    assert!(preferences.record_reports_choice(true).is_err());
    assert!(!preferences.reports_enabled());
    assert!(!preferences.reports_prompted());
}
