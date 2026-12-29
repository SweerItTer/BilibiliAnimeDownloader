//! Shell-owned presentation preferences. Never stores credentials or QR data.
use bili_core::{CoreError, ErrorCode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct ThemePreset {
    pub id: &'static str,
    pub name: &'static str,
}

pub const THEMES: [ThemePreset; 5] = [
    ThemePreset {
        id: "tv-blue",
        name: "蓝色",
    },
    ThemePreset {
        id: "violet",
        name: "紫色",
    },
    ThemePreset {
        id: "2233-pink",
        name: "粉色",
    },
    ThemePreset {
        id: "matcha",
        name: "绿色",
    },
    ThemePreset {
        id: "sunset",
        name: "橙色",
    },
];

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppearanceMode {
    #[default]
    System,
    Light,
    Dark,
}

impl AppearanceMode {
    fn resolved_dark(self, system_dark: Option<bool>) -> bool {
        match self {
            Self::System => system_dark.unwrap_or(true),
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum BackgroundScope {
    #[serde(rename = "full")]
    Full,
    #[serde(rename = "without-sidebar")]
    WithoutSidebar,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum StartPage {
    #[serde(rename = "Queue", alias = "Discover")]
    Queue,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum UpdateChannel {
    Stable,
    Beta,
}

pub const MAX_DOWNLOAD_RATE_MIB: f64 = 10240.0;
pub fn sanitize_download_rate(rate: f64) -> f64 {
    if rate.is_finite() {
        rate.clamp(0.0, MAX_DOWNLOAD_RATE_MIB)
    } else {
        0.0
    }
}

const DEFAULT_DOWNLOAD_THREADS: u16 = 4;
pub(crate) const DOWNLOAD_THREADS_ERROR: &str = "请输入 1–128 之间的整数。";

fn valid_download_threads(threads: &u16) -> bool {
    (1..=bili_core::MAX_DOWNLOAD_THREADS).contains(threads)
}

pub(crate) fn parse_download_threads(input: &str) -> Option<u16> {
    input.trim().parse().ok().filter(valid_download_threads)
}

fn deserialize_download_threads<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u16, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value
        .as_u64()
        .and_then(|threads| u16::try_from(threads).ok())
        .filter(valid_download_threads)
        .unwrap_or(DEFAULT_DOWNLOAD_THREADS))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuiPrefs {
    pub theme: String,
    /// Light/dark appearance is independent from the accent preset.
    pub appearance: AppearanceMode,
    pub background: Option<PathBuf>,
    /// Cropped source rectangle in normalized image coordinates: x, y, w, h.
    pub crop: [f32; 4],
    pub background_scope: BackgroundScope,
    /// How strongly the image shows through, 0..100.
    pub opacity: f32,
    /// Explicit neutral image brightness, separate from its opacity.
    pub background_brightness: f32,
    /// Background blur strength, 0..100.
    pub blur: f32,
    pub reduced_motion: bool,
    pub compact: bool,
    pub ui_scale: f32,
    pub start_page: StartPage,
    pub confirm_close: bool,
    /// Read the clipboard for a Bilibili link only when the window gains focus.
    pub check_clipboard: bool,
    /// Queue groups start collapsed unless the user expanded them before.
    pub list_collapsed: bool,
    /// Per-group expanded state, keyed by the group's source reference.
    pub expanded: BTreeMap<String, bool>,
    /// Default output per content category (the `SearchCategory` serde name),
    /// set from the new-download dialog's "set as category default" switch.
    pub category_output: BTreeMap<String, PathBuf>,
    /// Last rate unit chosen in the new-download dialog, so it is remembered.
    pub rate_unit: String,
    /// Opt-in marker only: the credential itself lives in the OS keyring.
    pub remember_login: bool,
    pub output: Option<PathBuf>,
    /// Initial shared batch rate in MiB/s for new drafts; zero is unlimited.
    pub default_download_rate_mib: f64,
    /// Per-download default resolved when a draft is submitted without an override.
    #[serde(deserialize_with = "deserialize_download_threads")]
    pub default_download_threads: u16,
    /// Shared protocol preferences; this file never contains account credentials.
    pub update: bili_core::update::UpdateSettings,
    /// Unix seconds of the last successful or failed check. No credentials.
    pub last_check: u64,
    /// Process-local preference file for this launch.
    #[serde(skip)]
    pub(crate) storage_path: Option<PathBuf>,
    /// Explicit private user profiles may opt into the system credential store.
    #[serde(skip)]
    pub(crate) persistent_login: bool,
    #[serde(skip)]
    pub(crate) isolated: bool,
}

impl Default for GuiPrefs {
    fn default() -> Self {
        Self {
            theme: THEMES[0].id.into(),
            appearance: AppearanceMode::System,
            background: None,
            crop: [0.0, 0.0, 1.0, 1.0],
            background_scope: BackgroundScope::Full,
            opacity: 72.0,
            background_brightness: 100.0,
            blur: 0.0,
            reduced_motion: false,
            compact: false,
            ui_scale: 1.0,
            start_page: StartPage::Queue,
            check_clipboard: false,
            list_collapsed: true,
            expanded: BTreeMap::new(),
            category_output: BTreeMap::new(),
            rate_unit: "MiBPerSec".into(),
            confirm_close: true,
            remember_login: false,
            output: None,
            default_download_rate_mib: 0.0,
            default_download_threads: DEFAULT_DOWNLOAD_THREADS,
            update: bili_core::update::UpdateSettings::default(),
            last_check: 0,
            storage_path: None,
            persistent_login: false,
            isolated: false,
        }
    }
}

impl GuiPrefs {
    pub fn update_channel(&self) -> UpdateChannel {
        if self.update.allow_pre_release {
            UpdateChannel::Beta
        } else {
            UpdateChannel::Stable
        }
    }

    pub fn sanitized(mut self) -> Self {
        if THEMES.iter().all(|t| t.id != self.theme) {
            self.theme = THEMES[0].id.into();
        }
        let [x, y, w, h] = self.crop;
        self.crop = [
            x.clamp(0.0, 0.99),
            y.clamp(0.0, 0.99),
            w.clamp(0.02, 1.0),
            h.clamp(0.02, 1.0),
        ];
        self.crop[2] = self.crop[2].min(1.0 - self.crop[0]).max(0.02);
        self.crop[3] = self.crop[3].min(1.0 - self.crop[1]).max(0.02);
        self.opacity = self.opacity.clamp(0.0, 100.0);
        self.background_brightness = if self.background_brightness.is_finite() {
            self.background_brightness.clamp(20.0, 100.0)
        } else {
            100.0
        };
        self.blur = self.blur.clamp(0.0, 100.0);
        self.ui_scale = self.ui_scale.clamp(0.8, 1.3);
        self.default_download_rate_mib = sanitize_download_rate(self.default_download_rate_mib);
        if !valid_download_threads(&self.default_download_threads) {
            self.default_download_threads = DEFAULT_DOWNLOAD_THREADS;
        }
        self
    }

    pub fn load_portable(path: PathBuf, legacy: Option<(&Path, &Path)>) -> bili_core::Result<Self> {
        if let Some(mut prefs) = Self::read_file(&path)? {
            prefs.storage_path = Some(path);
            prefs.persistent_login = true;
            return Ok(prefs);
        }
        let mut prefs = match legacy {
            Some((legacy, fallback)) => {
                let mut prefs = Self::read_file(legacy)?.unwrap_or_default();
                prefs.output = prefs
                    .output
                    .filter(|path| path.is_absolute() && path.as_path() != fallback);
                prefs.category_output.retain(|_, path| path.is_absolute());
                prefs
            }
            None => Self::default(),
        };
        prefs.remember_login = false;
        prefs.persistent_login = true;
        prefs.write_file(&path, false)?;
        prefs.storage_path = Some(path);
        Ok(prefs)
    }

    fn read_file(path: &Path) -> bili_core::Result<Option<Self>> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => {
                return Err(CoreError::new(
                    ErrorCode::Filesystem,
                    "read GUI preferences",
                ))
            }
        };
        let malformed = || CoreError::new(ErrorCode::Corruption, "decode GUI preferences JSON");
        if bytes
            .iter()
            .copied()
            .find(|byte| !byte.is_ascii_whitespace())
            != Some(b'{')
        {
            return Err(malformed());
        }
        serde_json::from_slice(&bytes)
            .map(|prefs: Self| Some(prefs.sanitized()))
            .map_err(|_| malformed())
    }

    pub fn load_isolated(path: PathBuf, output: PathBuf) -> Self {
        let mut prefs = Self::read_file(&path).ok().flatten().unwrap_or_default();
        prefs.storage_path = Some(path);
        prefs.output = Some(output);
        prefs.isolated = true;
        prefs.enforce_isolation();
        prefs
    }

    pub fn load_profile(path: PathBuf) -> bili_core::Result<Self> {
        let mut prefs = Self::read_file(&path)?.unwrap_or_default();
        prefs.storage_path = Some(path);
        prefs.persistent_login = true;
        prefs.isolated = true;
        prefs.enforce_isolation();
        Ok(prefs)
    }

    pub(crate) fn enforce_isolation(&mut self) {
        if self.isolated {
            if !self.persistent_login {
                self.remember_login = false;
            }
            self.update.check_updates = false;
            self.update.auto_update = false;
        }
    }

    pub fn save(&self) {
        if self.storage_path.is_some() {
            if let Err(error) = self.save_checked() {
                eprintln!("{error}");
            }
        }
    }

    pub fn save_checked(&self) -> bili_core::Result<()> {
        let path = self
            .storage_path
            .as_deref()
            .ok_or_else(|| CoreError::new(ErrorCode::Filesystem, "locate GUI preference file"))?;
        if self.isolated {
            let mut persisted = self.clone();
            persisted.enforce_isolation();
            persisted.write_file(path, true)
        } else {
            self.write_file(path, true)
        }
    }

    fn write_file(&self, path: &Path, replace: bool) -> bili_core::Result<()> {
        let save_error = || CoreError::new(ErrorCode::Filesystem, "save GUI preferences");
        let parent = path.parent().ok_or_else(save_error)?;
        std::fs::create_dir_all(parent).map_err(|_| save_error())?;
        let mut pending = tempfile::NamedTempFile::new_in(parent).map_err(|_| save_error())?;
        serde_json::to_writer_pretty(pending.as_file_mut(), self).map_err(|_| save_error())?;
        pending.as_file().sync_all().map_err(|_| save_error())?;
        if replace {
            pending.persist(path)
        } else {
            pending.persist_noclobber(path)
        }
        .map_err(|_| save_error())?;
        Ok(())
    }

    pub fn resolved_dark(&self, system_dark: Option<bool>) -> bool {
        self.appearance.resolved_dark(system_dark)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolated_preferences_stay_in_their_file_and_never_restore_an_account() {
        let root = tempfile::tempdir().unwrap();
        let isolated_file = root.path().join("isolated/preferences.json");
        let other_file = root.path().join("other-preferences.json");
        let output = root.path().join("isolated/output");
        std::fs::write(&other_file, b"unchanged").unwrap();
        std::fs::create_dir(isolated_file.parent().unwrap()).unwrap();
        let seeded = GuiPrefs {
            theme: "tv-blue".into(),
            appearance: AppearanceMode::Dark,
            remember_login: true,
            output: Some(root.path().join("other-output")),
            update: bili_core::update::UpdateSettings {
                auto_update: true,
                ..Default::default()
            },
            ..Default::default()
        };
        std::fs::write(&isolated_file, serde_json::to_vec(&seeded).unwrap()).unwrap();
        let mut prefs = GuiPrefs::load_isolated(isolated_file.clone(), output.clone());
        assert_eq!(prefs.theme, "tv-blue");
        assert_eq!(prefs.appearance, AppearanceMode::Dark);
        assert!(!prefs.remember_login);
        assert!(!prefs.update.check_updates);
        assert!(!prefs.update.auto_update);
        assert_eq!(prefs.output, Some(output.clone()));
        prefs.appearance = AppearanceMode::Light;
        prefs.remember_login = true;
        prefs.update.check_updates = true;
        prefs.update.auto_update = true;
        prefs.save_checked().unwrap();
        let bytes = std::fs::read(&isolated_file).unwrap();
        let serialized: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(serialized.get("storage_path").is_none());
        assert_eq!(serialized["remember_login"], false);
        assert_eq!(serialized["update"]["check_updates"], false);
        assert_eq!(serialized["update"]["auto_update"], false);
        let restored = GuiPrefs::load_isolated(isolated_file, output.clone());
        assert_eq!(restored.appearance, AppearanceMode::Light);
        assert_eq!(restored.theme, "tv-blue");
        assert_eq!(restored.output, Some(output));
        assert!(!restored.remember_login);
        assert_eq!(std::fs::read(other_file).unwrap(), b"unchanged");
    }

    #[test]
    fn private_profile_retains_opt_in_login_and_custom_output_across_reopen() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("profile/preferences.json");
        let mut prefs = GuiPrefs::load_profile(file.clone()).unwrap();
        assert!(!prefs.remember_login);
        prefs.remember_login = true;
        prefs.output = Some(root.path().join("chosen-output"));
        prefs.save_checked().unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved["remember_login"], true);
        assert!(saved.get("persistent_login").is_none());
        assert!(saved.get("storage_path").is_none());
        let restored = GuiPrefs::load_profile(file).unwrap();
        assert!(restored.remember_login);
        assert_eq!(restored.output, prefs.output);
        assert!(!restored.update.check_updates);
    }

    #[test]
    fn portable_preferences_import_absolute_outputs_and_keep_portable_edits() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("legacy.json");
        let legacy_fallback = root.path().join("old AppData/downloads");
        let source = Some((legacy.as_path(), legacy_fallback.as_path()));
        let path = root.path().join("data/preferences/gui-preferences.json");
        let output = root.path().join("old Downloads");
        let category = root.path().join("old Bangumi");
        let seeded = GuiPrefs {
            output: Some(output.clone()),
            category_output: BTreeMap::from([
                ("Bangumi".into(), category.clone()),
                ("Video".into(), "relative".into()),
            ]),
            appearance: AppearanceMode::Dark,
            remember_login: true,
            update: bili_core::update::UpdateSettings {
                check_updates: true,
                allow_pre_release: true,
                auto_update: true,
            },
            ..GuiPrefs::default()
        };
        let legacy_bytes = serde_json::to_vec(&seeded).unwrap();
        std::fs::write(&legacy, &legacy_bytes).unwrap();
        let mut loaded = GuiPrefs::load_portable(path.clone(), source).unwrap();
        assert_eq!(loaded.output.as_ref(), Some(&output));
        assert_eq!(
            loaded.category_output,
            BTreeMap::from([("Bangumi".into(), category)])
        );
        assert_eq!(loaded.appearance, AppearanceMode::Dark);
        assert!(!loaded.remember_login);
        assert_eq!(loaded.update, seeded.update);
        assert_eq!(std::fs::read(&legacy).unwrap(), legacy_bytes);

        assert_eq!(
            GuiPrefs::load_portable(path.clone(), source)
                .unwrap()
                .output,
            Some(output)
        );
        loaded.output = None;
        loaded.remember_login = true;
        loaded.save_checked().unwrap();
        let loaded = GuiPrefs::load_portable(path, source).unwrap();
        assert!(loaded.output.is_none());
        assert!(loaded.remember_login);
        assert_eq!(loaded.update, seeded.update);

        let legacy_fallback_prefs = GuiPrefs {
            output: Some(legacy_fallback.clone()),
            ..seeded
        };
        std::fs::write(&legacy, serde_json::to_vec(&legacy_fallback_prefs).unwrap()).unwrap();
        let loaded = GuiPrefs::load_portable(root.path().join("fresh.json"), source).unwrap();
        assert!(loaded.output.is_none());
    }

    #[test]
    fn malformed_portable_preferences_are_not_replaced_by_legacy_or_defaults() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("legacy.json");
        let path = root.path().join("gui-preferences.json");
        std::fs::write(&legacy, b"{}").unwrap();
        std::fs::write(&path, b"[]").unwrap();
        let fallback = root.path().join("downloads");
        let error = GuiPrefs::load_portable(path.clone(), Some((&legacy, &fallback))).unwrap_err();
        assert_eq!(error.code, ErrorCode::Corruption);
        assert_eq!(std::fs::read(&path).unwrap(), b"[]");
    }

    #[test]
    fn appearance_and_brightness_persist_without_changing_the_accent_or_image_opacity() {
        let older: GuiPrefs = serde_json::from_str(r#"{"theme":"tv-blue","opacity":83}"#).unwrap();
        assert_eq!(older.appearance, AppearanceMode::System);
        assert_eq!(older.background_brightness, 100.0);
        assert_eq!(older.opacity, 83.0);
        for mode in [
            AppearanceMode::System,
            AppearanceMode::Light,
            AppearanceMode::Dark,
        ] {
            let prefs = GuiPrefs {
                appearance: mode,
                background_brightness: 45.0,
                ..older.clone()
            };
            let restored: GuiPrefs =
                serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
            assert_eq!(restored, prefs);
            assert_eq!(restored.theme, "tv-blue");
            assert_eq!(restored.opacity, 83.0);
        }
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                GuiPrefs {
                    background_brightness: invalid,
                    ..older.clone()
                }
                .sanitized()
                .background_brightness,
                100.0
            );
        }
        for (value, expected) in [(-10.0, 20.0), (15.0, 20.0), (55.0, 55.0), (150.0, 100.0)] {
            assert_eq!(
                GuiPrefs {
                    background_brightness: value,
                    ..older.clone()
                }
                .sanitized()
                .background_brightness,
                expected
            );
        }
    }

    #[test]
    fn system_appearance_tracks_platform_while_manual_modes_override_it() {
        for (appearance, expected) in [
            (AppearanceMode::System, [true, false, true]),
            (AppearanceMode::Light, [false; 3]),
            (AppearanceMode::Dark, [true; 3]),
        ] {
            let prefs = GuiPrefs {
                appearance,
                ..Default::default()
            };
            for (system_dark, expected) in [None, Some(false), Some(true)].into_iter().zip(expected)
            {
                assert_eq!(prefs.resolved_dark(system_dark), expected);
            }
        }
    }

    #[test]
    fn download_rate_default_is_persistent_bounded_and_backward_compatible() {
        let older: GuiPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(older.default_download_rate_mib, 0.0);
        let prefs = GuiPrefs {
            default_download_rate_mib: 10.0,
            ..Default::default()
        };
        let restored: GuiPrefs =
            serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert_eq!(restored.default_download_rate_mib, 10.0);
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -10.0] {
            assert_eq!(
                GuiPrefs {
                    default_download_rate_mib: value,
                    ..Default::default()
                }
                .sanitized()
                .default_download_rate_mib,
                0.0
            );
        }
        assert_eq!(
            GuiPrefs {
                default_download_rate_mib: MAX_DOWNLOAD_RATE_MIB * 2.0,
                ..Default::default()
            }
            .sanitized()
            .default_download_rate_mib,
            MAX_DOWNLOAD_RATE_MIB
        );
    }

    #[test]
    fn download_threads_preserve_other_settings_and_default_for_old_or_invalid_data() {
        let older: GuiPrefs = serde_json::from_str(r#"{"confirm_close":false}"#).unwrap();
        assert_eq!(older.default_download_threads, 4);
        assert!(!older.confirm_close);

        for threads in [1, 128] {
            let prefs = GuiPrefs {
                default_download_threads: threads,
                ..older.clone()
            };
            let restored: GuiPrefs =
                serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
            assert_eq!(restored.default_download_threads, threads);
        }

        for invalid in ["0", "129", "-1", "2.5", r#""8""#, "null", "65536"] {
            let restored: GuiPrefs = serde_json::from_str(&format!(
                r#"{{"confirm_close":false,"default_download_threads":{invalid}}}"#
            ))
            .unwrap();
            assert_eq!(restored.default_download_threads, 4);
            assert!(!restored.confirm_close);
        }
    }

    #[test]
    fn download_thread_input_requires_an_integer_in_range() {
        assert_eq!(parse_download_threads(" 1 "), Some(1));
        assert_eq!(parse_download_threads("128"), Some(128));
        for invalid in ["", " ", "0", "129", "2.0", "-1", "foo"] {
            assert_eq!(parse_download_threads(invalid), None);
        }
    }

    #[test]
    fn queue_preferences_default_and_round_trip() {
        let older: GuiPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(older.start_page, StartPage::Queue);
        let legacy: GuiPrefs = serde_json::from_str(r#"{"start_page":"Discover"}"#).unwrap();
        assert_eq!(legacy.start_page, StartPage::Queue);
        assert!(!older.check_clipboard);
        assert!(older.list_collapsed);
        assert!(older.expanded.is_empty());
        let prefs = GuiPrefs {
            check_clipboard: true,
            list_collapsed: false,
            expanded: BTreeMap::from([("Bangumi(1)".into(), true)]),
            ..Default::default()
        };
        let restored: GuiPrefs =
            serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert!(restored.check_clipboard);
        assert!(!restored.list_collapsed);
        assert_eq!(restored.expanded.get("Bangumi(1)"), Some(&true));
    }

    #[test]
    fn category_output_defaults_empty_and_round_trips() {
        let older: GuiPrefs = serde_json::from_str("{}").unwrap();
        assert!(older.category_output.is_empty());
        assert_eq!(older.rate_unit, "MiBPerSec");
        let prefs = GuiPrefs {
            category_output: BTreeMap::from([("Bangumi".into(), PathBuf::from("/d/bangumi"))]),
            rate_unit: "Mbps".into(),
            ..Default::default()
        };
        let restored: GuiPrefs =
            serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert_eq!(
            restored.category_output.get("Bangumi"),
            Some(&PathBuf::from("/d/bangumi"))
        );
        assert_eq!(restored.rate_unit, "Mbps");
    }

    #[test]
    fn sanitize_clamps_crop_and_scale() {
        let prefs = GuiPrefs {
            crop: [0.9, -1.0, 0.5, 9.0],
            opacity: 500.0,
            ui_scale: 3.0,
            theme: "missing".into(),
            ..GuiPrefs::default()
        }
        .sanitized();
        assert_eq!(prefs.theme, THEMES[0].id);
        assert!((prefs.crop[0] - 0.9).abs() < f32::EPSILON);
        assert!((prefs.crop[2] - 0.1).abs() < 1e-6);
        assert_eq!(prefs.opacity, 100.0);
        assert_eq!(prefs.ui_scale, 1.3);
    }

    #[test]
    fn prefs_round_trip_without_credentials() {
        for theme in ["violet", "2233-pink", "tv-blue", "matcha", "sunset"] {
            let prefs = GuiPrefs {
                theme: theme.into(),
                background: Some(PathBuf::from("C:/pictures/wall.jpg")),
                ..GuiPrefs::default()
            };
            let json = serde_json::to_string(&prefs).unwrap();
            let back: GuiPrefs = serde_json::from_str(&json).unwrap();
            assert_eq!(back.sanitized(), prefs);
            assert!(!json.contains("cookie"));
            assert!(!json.contains("token"));
        }
    }

    #[test]
    fn update_settings_use_shared_keys_and_defaults() {
        let prefs: GuiPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(prefs.theme, "tv-blue");
        assert!(prefs.update.check_updates);
        assert!(!prefs.update.allow_pre_release);
        assert!(!prefs.update.auto_update);
        let opted_in: GuiPrefs =
            serde_json::from_str(r#"{"update":{"allow_pre_release":true,"auto_update":true}}"#)
                .unwrap();
        assert_eq!(opted_in.update_channel(), UpdateChannel::Beta);
        assert!(opted_in.update.check_updates);
        assert!(opted_in.update.auto_update);
        let value = serde_json::to_value(opted_in).unwrap();
        assert_eq!(value["update"]["allow_pre_release"], true);
        assert!(value.get("auto_check").is_none());
    }
}
