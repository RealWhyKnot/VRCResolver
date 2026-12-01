use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::Duration;

use vrcr_shared::install_manifest::manifest_paths;
pub use vrcr_shared::install_manifest::normalize_relative;

use crate::{
    LEGACY_WATCHDOG_EXECUTABLE, MANIFEST_RELATIVE_PATH, STAGED_UPDATER_EXECUTABLE,
    UPDATER_EXECUTABLE, WATCHDOG_EXECUTABLE,
};

const MOVE_RETRIES: u32 = 3;
const MOVE_RETRY_DELAY: Duration = Duration::from_millis(200);

pub fn safe_install_path(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let relative_path = normalize_relative(relative)
        .ok_or_else(|| format!("Unsafe release manifest path: {relative}"))?;
    if relative_path
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(format!(
            "Release path escapes install directory: {relative}"
        ));
    }
    Ok(root.join(relative_path))
}

fn key(relative_path: &Path) -> String {
    relative_path
        .to_string_lossy()
        .replace('\\', "/")
        .to_lowercase()
}

pub fn read_manifest_paths(root: &Path) -> BTreeMap<String, String> {
    let mut paths = BTreeMap::new();
    let Ok(manifest) = safe_install_path(root, MANIFEST_RELATIVE_PATH) else {
        return paths;
    };
    let Ok(text) = fs::read_to_string(manifest) else {
        return paths;
    };
    for relative_path in manifest_paths(&text) {
        paths.insert(
            key(&relative_path),
            relative_path.to_string_lossy().replace('\\', "/"),
        );
    }
    paths
}

fn contains_watchdog(dir: &Path) -> bool {
    dir.join(WATCHDOG_EXECUTABLE).is_file() || dir.join(LEGACY_WATCHDOG_EXECUTABLE).is_file()
}

pub fn resolve_payload_root(extract_root: &Path) -> Result<PathBuf, String> {
    if contains_watchdog(extract_root) {
        return Ok(extract_root.to_path_buf());
    }
    let candidates: Vec<PathBuf> = fs::read_dir(extract_root)
        .map_err(|error| format!("could not list {}: {error}", extract_root.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && contains_watchdog(path))
        .collect();
    match candidates.as_slice() {
        [only] => Ok(only.clone()),
        _ => Err(format!(
            "Release zip did not contain a recognizable payload root for {WATCHDOG_EXECUTABLE}."
        )),
    }
}

pub fn ensure_staged_updater_copy(payload_root: &Path) -> Result<(), String> {
    let updater = payload_root.join(UPDATER_EXECUTABLE);
    if !updater.is_file() {
        return Ok(());
    }
    fs::copy(&updater, payload_root.join(STAGED_UPDATER_EXECUTABLE))
        .map(drop)
        .map_err(|error| {
            format!("Failed to stage updater refresh copy in extracted payload: {error}")
        })
}

fn files_under(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut output = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                stack.push(path);
            } else {
                output.push(path);
            }
        }
    }
    output.sort();
    Ok(output)
}

