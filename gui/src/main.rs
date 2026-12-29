#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod backend;
mod icons;
mod isolation;
mod native;
mod prefs;
mod update;

use bili_core::install::{InstallError, InstallRoot};
use bili_core::{CoreConfig, CoreError, ErrorCode, MAX_DOWNLOAD_THREADS};
use gpui::{
    px, size, AppContext, Application, TitlebarOptions, WindowBounds, WindowDecorations,
    WindowOptions,
};
use gpui_component::Root;
use prefs::GuiPrefs;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
enum Launch {
    Window {
        state_dir: Option<PathBuf>,
        profile_dir: Option<PathBuf>,
    },
    Version,
    Help,
    Doctor,
}

/// Classify options before reading preferences or creating any GUI resources.
/// Values belonging to an option are paths, even when spelled `doctor`.
fn launch_request(arguments: &[OsString]) -> bili_core::Result<Launch> {
    let invalid = || {
        CoreError::new(
            ErrorCode::InvalidInput,
            "supported GUI options: --state-dir PATH, --profile-dir PATH, --version, --help, --json doctor",
        )
    };
    let mut state_dir = None;
    let mut profile_dir = None;
    let mut json = false;
    let mut doctor = false;
    let mut version = false;
    let mut help = false;
    let mut args = arguments.iter();
    while let Some(argument) = args.next() {
        if argument == "--state-dir" {
            state_dir = Some(PathBuf::from(args.next().ok_or_else(invalid)?));
        } else if argument == "--profile-dir" && profile_dir.is_none() {
            profile_dir = Some(PathBuf::from(args.next().ok_or_else(invalid)?));
        } else if argument == "--json" && !json {
            json = true;
        } else if argument == "doctor" && !doctor {
            doctor = true;
        } else if argument == "--version" && !version {
            version = true;
        } else if (argument == "--help" || argument == "-h") && !help {
            help = true;
        } else {
            return Err(invalid());
        }
    }
    if state_dir.is_some() && profile_dir.is_some() {
        return Err(invalid());
    }
    if u8::from(doctor) + u8::from(version) + u8::from(help) > 1 || json != doctor {
        return Err(invalid());
    }
    Ok(if doctor {
        Launch::Doctor
    } else if version {
        Launch::Version
    } else if help {
        Launch::Help
    } else {
        Launch::Window {
            state_dir,
            profile_dir,
        }
    })
}

pub(crate) fn portable_root(current_exe: &Path) -> bili_core::Result<PathBuf> {
    match InstallRoot::discover(current_exe) {
        Ok(install) => Ok(install.root().join("data")),
        Err(InstallError::NotPackaged) => current_exe
            .parent()
            .filter(|parent| parent.is_absolute())
            .map(|parent| parent.join("data"))
            .ok_or_else(|| CoreError::new(ErrorCode::Filesystem, "locate running executable")),
        Err(error) => {
            let mut failure = CoreError::new(ErrorCode::Filesystem, "discover GUI installation");
            failure.operation = format!("{}: {error}", failure.operation);
            Err(failure)
        }
    }
}

fn import_default_state(target: &Path, legacy: Option<&Path>) -> bili_core::Result<()> {
    let Some(legacy) = legacy else {
        return Ok(());
    };
    let inspect_error = || CoreError::new(ErrorCode::Filesystem, "inspect GUI queue for migration");
    match std::fs::symlink_metadata(target) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(inspect_error()),
    }
    match std::fs::symlink_metadata(legacy.join("queue.json")) {
        Ok(_) => bili_core::import_legacy_state(legacy, target),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(inspect_error()),
    }
}

