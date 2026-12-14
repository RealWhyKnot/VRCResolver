use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;

use serde::{Deserialize, Deserializer, Serialize};
use vrcr_shared::logutil::UtcStamp;

const MAX_SETTINGS_BYTES: u64 = 128 * 1024;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Maintenance {
    include_prereleases: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    skipped_version: Option<String>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Reports {
    enabled: bool,
    prompted: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Content {
    allow_adult: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Preferences {
    schema_version: i32,
    #[serde(deserialize_with = "null_default")]
    maintenance: Maintenance,
    #[serde(deserialize_with = "null_default", skip_serializing_if = "is_unset")]
    reports: Reports,
    #[serde(
        deserialize_with = "null_default",
        skip_serializing_if = "is_content_unset"
    )]
    content: Content,
}

fn is_unset(reports: &Reports) -> bool {
    *reports == Reports::default()
}

fn is_content_unset(content: &Content) -> bool {
    *content == Content::default()
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            schema_version: 1,
            maintenance: Maintenance::default(),
            reports: Reports::default(),
            content: Content::default(),
        }
    }
}

fn null_default<'de, FieldDeserializer, Field>(
    delta: FieldDeserializer,
) -> Result<Field, FieldDeserializer::Error>
where
    FieldDeserializer: Deserializer<'de>,
    Field: Default + Deserialize<'de>,
{
    Ok(Option::<Field>::deserialize(delta)?.unwrap_or_default())
}

pub struct Store {
    path: PathBuf,
    cached: Mutex<Option<Preferences>>,
    warn: Box<dyn Fn(&str) + Send + Sync>,
}

impl Store {
    pub fn new(path: PathBuf, warn: Box<dyn Fn(&str) + Send + Sync>) -> Store {
        Store {
            path,
            cached: Mutex::new(None),
            warn,
        }
    }

    pub fn include_prereleases(&self) -> bool {
        self.read(|preferences| preferences.maintenance.include_prereleases)
    }

    pub fn skipped_version(&self) -> Option<String> {
        self.read(|preferences| preferences.maintenance.skipped_version.clone())
    }

    pub fn reports_enabled(&self) -> bool {
        self.read(|preferences| preferences.reports.enabled)
    }

    pub fn reports_prompted(&self) -> bool {
        self.read(|preferences| preferences.reports.prompted)
    }

    pub fn allow_adult(&self) -> bool {
        self.read(|preferences| preferences.content.allow_adult)
    }

    pub fn set_include_prereleases(&self, include_prereleases: bool) -> std::io::Result<()> {
        self.update(|preferences| {
            let maintenance = &mut preferences.maintenance;
            if maintenance.include_prereleases != include_prereleases {
                maintenance.skipped_version = None;
            }
            maintenance.include_prereleases = include_prereleases;
        })
    }

    pub fn set_skipped_version(&self, version: Option<&str>) -> std::io::Result<()> {
        let version = version
            .map(str::trim)
            .filter(|version| !version.is_empty())
            .map(str::to_owned);
        self.update(|preferences| preferences.maintenance.skipped_version = version)
    }

    pub fn record_reports_choice(&self, enabled: bool) -> std::io::Result<()> {
        self.update(|preferences| {
            preferences.reports = Reports {
                enabled,
                prompted: true,
            };
        })
    }

    pub fn set_allow_adult(&self, allow_adult: bool) -> std::io::Result<()> {
        self.update(|preferences| {
            preferences.content.allow_adult = allow_adult;
        })
    }

    fn read<Field>(&self, field: impl FnOnce(&Preferences) -> Field) -> Field {
        field(self.loaded().get_or_insert_with(|| self.load()))
    }

    fn loaded(&self) -> MutexGuard<'_, Option<Preferences>> {
        self.cached
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn update(&self, change: impl FnOnce(&mut Preferences)) -> std::io::Result<()> {
        let mut cached = self.loaded();
        let mut next = cached.get_or_insert_with(|| self.load()).clone();
        change(&mut next);
        self.save(&next)?;
        *cached = Some(next);
        drop(cached);
        Ok(())
    }

    fn load(&self) -> Preferences {
        let Ok(meta) = fs::metadata(&self.path) else {
            return Preferences::default();
        };
        if meta.len() > MAX_SETTINGS_BYTES {
            self.quarantine("too-large");
            return Preferences::default();
        }
        match fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Option<Preferences>>(&bytes).ok())
        {
            Some(preferences) => preferences.unwrap_or_default(),
            None => {
                self.quarantine("invalid");
                Preferences::default()
            }
        }
    }

    fn save(&self, preferences: &Preferences) -> std::io::Result<()> {
        if let Some(dir) = self
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
        {
            fs::create_dir_all(dir)?;
        }
        let mut temporary_directory = self.path.as_os_str().to_owned();
        temporary_directory.push(".new");
        fs::write(
            &temporary_directory,
            serde_json::to_vec(preferences).map_err(std::io::Error::other)?,
        )?;
        fs::rename(temporary_directory, &self.path)
    }

    fn quarantine(&self, reason: &str) {
        if !self.path.exists() {
            return;
        }
        let utc_stamp = UtcStamp::at(SystemTime::now());
        let stamp = format!(
            "{:04}{:02}{:02}{:02}{:02}{:02}",
            utc_stamp.year,
            utc_stamp.month,
            utc_stamp.day,
            utc_stamp.hour,
            utc_stamp.minute,
            utc_stamp.second
        );
        let mut destination = self.path.as_os_str().to_owned();
        destination.push(format!(".{reason}.{stamp}.bak"));
        let destination = PathBuf::from(destination);
        if fs::rename(&self.path, &destination).is_ok() {
            let name = destination
                .file_name()
                .map(|text| text.to_string_lossy().into_owned())
                .unwrap_or_default();
            (self.warn)(&format!("ignored invalid settings file; moved to {name}"));
        }
    }
}