fn suffixed(path: &Path, tag: &str) -> PathBuf {
    let mut name: OsString = path.as_os_str().to_owned();
    name.push(format!(
        ".{tag}-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    PathBuf::from(name)
}

pub fn move_with_retry(source: &Path, destination: &Path) -> io::Result<()> {
    let mut attempt = 1;
    loop {
        match fs::rename(source, destination) {
            Ok(()) => return Ok(()),
            Err(error) if attempt >= MOVE_RETRIES => return Err(error),
            Err(_) => {
                attempt += 1;
                thread::sleep(MOVE_RETRY_DELAY);
            }
        }
    }
}

fn name_is(path: &Path, name: &str) -> bool {
    path.file_name()
        .is_some_and(|text| text.to_string_lossy().eq_ignore_ascii_case(name))
}

fn replace_error(destination: &Path, error: &io::Error) -> String {
    if name_is(destination, "yt-dlp.exe") {
        return format!(
            "Failed to replace {} -- file is locked. Close VRChat (it may be holding yt-dlp.exe) and re-run the updater. ({error})",
            destination.display()
        );
    }
    if name_is(destination, WATCHDOG_EXECUTABLE) || name_is(destination, LEGACY_WATCHDOG_EXECUTABLE)
    {
        return format!(
            "Failed to replace {} -- watchdog process may not have fully exited yet. Wait a few seconds and re-run the updater. ({error})",
            destination.display()
        );
    }
    format!("Failed to replace {}: {error}", destination.display())
}

fn stage(from: &Path, to: &Path) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
    let result = (|| {
        for file in files_under(from)
            .map_err(|error| format!("could not list {}: {error}", from.display()))?
        {
            let relative_path = file
                .strip_prefix(from)
                .map_err(|error| format!("find payload relative path: {error}"))?
                .to_string_lossy()
                .into_owned();
            let target = safe_install_path(to, &relative_path)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
            }
            if name_is(&target, UPDATER_EXECUTABLE) {
                continue;
            }
            let temporary = suffixed(&target, "new");
            fs::copy(&file, &temporary)
                .map_err(|error| format!("could not stage {}: {error}", target.display()))?;
            staged.push((temporary, target));
        }
        Ok(())
    })();
    match result {
        Ok(()) => Ok(staged),
        Err(text) => {
            for (temporary, _) in &staged {
                let _ = fs::remove_file(temporary);
            }
            Err(text)
        }
    }
}

fn swap(
    staged: &[(PathBuf, PathBuf)],
    deletes: &[PathBuf],
    renamed: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), String> {
    for (temporary, destination) in staged {
        if destination.is_file() {
            let backup = suffixed(destination, "old");
            move_with_retry(destination, &backup)
                .map_err(|error| replace_error(destination, &error))?;
            renamed.push((backup, destination.clone()));
        }
        move_with_retry(temporary, destination)
            .map_err(|error| replace_error(destination, &error))?;
    }
    for destination in deletes {
        if !destination.is_file() {
            continue;
        }
        let backup = suffixed(destination, "old");
        move_with_retry(destination, &backup)
            .map_err(|error| replace_error(destination, &error))?;
        renamed.push((backup, destination.clone()));
    }
    Ok(())
}

fn rollback(renamed: &[(PathBuf, PathBuf)]) -> Vec<String> {
    let mut failures = Vec::new();
    for (backup, destination) in renamed {
        let restored = (|| {
            if destination.is_file() {
                fs::remove_file(destination)?;
            }
            fs::rename(backup, destination)
        })();
        if let Err(error) = restored {
            failures.push(format!(
                "{} (backup at {}): {error}",
                destination.display(),
                backup.display()
            ));
        }
    }
    failures
}

pub fn atomic_copy_over(from: &Path, to: &Path) -> Result<(), String> {
    let new_paths = read_manifest_paths(from);
    let old_paths = read_manifest_paths(to);
    let deletes: Vec<PathBuf> = if old_paths.is_empty() || new_paths.is_empty() {
        Vec::new()
    } else {
        old_paths
            .iter()
            .filter(|(key, _)| !new_paths.contains_key(*key))
            .map(|(_, relative_path)| safe_install_path(to, relative_path))
            .collect::<Result<_, _>>()?
    };

    let staged = stage(from, to)?;
    let mut renamed = Vec::new();
    if let Err(primary) = swap(&staged, &deletes, &mut renamed) {
        let failures = rollback(&renamed);
        for (temporary, _) in &staged {
            let _ = fs::remove_file(temporary);
        }
        if failures.is_empty() {
            return Err(primary);
        }
        let list: Vec<String> = failures
            .iter()
            .map(|field| format!("  - {field}"))
            .collect();
        return Err(format!(
            "{primary}\nRollback ALSO failed for {} file(s) -- install may be inconsistent. Manual recovery: in the install dir, find each *.old-<8hex> file listed below and rename it back to its original name (drop the .old-* suffix).\n{}",
            failures.len(),
            list.join("\n")
        ));
    }
    for (backup, _) in &renamed {
        let _ = fs::remove_file(backup);
    }
    Ok(())
}
