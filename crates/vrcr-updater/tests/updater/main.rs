use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::json;
use vrcr_shared::release::{ANY_RELEASES_URL, STABLE_LATEST_URL, Version};
use vrcr_shared::wrapper_identity::sha256_hex;
use vrcr_updater::archive::{check_free_space, extract_zip};
use vrcr_updater::flow::{
    self, EXIT_FAILED, EXIT_NO_SHA, EXIT_OK, EXIT_SHA_MISMATCH, Host, HttpText,
};
use vrcr_updater::install::{
    atomic_copy_over, ensure_staged_updater_copy, normalize_relative, read_manifest_paths,
    resolve_payload_root, safe_install_path,
};
use vrcr_updater::release::{
    asset_digest_sha, expected_sha, include_prereleases, integrity_sha, legacy_body_sha,
    parse_tag_version, safe_file_token, select_release,
};
use vrcr_updater::{PromptPolicy, RELEASE_BUDGET, prompt_policy, temporary, wait_for_release};

const FIRST_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECOND_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn temporary_directory() -> tempfile::TempDir {
    tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"))
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap_or_else(|error| panic!("{error}"));
    }
    fs::write(path, text).unwrap_or_else(|error| panic!("{error}"));
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn names(dir: &Path) -> Vec<String> {
    let mut output: Vec<String> = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("{error}"))
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    output.sort();
    output
}

fn no_log() -> impl FnMut(String) {
    |_| {}
}

fn release_doc(tag: &str, assets: &serde_json::Value) -> serde_json::Value {
    json!({"tag_name": tag, "assets": assets, "body": ""})
}

fn zip_asset(name: &str) -> serde_json::Value {
    json!({"name": name, "browser_download_url": format!("https://dl/{name}")})
}

fn manifest(files: &[&str]) -> String {
    files
        .iter()
        .map(|field| format!("{FIRST_SHA}\t1\t{field}\n"))
        .collect()
}

fn build_zip(path: &Path, files: &[(&str, &str)]) {
    let file = fs::File::create(path).unwrap_or_else(|error| panic!("{error}"));
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, text) in files {
        zip.start_file(*name, options)
            .unwrap_or_else(|error| panic!("{error}"));
        zip.write_all(text.as_bytes())
            .unwrap_or_else(|error| panic!("{error}"));
    }
    zip.finish().unwrap_or_else(|error| panic!("{error}"));
}

struct Fake {
    install: PathBuf,
    temporary_directory: PathBuf,
    version: Option<String>,
    responses: HashMap<String, HttpText>,
    zip_bytes: Vec<u8>,
    answer: bool,
    prereleases: bool,
    output: RefCell<Vec<String>>,
    errors: RefCell<Vec<String>>,
    logs: RefCell<Vec<String>>,
    stopped: Cell<bool>,
    launched: RefCell<Option<(PathBuf, PathBuf)>>,
    prompted: Cell<bool>,
}

impl Fake {
    fn new(install: &Path, temporary_directory: &Path) -> Fake {
        Fake {
            install: install.to_path_buf(),
            temporary_directory: temporary_directory.to_path_buf(),
            version: Some("2026.10.1.0".to_owned()),
            responses: HashMap::new(),
            zip_bytes: Vec::new(),
            answer: true,
            prereleases: false,
            output: RefCell::new(Vec::new()),
            errors: RefCell::new(Vec::new()),
            logs: RefCell::new(Vec::new()),
            stopped: Cell::new(false),
            launched: RefCell::new(None),
            prompted: Cell::new(false),
        }
    }

    fn respond(&mut self, url: &str, status: u16, content_type: &str, body: &str) {
        self.responses.insert(
            url.to_owned(),
            HttpText {
                status,
                content_type: Some(content_type.to_owned()),
                body: body.to_owned(),
            },
        );
    }

    fn latest(&mut self, tag: &str, sha_line: &str) {
        let doc = json!({
            "tag_name": tag,
            "body": sha_line,
            "assets": [{"name": "vrcresolver.zip", "browser_download_url": "https://dl/vrcresolver.zip"}],
        });
        self.respond(
            STABLE_LATEST_URL,
            200,
            "application/json; charset=utf-8",
            &doc.to_string(),
        );
    }

    fn run(&self) -> i32 {
        flow::run(self, &self.install)
    }

    fn errors(&self) -> String {
        self.errors.borrow().join("\n")
    }
}

impl Host for Fake {
    fn say(&self, line: &str) {
        self.output.borrow_mut().push(line.to_owned());
    }

    fn err(&self, line: &str) {
        self.errors.borrow_mut().push(line.to_owned());
    }

    fn log(&self, line: &str) {
        self.logs.borrow_mut().push(line.to_owned());
    }

    fn file_version(&self, _path: &Path) -> Option<String> {
        self.version.clone()
    }

    fn include_prereleases(&self) -> bool {
        self.prereleases
    }

    fn get_text(&self, url: &str) -> Result<HttpText, String> {
        self.responses
            .get(url)
            .cloned()
            .ok_or_else(|| format!("no response for {url}"))
    }

    fn download(&self, _url: &str, destination: &Path) -> Result<(), String> {
        fs::write(destination, &self.zip_bytes)
            .map_err(|error| format!("write fixture archive: {error}"))
    }

    fn extract(&self, zip: &Path, destination: &Path) -> Result<(), String> {
        extract_zip(zip, destination)
    }

    fn prompt(&self) -> bool {
        self.prompted.set(true);
        self.answer
    }

    fn stop_watchdog(&self) {
        self.stopped.set(true);
    }

    fn launch_watchdog(&self, executable: &Path, dir: &Path) -> Result<(), String> {
        *self.launched.borrow_mut() = Some((executable.to_path_buf(), dir.to_path_buf()));
        Ok(())
    }

    fn temporary_directory(&self) -> PathBuf {
        self.temporary_directory.clone()
    }
}

struct World {
    _root: tempfile::TempDir,
    install: PathBuf,
    temporary_directory: PathBuf,
}

fn world() -> World {
    let root = temporary_directory();
    let install = root.path().join("install");
    let temporary_directory = root.path().join("temp");
    write(&install.join("vrcresolver.exe"), "old watchdog");
    write(&install.join("vrcresolver.Updater.exe"), "running updater");
    write(&install.join("tools/yt-dlp.exe"), "old shim");
    fs::create_dir_all(&temporary_directory).unwrap_or_else(|error| panic!("{error}"));
    World {
        _root: root,
        install,
        temporary_directory,
    }
}

fn release_zip(temporary_directory: &Path) -> (Vec<u8>, String) {
    let path = temporary_directory.join("built.zip");
    build_zip(
        &path,
        &[
            ("vrcresolver/vrcresolver.exe", "new watchdog"),
            ("vrcresolver/vrcresolver.Updater.exe", "new updater"),
            ("vrcresolver/tools/yt-dlp.exe", "new shim"),
            (
                "vrcresolver/data/release-manifest.tsv",
                &manifest(&[
                    "vrcresolver.exe",
                    "vrcresolver.Updater.exe",
                    "tools/yt-dlp.exe",
                ]),
            ),
        ],
    );
    let bytes = fs::read(&path).unwrap_or_else(|error| panic!("{error}"));
    let sha = sha256_hex(&path).unwrap_or_default();
    fs::remove_file(&path).unwrap_or_else(|error| panic!("{error}"));
    (bytes, sha)
}

mod archives_cases;

mod flow_cases;

mod installation_cases;

mod releases_cases;
