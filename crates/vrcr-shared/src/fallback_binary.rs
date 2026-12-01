use std::path::{Path, PathBuf};

pub const OG_NAME: &str = "yt-dlp-og.exe";
pub const BUNDLED_NAME: &str = "yt-dlp.exe";

pub fn select(
    executable_directory: &Path,
    vrc_tools_dir: Option<&Path>,
    exists: impl Fn(&Path) -> bool,
    is_our_wrapper: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let tools = vrc_tools_dir.filter(|path| !path.as_os_str().is_empty());
    std::iter::once(executable_directory.join(OG_NAME))
        .chain(
            tools
                .into_iter()
                .flat_map(|path| [path.join(OG_NAME), path.join(BUNDLED_NAME)]),
        )
        .find(|path| exists(path) && !is_our_wrapper(path))
}
