//! Atomic TOML configuration persistence for F9 profiles.
//!

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use f9_contracts::{
    AppSettings, AssociationsFile, BookmarksFile, CONFIG_SCHEMA_VERSION, HistoryFile, HistoryKind,
    SitesFile, UserMenuFile,
};
use f9_platform::F9ProfilePaths;
use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use toml::Value;

use crate::config_recover;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Errors returned when loading or saving F9 TOML configuration files.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to parse TOML file {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("failed to serialize TOML file {path}: {source}")]
    Serialize {
        path: PathBuf,
        #[source]
        source: toml::ser::Error,
    },
    #[error("{path} was written by a newer version of F9 and was not changed")]
    Newer { path: PathBuf },
}

/// What the user has to be told about a configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigNotice {
    /// A load or save problem, ready to show.
    Problem(String),
    /// A save that waits for permission to replace a newer file.
    NewerSchema(PathBuf),
}

#[derive(Debug, Default)]
struct StoreState {
    /// Each file's content as this instance last read or wrote it.
    base: BTreeMap<PathBuf, Value>,
    /// Content withheld from newer files until the user allows the write.
    held: BTreeMap<PathBuf, String>,
    /// Files that could not be read, or whose backup failed.
    unsafe_files: BTreeMap<PathBuf, String>,
    allowed: Vec<PathBuf>,
    notices: Vec<ConfigNotice>,
}

fn newer_schema(table: &toml::Table) -> bool {
    table
        .get("schema")
        .and_then(Value::as_integer)
        .is_some_and(|schema| schema > i64::from(CONFIG_SCHEMA_VERSION))
}

