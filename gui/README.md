# Native desktop development

For installing and using the Windows app, see the [user guide](../USAGE.md) ([简体中文](../USAGE.zh-CN.md)).

## Native Windows build and packaging

The native GUI uses GPUI. Follow [the native Windows build setup](../BUILDING.md#windows-x86_64), then build the GUI and the stable installation entry:

```powershell
cargo build -p gui --release --locked --target x86_64-pc-windows-msvc
cargo rustc -p core-bootstrap --bin bili-bootstrap --features packaged,gui --release --locked --target x86_64-pc-windows-msvc -- -C target-feature=+crt-static
python scripts/package.py --product gui --target x86_64-pc-windows-msvc --profile release --native-prefix target/native/x86_64-pc-windows-msvc --runtime-only
```

The package output is under `target/packages/x86_64-pc-windows-msvc/gui`. Keep the GUI archive, matching FFmpeg source archive, descriptor and checksums together. The stable entry starts the version selected by `CURRENT`. The GUI bootstrap uses the Windows GUI subsystem, so Explorer does not open a console beside the application; packaging checks the actual PE header. Rebuild the bootstrap with `--features packaged` before packaging the CLI again, whose entry keeps its console behavior.

The GUI reads the same static update catalog as the CLI and filters by product and platform. GUI update preferences use the shared `update` block in `gui-preferences.json`:

```json
{"update":{"allow_pre_release":false,"check_updates":true,"auto_update":false}}
```

The updater verifies the archive and runs a headless native check before selecting the new version. A failed check or installation never selects an unvalidated candidate.

For offline diagnostics without a window or saved login access, run `bili.exe --json doctor`. To inspect a local package with its source bundle, use `python scripts/verify_package.py PACKAGE.zip --product gui --target x86_64-pc-windows-msvc --native-source SOURCE.tar.gz`. WSL interaction checks do not qualify the Windows build or package.

## Headless development in WSL

Run the real Linux GUI with a private display and the offline launcher, not a browser mock. On WSL with a Mesa software Vulkan driver, GPUI can use a nested Sway session on Xvfb. Direct lavapipe rendering within Xvfb and Weston 9 are not suitable fallbacks for GPUI 0.2.2. Use a recent Sway with `xwayland disable` and launch it with `WLR_BACKENDS=x11 WLR_RENDERER=pixman` on your private, TCP-disabled Xvfb server. Keep Sway's Wayland socket in a private runtime directory. Use an explicit user-local display rather than your regular WSLg session.

After following the [Linux FFmpeg setup](../BUILDING.md#linux-x86_64), build `cargo build -p gui --locked`. In the shell driving the nested compositor:

```sh
env -u DISPLAY -u WAYLAND_SOCKET -u VK_DRIVER_FILES \
  WAYLAND_DISPLAY="$PRIVATE_RUNTIME/wayland-1" \
  VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json \
  LD_LIBRARY_PATH="$FFMPEG_DIR/lib" \
  python3.12 scripts/debug_gui.py --binary target/debug/gui
```

Use the actual socket and Mesa ICD paths for the host. To use a browser, attach `x11vnc` to the private Xvfb display and forward it through noVNC/websockify, with both listening only on loopback. Drive the browser canvas with real pointer/keyboard events; alternatively drive the nested Sway window with X11 events. Verify the result in a screenshot, and stop the temporary services after use. A mapped window or VNC connection alone does not prove the GUI has rendered. The fixture's output directory can be edited without relying on a desktop file-picker portal.

For disposable developer debugging, the launcher can give the GUI child process a fresh absolute `BILI_GUI_ISOLATED_DEBUG_DIR`, set `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` to `http://127.0.0.1:0`, and set `NO_PROXY` to an empty value. Verify the restriction with a local-only connection probe before opening the window. The GUI refuses incomplete settings, an existing debug directory or a conflicting `--state-dir`. It uses new state/output folders and a private preferences file, keeps accounts in memory and starts no update worker. Resetting appearance preserves that private settings destination. This restricts the current HTTP clients; it is not a system firewall or a general network sandbox. Keep the environment changes local to the child process. Normal launches use the existing storage and update behavior.

After building the production GUI, run `python scripts/debug_gui.py` from the repository for isolated interaction checks with local response data. In its search field, `ss9001` opens a 24-episode season, `ep9101` a single episode, `av9401` a multipart video and `av9402` a single video. The last episode offers only 720P, episode 23 returns a catalog error, and advertised 4K has no usable stream. These scenarios exercise the normal GUI, Core parsing and strict selection; they do not establish live availability, account rights or a successful download. The script generates everything under ignored `target/`, changes only the child environment and reads no saved account. Advanced use can set `BILI_GUI_OFFLINE_REPLAY` to another bounded local response file, always together with the isolation settings above. Missing or malformed responses never fall back to a service. Core also blocks its HTTP clients explicitly while replay is enabled.

The isolated demo also supports searching `你好` (two pages, video sorting/channel controls) and all Bangumi/Film category tabs with their demo genre. These are synthetic local results. Other keywords remain unsupported and show an explicit offline-demo message, with no live fallback.

For explicitly authorized anonymous live checks, run `python scripts/debug_gui.py --live-anonymous`. This starts the same production GUI with real API responses, fresh private preferences/state/output, MemoryOnly authentication and no update worker. It does not generate or load response data or set a debug proxy. Ordinary system/user proxy configuration remains in effect. Login and media download require separate authorization.

Use `gui.exe --profile-dir PATH` for a regular persistent profile with its own queue, output defaults, preferences and OS-keyring namespace. Unlike the anonymous debug launch, this supports an explicit Keep Login choice and restores it on reopening the same profile. It never falls back to plaintext credentials; profile update workers remain disabled.


Set `BILI_GUI_RENDER_DIAGNOSTICS=1` in the GUI child environment to report the device, driver, and software-rendering flag to stderr. Normal launches remain silent.
