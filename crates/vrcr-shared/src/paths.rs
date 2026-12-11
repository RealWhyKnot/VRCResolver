use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::legacy;

pub const PRODUCT_DIR: &str = "vrcresolver";
pub const RENAME_MARKER: &str = ".migrated-from-wkvrcproxy";
pub const LOCALAPP_MARKER: &str = ".migrated-from-localapp";
pub const VRC_TOOLS_DIR_ENV: &str = "VRCRESOLVER_VRC_TOOLS_DIR";
pub const VRCHAT_STEAM_APP_ID: &str = "438100";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    local_app_data: PathBuf,
    program_data: PathBuf,
    linux_state_root: Option<PathBuf>,
    linux_home: Option<PathBuf>,
}

impl AppPaths {
    pub fn new(local_app_data: impl Into<PathBuf>, program_data: impl Into<PathBuf>) -> Self {
        Self {
            local_app_data: local_app_data.into(),
            program_data: program_data.into(),
            linux_state_root: None,
            linux_home: None,
        }
    }

    pub fn for_linux(state_root: impl Into<PathBuf>, home: impl Into<PathBuf>) -> Self {
        let state = state_root.into();
        let program_data = state.join("system");
        Self {
            local_app_data: PathBuf::new(),
            program_data,
            linux_state_root: Some(state),
            linux_home: Some(home.into()),
        }
    }

    pub fn from_env() -> Self {
        #[cfg(target_os = "linux")]
        {
            let home = std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
            let data_home = std::env::var_os("XDG_DATA_HOME")
                .filter(|value| !value.is_empty())
                .map_or_else(|| home.join(".local").join("share"), PathBuf::from);
            Self::for_linux(data_home.join(PRODUCT_DIR), home)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let get = |key: &str| std::env::var_os(key).map(PathBuf::from).unwrap_or_default();
            let program_data = std::env::var_os("ProgramData")
                .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
            Self::new(get("LOCALAPPDATA"), program_data)
        }
    }

    pub fn local_app_data(&self) -> &Path {
        &self.local_app_data
    }

    pub fn local_low(&self) -> PathBuf {
        let local = self.local_app_data.to_string_lossy();
        let cut = local.len().saturating_sub("\\Local".len());
        match local.get(cut..) {
            Some(tail) if tail.eq_ignore_ascii_case("\\Local") => {
                PathBuf::from(format!("{}\\LocalLow", &local[..cut]))
            }
            _ => PathBuf::from(format!("{local}Low")),
        }
    }

    pub fn state_root(&self) -> PathBuf {
        if let Some(root) = &self.linux_state_root {
            return root.clone();
        }
        self.local_low().join(PRODUCT_DIR)
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.state_root().join("logs")
    }

    pub fn crashes_dir(&self) -> PathBuf {
        self.state_root().join("crashes")
    }

    pub fn program_data_root(&self) -> PathBuf {
        if self.linux_state_root.is_some() {
            return self.program_data.clone();
        }
        self.program_data.join(PRODUCT_DIR)
    }

    pub fn vrc_data_dir(&self, custom_tools: Option<&Path>) -> Option<PathBuf> {
        if let Some(tools) = explicit_tools_dir(custom_tools) {
            return tools.parent().map(Path::to_path_buf);
        }
        if let Some(home) = &self.linux_home {
            return discover_proton_vrchat_dir(&default_steam_roots(home));
        }
        if self.local_app_data.as_os_str().is_empty() {
            return None;
        }
        Some(self.local_low().join("VRChat").join("VRChat"))
    }

    pub fn vrc_tools_dir(&self, custom: Option<&Path>) -> Option<PathBuf> {
        if let Some(tools) = explicit_tools_dir(custom) {
            return Some(tools);
        }
        if let Some(home) = &self.linux_home {
            return discover_proton_vrchat_dir(&default_steam_roots(home))
                .map(|dir| dir.join("Tools"))
                .filter(|dir| dir.is_dir());
        }
        let tools = PathBuf::from(format!("{}Low", self.local_app_data.to_string_lossy()))
            .join("VRChat")
            .join("VRChat")
            .join("Tools");
        tools.is_dir().then_some(tools)
    }

