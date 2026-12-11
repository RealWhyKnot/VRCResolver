use std::fs::File;
use std::io::BufReader;
use std::path::Path;

const MIB: u64 = 1024 * 1024;

pub fn extract_zip(zip: &Path, destination: &Path) -> Result<(), String> {
    let file =
        File::open(zip).map_err(|error| format!("could not open {}: {error}", zip.display()))?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|error| format!("release zip is unreadable: {error}"))?;
    archive
        .extract(destination)
        .map_err(|error| format!("could not extract release zip: {error}"))?;
    #[cfg(unix)]
    ensure_unix_executables(destination);
    Ok(())
}

#[cfg(unix)]
fn ensure_unix_executables(root: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    let names = [
        crate::WATCHDOG_EXECUTABLE,
        crate::UPDATER_EXECUTABLE,
        crate::STAGED_UPDATER_EXECUTABLE,
        "vrcresolver-uninstaller",
    ];
    for name in names {
        let path = root.join(name);
        if path.is_file() {
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
        }
    }
}

pub fn check_free_space(total: u64, free: Option<u64>, drive: &str) -> Result<(), String> {
    let Some(free) = free else {
        return Ok(());
    };
    let needed = total.saturating_add(total / 2);
    if free < needed {
        return Err(format!(
            "Insufficient free space on {drive} for download (need ~{} MiB, have {} MiB).",
            needed / MIB,
            free / MIB
        ));
    }
    Ok(())
}