fn launch_configuration(
    isolation: Option<&isolation::DebugIsolation>,
    profile_dir: Option<&Path>,
    state_dir: Option<PathBuf>,
) -> bili_core::Result<(GuiPrefs, CoreConfig, Option<PathBuf>)> {
    let prefs_file = "preferences/gui-preferences.json";
    if let Some(isolation) = isolation {
        return Ok((isolation.preferences(), isolation.configuration(), None));
    }
    if let Some(root) = profile_dir {
        let prefs = GuiPrefs::load_profile(root.join(prefs_file))?;
        let config = configuration(&prefs, None, root, "output")?;
        return Ok((prefs, config, None));
    }

    let root = portable_root(&std::env::current_exe().map_err(CoreError::io)?)?;
    let legacy = directories::ProjectDirs::from("", "", "bili");
    let legacy_prefs = legacy.as_ref().map(|dirs| {
        (
            dirs.config_dir().join("gui-preferences.json"),
            dirs.data_local_dir().join("downloads"),
        )
    });
    let prefs = GuiPrefs::load_portable(
        root.join(prefs_file),
        legacy_prefs
            .as_ref()
            .map(|(path, fallback)| (path.as_path(), fallback.as_path())),
    )?;
    if state_dir.is_none() {
        let legacy_state = legacy
            .as_ref()
            .map(|dirs| dirs.data_local_dir().join("state"));
        import_default_state(&root.join("state"), legacy_state.as_deref())?;
    }
    let config = configuration(&prefs, state_dir, &root, "downloads")?;
    Ok((prefs, config, Some(root.join("update"))))
}

fn configuration(
    prefs: &GuiPrefs,
    state_dir: Option<PathBuf>,
    root: &Path,
    output_directory: &str,
) -> bili_core::Result<CoreConfig> {
    let state = match state_dir {
        Some(state) => std::path::absolute(state).map_err(CoreError::io)?,
        None => root.join("state"),
    };
    let output = match prefs.output.as_deref() {
        Some(output) => std::path::absolute(output).map_err(CoreError::io)?,
        None => root.join(output_directory),
    };
    let mut config = CoreConfig::new(state, output);
    #[cfg(windows)]
    {
        config.recycle = Some(bili_core::RecycleBin {
            move_files: backend::recycle_files,
        });
    }
    // A store policy alone persists nothing: core writes only when the user
    // asks to keep the login. Nothing is loaded until the GUI explicitly sends
    // LoadStored on startup (only when the preference is enabled).
    config.credential_store = bili_core::cookie::StorePolicy::Remember {
        // A GUI-specific store keeps "keep login" independent of the CLI account.
        directory: root.join("auth"),
        allow_plaintext_fallback: false,
    };
    Ok(config)
}