    pub fn proton_state_root(&self, custom_tools: Option<&Path>) -> Option<PathBuf> {
        self.linux_home.as_ref()?;
        let vrchat_dir = self.vrc_data_dir(custom_tools)?;
        let vrchat_parent = vrchat_dir.parent()?;
        let is_vrchat_layout = vrchat_dir
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("VRChat"))
            && vrchat_parent
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("VRChat"));
        if !is_vrchat_layout {
            return None;
        }
        Some(vrchat_parent.parent()?.join(PRODUCT_DIR))
    }

    pub fn migrate_from_legacy_product(&self, log: &mut dyn FnMut(String)) {
        if self.linux_state_root.is_some() {
            return;
        }
        let new_root = self.state_root();
        if let Err(error) = self.migrate_user_state(&new_root, log) {
            log(format!("[migrate] rename migration failed: {error}"));
        }
        let legacy_program_data = self.program_data.join(legacy::STATE_DIR_NAME);
        if let Err(error) =
            migrate_program_data(&legacy_program_data, &self.program_data_root(), log)
        {
            log(format!("[migrate] ProgramData migration failed: {error}"));
        }
    }

    fn migrate_user_state(&self, new_root: &Path, log: &mut dyn FnMut(String)) -> io::Result<()> {
        if renamed_root_already_populated(new_root) {
            return Ok(());
        }
        let legacy_low = self.local_low().join(legacy::STATE_DIR_NAME);
        let legacy_local = self.local_app_data.join(legacy::STATE_DIR_NAME);
        if !legacy_low.is_dir() && legacy_local.is_dir() {
            migrate_legacy_local_app_state(&legacy_local, &legacy_low, log);
        }
        if legacy_low.is_dir() {
            copy_legacy_root(&legacy_low, new_root, log)?;
        }
        Ok(())
    }
}

pub fn renamed_root_already_populated(new_root: &Path) -> bool {
    new_root.join(RENAME_MARKER).is_file() || dir_has_entries(new_root)
}

fn dir_has_entries(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut read_dir| read_dir.next().is_some())
}

fn now_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    format!("unix:{secs}")
}

pub fn copy_legacy_root(
    legacy_root: &Path,
    new_root: &Path,
    log: &mut dyn FnMut(String),
) -> io::Result<()> {
    fs::create_dir_all(new_root)?;
    let mut copied = 0usize;
    let mut stack = vec![PathBuf::new()];
    while let Some(relative) = stack.pop() {
        let Ok(entries) = fs::read_dir(legacy_root.join(&relative)) else {
            continue;
        };
        for entry in entries.flatten() {
            let child = relative.join(entry.file_name());
            if child
                .components()
                .next()
                .is_some_and(|component| component.as_os_str().eq_ignore_ascii_case("logs"))
            {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let destination = new_root.join(&child);
            if kind.is_dir() {
                let _ = fs::create_dir_all(&destination);
                stack.push(child);
            } else if !destination.exists() && fs::copy(entry.path(), &destination).is_ok() {
                copied += 1;
            }
        }
    }
    fs::write(new_root.join(RENAME_MARKER), now_stamp())?;
    if copied > 0 {
        log(format!(
            "[migrate] state copied from {} -> {} (files={copied})",
            legacy_root.display(),
            new_root.display()
        ));
    }
    Ok(())
}

pub fn migrate_program_data(
    legacy_root: &Path,
    new_root: &Path,
    log: &mut dyn FnMut(String),
) -> io::Result<()> {
    if !legacy_root.is_dir() || dir_has_entries(new_root) {
        return Ok(());
    }
    fs::create_dir_all(new_root)?;
    let mut copied = 0usize;
    for entry in fs::read_dir(legacy_root)?.flatten() {
        if !entry.file_type().is_ok_and(|file_type| file_type.is_file()) {
            continue;
        }
        let destination = new_root.join(entry.file_name());
        if !destination.exists() && fs::copy(entry.path(), &destination).is_ok() {
            copied += 1;
        }
    }
    if copied > 0 {
        log(format!(
            "[migrate] machine state copied from {} -> {} (files={copied})",
            legacy_root.display(),
            new_root.display()
        ));
    }
    Ok(())
}

pub fn migrate_legacy_local_app_state(
    source: &Path,
    legacy_low: &Path,
    log: &mut dyn FnMut(String),
) {
    if let Err(error) = try_migrate_local_app_state(source, legacy_low, log) {
        log(format!("[migrate] failed: {error}"));
    }
}

fn try_migrate_local_app_state(
    source: &Path,
    legacy_low: &Path,
    log: &mut dyn FnMut(String),
) -> io::Result<()> {
    let marker = legacy_low.join(LOCALAPP_MARKER);
    if marker.is_file() {
        return Ok(());
    }
    fs::create_dir_all(legacy_low)?;
    if !source.is_dir() {
        return fs::write(&marker, now_stamp());
    }
    let (mut moved_dirs, mut moved_files) = (0usize, 0usize);
    for entry in fs::read_dir(source)?.flatten() {
        let name = entry.file_name();
        let path = entry.path();
        if entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
            if name.eq_ignore_ascii_case("logs") {
                let _ = fs::remove_dir_all(&path);
                continue;
            }
            let destination = legacy_low.join(&name);
            if destination.is_dir() {
                for entry in fs::read_dir(&path).into_iter().flatten().flatten() {
                    let target = destination.join(entry.file_name());
                    if entry.file_type().is_ok_and(|file_type| file_type.is_file())
                        && !target.exists()
                        && fs::rename(entry.path(), &target).is_ok()
                    {
                        moved_files += 1;
                    }
                }
                let _ = fs::remove_dir_all(&path);
            } else if fs::rename(&path, &destination).is_ok() {
                moved_dirs += 1;
            }
        }
    }
    for entry in fs::read_dir(source)?.flatten() {
        if !entry.file_type().is_ok_and(|file_type| file_type.is_file()) {
            continue;
        }
        let destination = legacy_low.join(entry.file_name());
        if !destination.exists() && fs::rename(entry.path(), &destination).is_ok() {
            moved_files += 1;
        }
    }
    fs::write(&marker, now_stamp())?;
    let _ = fs::remove_dir_all(source);
    if moved_dirs > 0 || moved_files > 0 {
        log(format!(
            "[migrate] state moved from {} -> {} (dirs={moved_dirs}, files={moved_files})",
            source.display(),
            legacy_low.display()
        ));
    }
    Ok(())
}