/// Copies `path` beside itself unless an identical backup exists, returning the backup.
fn back_up(path: &Path) -> io::Result<PathBuf> {
    let content = fs::read(path)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    for index in 0.. {
        let backup = path.with_file_name(if index == 0 {
            format!("{name}.bak")
        } else {
            format!("{name}.bak.{index}")
        });
        match fs::read(&backup) {
            Ok(existing) if existing == content => return Ok(backup),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::write(&backup, &content)?;
                return Ok(backup);
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("the range does not end")
}

/// Atomically writes UTF-8 text to `path` via a unique sibling temp file and rename.
pub(crate) fn write_atomic_str(path: &Path, content: &str) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let tmp_path = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    fs::write(&tmp_path, content).map_err(|source| ConfigError::Io {
        path: tmp_path.clone(),
        source,
    })?;
    fs::rename(&tmp_path, path).map_err(|source| {
        let _ = fs::remove_file(&tmp_path);
        ConfigError::Io {
            path: path.to_path_buf(),
            source,
        }
    })
}

/// Loads a TOML document from `path`, returning `T::default()` if the file does not exist yet.
pub(crate) fn load_toml_or_default<T>(path: &Path) -> Result<T, ConfigError>
where
    T: Default + DeserializeOwned,
{
    match fs::read_to_string(path) {
        Ok(raw) => toml::from_str(&raw).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        }),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(source) => Err(ConfigError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// The usable value of a file's text, and what was wrong with it.
fn parse<T>(raw: &str) -> (T, Option<String>)
where
    T: Default + Serialize + DeserializeOwned,
{
    let error = match toml::from_str::<T>(raw) {
        Ok(value) => return (value, None),
        Err(error) => error,
    };
    let line = error
        .span()
        .map(|span| raw[..span.start.min(raw.len())].matches('\n').count() + 1);
    let place = line.map_or_else(String::new, |line| format!(" on line {line}"));
    match toml::from_str::<toml::Table>(raw) {
        Ok(table) => {
            let (value, rejected) = config_recover::salvage(&table);
            let problem = format!(
                "invalid value{place}; using the default for {}",
                rejected.join(", ")
            );
            (value, Some(problem))
        }
        Err(_) => (
            T::default(),
            Some(format!("syntax error{place}; using the defaults")),
        ),
    }
}

/// Persistent TOML configuration store bound to an `F9ProfilePaths` root.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    paths: F9ProfilePaths,
    state: Arc<Mutex<StoreState>>,
}

impl ConfigStore {
    #[must_use]
    pub fn new(paths: F9ProfilePaths) -> Self {
        Self {
            paths,
            state: Arc::default(),
        }
    }

    #[must_use]
    pub fn from_root(root: PathBuf) -> Self {
        Self::new(F9ProfilePaths {
            cache_dir: root.join("cache"),
            config_dir: root,
        })
    }

    fn state(&self) -> MutexGuard<'_, StoreState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes what has happened to configuration files since the last call.
    #[must_use]
    pub fn take_notices(&self) -> Vec<ConfigNotice> {
        std::mem::take(&mut self.state().notices)
    }

    /// Replaces a newer file with the withheld content, after backing it up.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if the backup or the write fails.
    pub fn overwrite_newer(&self, path: &Path) -> Result<(), ConfigError> {
        let io_error = |source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        };
        let content = {
            let mut state = self.state();
            state.allowed.push(path.to_path_buf());
            state.held.remove(path)
        };
        let Some(content) = content else {
            return Ok(());
        };
        back_up(path).map_err(io_error)?;
        write_atomic_str(path, &content)?;
        if let Ok(written) = toml::from_str::<toml::Table>(&content) {
            self.state()
                .base
                .insert(path.to_path_buf(), Value::Table(written));
        }
        Ok(())
    }

    /// Reads a file, keeping whatever of it is usable and reporting the rest.
    fn load<T>(&self, path: &Path) -> Result<T, ConfigError>
    where
        T: Default + Serialize + DeserializeOwned,
    {
        let mut state = self.state();
        let value = match fs::read_to_string(path) {
            Ok(raw) => {
                let (value, problem) = parse::<T>(&raw);
                if let Some(problem) = problem {
                    let backup = back_up(path);
                    let kept = match backup {
                        Ok(backup) => format!("A copy is in {}", backup.display()),
                        Err(error) => {
                            let reason = format!("it could not be backed up: {error}");
                            state
                                .unsafe_files
                                .insert(path.to_path_buf(), reason.clone());
                            format!("It will not be changed, because {reason}")
                        }
                    };
                    state.notices.push(ConfigNotice::Problem(format!(
                        "{}: {problem}. {kept}",
                        path.display()
                    )));
                }
                if toml::from_str::<toml::Table>(&raw).is_ok_and(|table| newer_schema(&table)) {
                    state.notices.push(ConfigNotice::Problem(format!(
                        "{} was written by a newer version of F9",
                        path.display()
                    )));
                }
                value
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => T::default(),
            Err(source) => {
                let message = format!("cannot be read: {source}");
                state.notices.push(ConfigNotice::Problem(format!(
                    "{} {message}",
                    path.display()
                )));
                state.unsafe_files.insert(path.to_path_buf(), message);
                return Err(ConfigError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        if let Ok(base) = Value::try_from(&value) {
            state.base.insert(path.to_path_buf(), base);
        }
        Ok(value)
    }

    /// Writes `value`, keeping changes another process made since this one read the file.
    fn save<T>(&self, path: &Path, value: &T) -> Result<(), ConfigError>
    where
        T: Default + Serialize + DeserializeOwned,
    {
        let result = self.write_merged(path, value);
        if let Err(error) = &result {
            let mut state = self.state();
            let notice = match error {
                ConfigError::Newer { path } => ConfigNotice::NewerSchema(path.clone()),
                other => ConfigNotice::Problem(other.to_string()),
            };
            if !state.notices.contains(&notice) {
                state.notices.push(notice);
            }
        }
        result
    }

    fn write_merged<T>(&self, path: &Path, value: &T) -> Result<(), ConfigError>
    where
        T: Default + Serialize + DeserializeOwned,
    {
        let serialize_error = |source| ConfigError::Serialize {
            path: path.to_path_buf(),
            source,
        };
        let io_error = |source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        };
        let mut state = self.state();
        if let Some(reason) = state.unsafe_files.get(path) {
            return Err(io_error(io::Error::other(reason.clone())));
        }
        let ours = Value::try_from(value).map_err(serialize_error)?;
        let mut content = toml::to_string_pretty(value).map_err(serialize_error)?;
        let base = state.base.get(path).cloned();
        match fs::read_to_string(path) {
            Ok(raw) => {
                let table = toml::from_str::<toml::Table>(&raw).ok();
                let (disk, problem) = parse::<T>(&raw);
                let newer = table.as_ref().is_some_and(newer_schema)
                    && !state.allowed.iter().any(|allowed| allowed == path);
                if problem.is_some() {
                    back_up(path).map_err(io_error)?;
                }
                let theirs = Value::try_from(&disk).map_err(serialize_error)?;
                if table.is_some() && base.as_ref() != Some(&theirs) {
                    let merged = config_recover::merge(base.as_ref(), &ours, &theirs);
                    if let Ok(merged) = merged.try_into::<T>() {
                        content = toml::to_string_pretty(&merged).map_err(serialize_error)?;
                    }
                }
                if newer {
                    // Overwriting means replacing it with what this version holds.
                    let mut own = ours.clone();
                    if let Some(schema) = own.get_mut("schema") {
                        *schema = Value::Integer(CONFIG_SCHEMA_VERSION.into());
                    }
                    let own = toml::to_string_pretty(&own).map_err(serialize_error)?;
                    state.held.insert(path.to_path_buf(), own);
                    return Err(ConfigError::Newer {
                        path: path.to_path_buf(),
                    });
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(io_error(source)),
        }
        write_atomic_str(path, &content)?;
        state.base.insert(path.to_path_buf(), ours);
        Ok(())
    }

    #[must_use]
    pub const fn paths(&self) -> &F9ProfilePaths {
        &self.paths
    }

    #[must_use]
    pub fn settings_file(&self) -> PathBuf {
        self.paths.config_file("settings.toml")
    }

    /// Loads `settings.toml`, returning defaults when absent.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on I/O or TOML parse failures.
    pub fn load_settings(&self) -> Result<AppSettings, ConfigError> {
        self.load(&self.settings_file())
    }

    /// Atomically saves `settings.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on serialization or I/O failures.
    pub fn save_settings(&self, settings: &AppSettings) -> Result<(), ConfigError> {
        self.save(&self.settings_file(), settings)
    }

    /// Loads `sites.toml`, returning an empty site list when absent.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on I/O or TOML parse failures.
    pub fn load_sites(&self) -> Result<SitesFile, ConfigError> {
        self.load(&self.paths.config_file("sites.toml"))
    }

    /// Atomically saves `sites.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on serialization or I/O failures.
    pub fn save_sites(&self, sites: &SitesFile) -> Result<(), ConfigError> {
        self.save(&self.paths.config_file("sites.toml"), sites)
    }

    /// Loads `associations.toml`, returning an empty rule list when absent.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on I/O or TOML parse failures.
    pub fn load_associations(&self) -> Result<AssociationsFile, ConfigError> {
        self.load(&self.paths.config_file("associations.toml"))
    }

    /// Atomically saves `associations.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on serialization or I/O failures.
    pub fn save_associations(&self, associations: &AssociationsFile) -> Result<(), ConfigError> {
        self.save(&self.paths.config_file("associations.toml"), associations)
    }

    /// Loads `user_menu.toml`, returning an empty menu when absent.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on I/O or TOML parse failures.
    pub fn load_user_menu(&self) -> Result<UserMenuFile, ConfigError> {
        self.load(&self.paths.config_file("user_menu.toml"))
    }

    /// Atomically saves `user_menu.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on serialization or I/O failures.
    pub fn save_user_menu(&self, menu: &UserMenuFile) -> Result<(), ConfigError> {
        self.save(&self.paths.config_file("user_menu.toml"), menu)
    }

    /// Loads `bookmarks.toml`, returning an empty bookmark list when absent.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on I/O or TOML parse failures.
    pub fn load_bookmarks(&self) -> Result<BookmarksFile, ConfigError> {
        self.load(&self.paths.config_file("bookmarks.toml"))
    }

    /// Atomically saves `bookmarks.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on serialization or I/O failures.
    pub fn save_bookmarks(&self, bookmarks: &BookmarksFile) -> Result<(), ConfigError> {
        self.save(&self.paths.config_file("bookmarks.toml"), bookmarks)
    }

    /// Resolves the TOML file path for a specific [`HistoryKind`].
    #[must_use]
    pub fn history_file_path(&self, kind: HistoryKind) -> PathBuf {
        let relative = match kind {
            HistoryKind::Command => "history/command.toml",
            HistoryKind::Folder => "history/folder.toml",
            HistoryKind::View => "history/view.toml",
            HistoryKind::Dialog => "history/dialog.toml",
        };
        self.paths.config_file(relative)
    }

    /// Loads a history file for `kind`, returning an empty history when absent.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on I/O or TOML parse failures.
    pub fn load_history(&self, kind: HistoryKind) -> Result<HistoryFile, ConfigError> {
        self.load(&self.history_file_path(kind))
    }

    /// Atomically saves a history file for `kind`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on serialization or I/O failures.
    pub fn save_history(
        &self,
        kind: HistoryKind,
        history: &HistoryFile,
    ) -> Result<(), ConfigError> {
        self.save(&self.history_file_path(kind), history)
    }

    /// Use to persist dedicated dialog histories under `history/<name>.toml`.
    pub fn load_named_history(&self, name: &str) -> Result<HistoryFile, ConfigError> {
        self.load(&self.paths.config_file(&format!("history/{name}.toml")))
    }

    /// Use to persist dedicated dialog histories under `history/<name>.toml`.
    pub fn save_named_history(&self, name: &str, history: &HistoryFile) -> Result<(), ConfigError> {
        self.save(
            &self.paths.config_file(&format!("history/{name}.toml")),
            history,
        )
    }

    /// Use when resolving `<group>` tokens in `FileMask`; merges optional `masks.toml` overrides.
    #[must_use]
    pub fn load_mask_groups(&self) -> BTreeMap<String, String> {
        #[derive(serde::Deserialize, Default)]
        struct MaskGroupsFile {
            #[serde(default)]
            groups: BTreeMap<String, String>,
        }
        let mut groups = crate::file_mask::default_mask_groups();
        if let Ok(parsed) =
            load_toml_or_default::<MaskGroupsFile>(&self.paths.config_file("masks.toml"))
        {
            for (k, v) in parsed.groups {
                if !k.trim().is_empty() && !v.trim().is_empty() {
                    groups.insert(k, v);
                }
            }
        }
        groups
    }
}

#[cfg(test)]
mod tests {
    use f9_contracts::{
        BookmarkEntry, CONFIG_SCHEMA_VERSION, FileAssociation, NetFsProtocol, NetFsSite,
        UserMenuItem,
    };

    use super::*;

    fn temp_store(label: &str) -> (PathBuf, ConfigStore) {
        let root = std::env::temp_dir().join(format!("f9-cfg-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp config dir");
        let store = ConfigStore::from_root(root.clone());
        (root, store)
    }

    #[test]
    fn settings_sites_associations_and_user_menu_round_trip() {
        let (root, store) = temp_store("roundtrip");

        let default_settings = store.load_settings().expect("default settings");
        assert_eq!(default_settings, AppSettings::default());
        assert_eq!(default_settings.interface.theme, "F9 Classic");
        assert!(store.load_sites().expect("default sites").sites.is_empty());

        let mut settings = AppSettings::default();
        settings.interface.theme = "NU8".to_owned();
        settings.editor.tab_size = 2;
        settings.system.sudo_enabled = true;
        store.save_settings(&settings).expect("save settings");
        assert_eq!(store.load_settings().expect("reload settings"), settings);

        let sites = SitesFile {
            schema: CONFIG_SCHEMA_VERSION,
            sites: vec![NetFsSite {
                name: "prod".to_owned(),
                protocol: NetFsProtocol::Sftp,
                host: "example.internal".to_owned(),
                port: Some(22),
                username: Some("deploy".to_owned()),
                remote_path: "/srv/app".to_owned(),
                pinned: true,
                keychain_account: Some("netfs:prod".to_owned()),
            }],
        };
        store.save_sites(&sites).expect("save sites");
        assert_eq!(store.load_sites().expect("reload sites"), sites);

        let associations = AssociationsFile {
            schema: CONFIG_SCHEMA_VERSION,
            rules: vec![FileAssociation {
                description: "Rust sources".to_owned(),
                mask: "*.rs".to_owned(),
                execute: None,
                view: Some("open -a TextEdit !.!".to_owned()),
                edit: Some("f9-edit !.!".to_owned()),
                alternate_view: None,
                alternate_edit: None,
            }],
        };
        store.save_associations(&associations).expect("save assoc");
        assert_eq!(
            store.load_associations().expect("reload assoc"),
            associations
        );

        let menu = UserMenuFile {
            schema: CONFIG_SCHEMA_VERSION,
            items: vec![UserMenuItem {
                label: "Cargo Check".to_owned(),
                hotkey: Some('c'),
                command: Some("cargo check".to_owned()),
                f9_command: None,
                children: Vec::new(),
            }],
        };
        store.save_user_menu(&menu).expect("save user menu");
        assert_eq!(store.load_user_menu().expect("reload user menu"), menu);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unusable_files_are_backed_up_merged_and_never_silently_replaced() {
        let (root, store) = temp_store("invalid");
        let path = store.settings_file();
        let raw = "[editor]\ntab_size = 2\ngit_gutter = \"maybe\"\n[interface]\ntheme = \"NU8\"\n";
        fs::write(&path, raw).expect("write bad value");
        let settings = store.load_settings().expect("salvaged");
        assert_eq!(settings.editor.tab_size, 2);
        assert_eq!(settings.interface.theme, "NU8");
        assert!(settings.editor.git_gutter);
        let notices = store.take_notices();
        assert!(matches!(&notices[..], [ConfigNotice::Problem(text)]
            if text.contains("line 3") && text.contains("editor.git_gutter")));
        let backup = root.join("settings.toml.bak");
        assert_eq!(fs::read_to_string(&backup).unwrap(), raw);

        fs::write(&path, "not valid = [toml").expect("write bad toml");
        assert_eq!(
            store.load_settings().expect("defaults"),
            AppSettings::default()
        );
        assert_eq!(
            fs::read_to_string(root.join("settings.toml.bak.1")).unwrap(),
            "not valid = [toml"
        );
        assert!(!store.take_notices().is_empty());

        let entry = |title: &str, hotkey| BookmarkEntry {
            title: title.to_owned(),
            location: format!("/{title}"),
            hotkey,
        };
        let other = ConfigStore::from_root(root.clone());
        let mut mine = store.load_bookmarks().expect("mine");
        let mut theirs = other.load_bookmarks().expect("theirs");
        mine.bookmarks = vec![entry("a", Some('1')), entry("b", None)];
        store.save_bookmarks(&mine).expect("save mine");
        theirs.bookmarks = vec![entry("c", None)];
        other.save_bookmarks(&theirs).expect("save theirs");
        mine.bookmarks.remove(1);
        mine.bookmarks[0].hotkey = Some('2');
        store.save_bookmarks(&mine).expect("merge");
        let merged = store.load_bookmarks().expect("merged").bookmarks;
        assert_eq!(merged, vec![entry("a", Some('2')), entry("c", None)]);

        let newer = "schema = 99\n[[bookmarks]]\ntitle = \"z\"\nlocation = \"/z\"\n";
        let file = root.join("bookmarks.toml");
        fs::write(&file, newer).expect("write newer");
        assert!(matches!(
            store.save_bookmarks(&mine),
            Err(ConfigError::Newer { .. })
        ));
        assert_eq!(fs::read_to_string(&file).unwrap(), newer);
        assert_eq!(
            store.take_notices(),
            vec![ConfigNotice::NewerSchema(file.clone())]
        );
        store.overwrite_newer(&file).expect("overwrite");
        let written = fs::read_to_string(&file).unwrap();
        assert!(
            written.contains("/a") && !written.contains("99"),
            "{written}"
        );
        assert_eq!(
            fs::read_to_string(root.join("bookmarks.toml.bak")).unwrap(),
            newer
        );
        store.save_bookmarks(&mine).expect("later saves go through");

        fs::remove_file(&file).expect("remove");
        fs::create_dir(&file).expect("unreadable");
        assert!(store.save_bookmarks(&mine).is_err());
        assert!(!store.take_notices().is_empty());
        let _ = fs::remove_dir_all(&root);
    }
}