fn main() {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let (state_dir, profile_dir) = match launch_request(&arguments) {
        Ok(Launch::Window {
            state_dir,
            profile_dir,
        }) => (state_dir, profile_dir),
        Ok(Launch::Doctor) => {
            match update::doctor() {
                Ok(report) => println!("{report}"),
                Err(error) => {
                    println!(
                        "{}",
                        serde_json::json!({"schema_version": 1, "type": "error", "data": {"error": error, "exit_code": 4}})
                    );
                    std::process::exit(4);
                }
            }
            return;
        }
        Ok(Launch::Version) => {
            println!("bili {}", update::VERSION);
            return;
        }
        Ok(Launch::Help) => {
            println!("Bili native desktop\nUsage: bili [--state-dir PATH | --profile-dir PATH] [--version] [--json doctor]\nBy default, data/state is next to the installation launcher. Login is session-only unless you choose to keep it in the OS credential store.");
            return;
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let profile_dir = profile_dir
        .map(|path| std::path::absolute(path).map_err(CoreError::io))
        .transpose()
        .unwrap_or_else(|error| {
            eprintln!("{error}");
            std::process::exit(2)
        });
    if profile_dir.is_some()
        && [
            "BILI_GUI_ISOLATED_DEBUG_DIR",
            "BILI_GUI_ANONYMOUS_LIVE_DIR",
            "BILI_GUI_OFFLINE_REPLAY",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        eprintln!("--profile-dir cannot be combined with debug isolation or replay");
        std::process::exit(2);
    }
    let isolation = match isolation::DebugIsolation::from_environment(state_dir.as_deref()) {
        Ok(isolation) => isolation,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let (prefs, mut config, update_dir, startup_error) =
        match launch_configuration(isolation.as_ref(), profile_dir.as_deref(), state_dir) {
            Ok((prefs, config, update_dir)) => (prefs, Some(config), update_dir, None),
            Err(error) => {
                eprintln!("{error}");
                (
                    GuiPrefs::default(),
                    None,
                    None,
                    Some(format!("无法初始化应用数据：{error}")),
                )
            }
        };
    if let Some(config) = &mut config {
        // The shared ceiling must allow an explicit job to override its default.
        config.max_connections = usize::from(MAX_DOWNLOAD_THREADS);
    }
    let output = config
        .as_ref()
        .map(|c| c.output_dir.clone())
        .unwrap_or_default();
    let state = config
        .as_ref()
        .map(|c| c.state_dir.clone())
        .unwrap_or_default();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build();
    let (runtime, startup_error) = match runtime {
        Ok(runtime) => (Some(runtime), startup_error),
        Err(_) => (
            None,
            startup_error.or_else(|| Some("无法创建异步运行环境，请关闭应用后重试。".to_owned())),
        ),
    };
    let handle = runtime.as_ref().map(|r| r.handle().clone());
    let (updates, update_owner) = match (&handle, update_dir) {
        (Some(handle), Some(update_dir)) => {
            let (updates, owner) = update::UpdateState::connected(handle, update_dir);
            (updates, Some(owner))
        }
        _ => (update::UpdateState::default(), None),
    };
    let (restart_tx, restart_rx) = std::sync::mpsc::channel();
    // The window owns the bridge, while main keeps the worker join handle.
    let (owner_tx, owner_rx) = std::sync::mpsc::sync_channel(1);
    Application::new().with_assets(icons::Icons).run(move |cx| {
        gpui_component::set_locale("zh-CN");
        gpui_component::init(cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(size(px(960.), px(680.)), cx)),
            window_min_size: Some(size(px(720.), px(480.))),
            titlebar: Some(TitlebarOptions {
                title: Some("BiliDL".into()),
                appears_transparent: true,
                ..Default::default()
            }),
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        };
        if let Err(error) = cx.open_window(options, move |window, cx| {
            let bridge = handle.zip(config).map(|(handle, config)| {
                let (bridge, owner) = backend::Bridge::start(Ok(config), &handle);
                let _ = owner_tx.send(owner);
                bridge
            });
            let app = cx.new(|cx| {
                native::App::new(
                    bridge,
                    output,
                    state,
                    prefs,
                    updates,
                    restart_tx,
                    startup_error,
                    window,
                    cx,
                )
            });
            let layers = cx.new(|_| native::Layers(app));
            cx.new(|cx| Root::new(layers, window, cx))
        }) {
            eprintln!("Unable to open native Bili window: {error}");
            cx.quit();
        }
    });
    if let Some(runtime) = runtime {
        if let Ok(owner) = owner_rx.try_recv() {
            // The native event loop has ended; all application-owned work is
            // cancelled/paused and joined before the one runtime is dropped.
            runtime.block_on(owner.finish());
        }
        if let Some(owner) = update_owner {
            runtime.block_on(owner.finish());
        }
        drop(runtime);
    }
    if let Ok(entry) = restart_rx.try_recv() {
        let entry = std::fs::canonicalize(entry);
        match entry {
            Ok(entry) => {
                let mut command = std::process::Command::new(entry);
                command.args(&arguments);
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    command.creation_flags(0x08000000);
                }
                if command.spawn().is_err() {
                    eprintln!("Unable to restart Bili; open the installation entry manually.");
                }
            }
            Err(_) => eprintln!("Unable to locate the updated installation entry."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> bili_core::Result<Launch> {
        launch_request(
            &arguments
                .iter()
                .map(|argument| OsString::from(*argument))
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn option_values_are_never_interpreted_as_headless_commands() {
        for value in ["doctor", "--version", "--help", "--json"] {
            assert_eq!(
                parse(&["--state-dir", value]).unwrap(),
                Launch::Window {
                    state_dir: Some(PathBuf::from(value)),
                    profile_dir: None
                }
            );
        }
        assert_eq!(
            parse(&[]).unwrap(),
            Launch::Window {
                state_dir: None,
                profile_dir: None
            }
        );
    }

    #[test]
    fn headless_doctor_requires_json_and_skips_option_values() {
        for arguments in [
            vec!["--json", "doctor"],
            vec!["--state-dir", "doctor", "--json", "doctor"],
            vec!["doctor", "--state-dir", "--json", "--json"],
        ] {
            assert_eq!(parse(&arguments).unwrap(), Launch::Doctor);
        }
        for arguments in [
            vec!["doctor"],
            vec!["--json"],
            vec!["--json", "doctor", "--version"],
            vec!["--json", "doctor", "--state-dir"],
            vec!["--json", "doctor", "doctor"],
        ] {
            assert!(parse(&arguments).is_err(), "accepted {arguments:?}");
        }
    }

    #[test]
    fn explicit_profile_has_real_network_and_a_distinct_secure_store() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let prefs = GuiPrefs::load_profile(root.join("preferences/gui-preferences.json")).unwrap();
        let config = configuration(&prefs, None, root, "output").unwrap();
        assert!(config.api_replay.is_none());
        assert_eq!(config.state_dir, root.join("state"));
        assert_eq!(config.output_dir, root.join("output"));
        assert!(
            matches!(config.credential_store, bili_core::cookie::StorePolicy::Remember {directory, allow_plaintext_fallback: false} if directory == root.join("auth"))
        );
        assert!(
            !root.join("auth").exists(),
            "configuration must not access the OS credential store"
        );
        assert_eq!(
            parse(&["--profile-dir", "profile"]).unwrap(),
            Launch::Window {
                state_dir: None,
                profile_dir: Some("profile".into())
            }
        );
        assert!(parse(&["--state-dir", "state", "--profile-dir", "profile"]).is_err());
        assert!(parse(&["--profile-dir"]).is_err());
    }

    #[test]
    fn data_root_follows_package_not_payload_and_rejects_a_broken_marker() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let flat = root.join("flat");
        std::fs::create_dir(&flat).unwrap();
        assert_eq!(
            portable_root(&flat.join("bili")).unwrap(),
            flat.join("data")
        );

        let install = root.join("package");
        let executable = install.join("versions/v-test").join(if cfg!(windows) {
            "bili.exe"
        } else {
            "bin/bili"
        });
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        let marker = install.join(bili_core::install::MARKER_FILE);
        std::fs::write(&marker, b"invalid").unwrap();
        assert!(portable_root(&executable).is_err());
        std::fs::write(
            marker,
            serde_json::to_vec(&bili_core::install::Marker {
                schema_version: bili_core::install::SCHEMA_VERSION,
                layout_version: bili_core::install::LAYOUT_VERSION,
                bootstrap_protocol: bili_core::install::BOOTSTRAP_PROTOCOL,
                product: bili_core::update::Product::Gui,
                target: update::identity().unwrap().target(),
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(portable_root(&executable).unwrap(), install.join("data"));
    }

    #[test]
    fn portable_defaults_are_runtime_only_and_state_override_does_not_change_output() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("data");
        let prefs_file = root.join("preferences/gui-preferences.json");
        let prefs = GuiPrefs::load_portable(prefs_file.clone(), None).unwrap();
        let state_override = temp.path().join("developer");
        let config =
            configuration(&prefs, Some(state_override.clone()), &root, "downloads").unwrap();
        assert_eq!(config.state_dir, state_override);
        assert_eq!(config.output_dir, root.join("downloads"));
        assert!(
            matches!(config.credential_store, bili_core::cookie::StorePolicy::Remember { directory, allow_plaintext_fallback: false } if directory == root.join("auth"))
        );
        prefs.save_checked().unwrap();
        assert!(GuiPrefs::load_portable(prefs_file, None)
            .unwrap()
            .output
            .is_none());
    }

    #[test]
    fn state_import_does_not_overwrite_existing_state_or_use_an_uncommitted_legacy_dir() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("state");
        let legacy = temp.path().join("legacy");
        std::fs::create_dir(&legacy).unwrap();
        import_default_state(&target, Some(&legacy)).unwrap();
        assert!(!target.exists());

        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("queue.json"), b"portable bytes").unwrap();
        std::fs::write(legacy.join("queue.json"), b"stale legacy bytes").unwrap();
        import_default_state(&target, Some(&legacy)).unwrap();
        assert_eq!(
            std::fs::read(target.join("queue.json")).unwrap(),
            b"portable bytes"
        );
    }

    #[test]
    fn informational_modes_only_match_option_positions() {
        assert_eq!(parse(&["--version"]).unwrap(), Launch::Version);
        assert_eq!(parse(&["--help"]).unwrap(), Launch::Help);
        assert_eq!(parse(&["-h"]).unwrap(), Launch::Help);
        assert!(parse(&["--state-dir"]).is_err());
        assert!(parse(&["--unsupported"]).is_err());
    }
}