fn explicit_tools_dir(custom: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = custom.filter(|path| !path.as_os_str().is_empty() && path.is_dir()) {
        return Some(path.to_path_buf());
    }
    std::env::var_os(VRC_TOOLS_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
}

pub fn default_steam_roots(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".local").join("share").join("Steam"),
        home.join(".steam").join("steam"),
        home.join(".steam").join("root"),
        home.join(".var")
            .join("app")
            .join("com.valvesoftware.Steam")
            .join(".local")
            .join("share")
            .join("Steam"),
        home.join("snap")
            .join("steam")
            .join("common")
            .join(".local")
            .join("share")
            .join("Steam"),
    ]
}

pub fn parse_steam_library_paths(vdf_text: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for raw_line in vdf_text.lines() {
        let mut cursor = raw_line.trim();
        if cursor.is_empty() || cursor.starts_with("//") {
            continue;
        }
        let mut tokens = Vec::new();
        while !cursor.is_empty() {
            if cursor.starts_with("//") {
                break;
            }
            if cursor.starts_with('"') {
                let Some((token, rest)) = take_vdf_quoted(cursor) else {
                    break;
                };
                tokens.push(token);
                cursor = rest.trim_start();
            } else {
                let next = cursor.find('"').map_or("", |position| &cursor[position..]);
                cursor = next;
            }
        }
        let mut index = 0;
        while index + 1 < tokens.len() {
            if tokens[index].eq_ignore_ascii_case("path") && !tokens[index + 1].is_empty() {
                let candidate = PathBuf::from(&tokens[index + 1]);
                if !paths.iter().any(|existing| existing == &candidate) {
                    paths.push(candidate);
                }
                index += 2;
            } else {
                index += 1;
            }
        }
    }
    paths
}

fn take_vdf_quoted(input: &str) -> Option<(String, &str)> {
    let after_open = input.strip_prefix('"')?;
    let mut output = String::new();
    let mut escaped = false;
    for (index, character) in after_open.char_indices() {
        if escaped {
            output.push(character);
            escaped = false;
            continue;
        }
        if character == '\\' {
            escaped = true;
            continue;
        }
        if character == '"' {
            return Some((output, &after_open[index + 1..]));
        }
        output.push(character);
    }
    None
}

pub fn proton_vrchat_dir(library_root: &Path) -> PathBuf {
    library_root
        .join("steamapps")
        .join("compatdata")
        .join(VRCHAT_STEAM_APP_ID)
        .join("pfx")
        .join("drive_c")
        .join("users")
        .join("steamuser")
        .join("AppData")
        .join("LocalLow")
        .join("VRChat")
        .join("VRChat")
}

pub fn discover_proton_vrchat_dir(steam_roots: &[PathBuf]) -> Option<PathBuf> {
    let mut libraries = Vec::new();
    for root in steam_roots {
        if !root.as_os_str().is_empty() && !libraries.iter().any(|existing| existing == root) {
            libraries.push(root.clone());
        }
        let vdf = root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(text) = fs::read_to_string(&vdf) {
            for extra in parse_steam_library_paths(&text) {
                if !libraries.iter().any(|existing| existing == &extra) {
                    libraries.push(extra);
                }
            }
        }
    }
    let mut fallback = None;
    for library in libraries {
        let vrchat = proton_vrchat_dir(&library);
        if vrchat.join("Tools").is_dir() {
            return Some(vrchat);
        }
        if fallback.is_none() && vrchat.is_dir() {
            fallback = Some(vrchat);
        }
    }
    fallback
}
