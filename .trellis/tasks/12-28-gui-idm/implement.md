# Implementation plan

Worktree `/home/mouj/Projects/BilibiliAnimeDownloader-gpui`, branch `feat/gui-idm`.
Anchors at `f3111f3`. Read `prd.md` → `design.md` first.

## Environment

- Native libs: `FFMPEG_DIR=/home/mouj/Projects/BilibiliAnimeDownloader/target/native/x86_64-unknown-linux-gnu`,
  `PKG_CONFIG_PATH=$FFMPEG_DIR/lib/pkgconfig`,
  `CARGO_TARGET_DIR=/tmp/bilidl-gpui-probe.dY7ngc76`.
- Checks: `cargo fmt --all -- --check`;
  `cargo clippy --offline --locked -p gui -p bili_core -p core-cli --all-targets -- -D warnings`;
  `cargo test --offline --locked -p gui --bin gui native::` (focused).
- Windows real-window rig: stage `C:\Users\Administrator_\bdl-gpui-win.L7fH2LL4`, build via
  `Documents\Bli\target\windows-build-env.ps1` then
  `cargo build -p gui --release --locked --target x86_64-pc-windows-msvc`; launch via
  `python scripts\debug_gui.py` (isolated profile, offline replay); capture via PrintWindow.
- Rules: business logic stays in `bili_core`. If a step seems to need a core change, stop and report.
  Switches never checkboxes. English Gitmoji commits via the `commit` namespace. No live Bilibili calls.

## S1 — prefs + settings page  (AC1, AC2)

Files: `gui/src/prefs.rs`, `gui/src/native/preferences.rs`, `gui/src/native/mod.rs` (only if a
render site needs the new fields).

1. `prefs.rs:81-144` `GuiPrefs`: add `check_clipboard: bool` (default `false`) and
   `list_collapsed: bool` (default `true`), plus `expanded: BTreeMap<String, bool>` (default empty).
   Follow the existing `#[serde(default)]` + `Default` pattern (`prefs.rs:100-144`).
2. `preferences.rs`: in the 界面 section next to `confirm-close` (`~895-902`), add two `toggle(...)`
   rows flipping the new fields, labels per PRD R1.2. Mirror the `confirm_close` wiring.
3. Tests in `prefs.rs` next to `download_rate_default_is_persistent_bounded_and_backward_compatible`
   (`386-416`): old JSON without the keys → defaults; set values round-trip.
4. Verify: fmt, clippy, `cargo test -p gui --bin gui prefs`.

## S2 — queue: headers, collapse, selection, toolbar, status bar, speed  (AC5, AC6, AC7)

Files: `gui/src/native/downloads.rs`, `gui/src/native/mod.rs`.

1. `QueueView` (`downloads.rs:113-123`): add `checked: HashSet<JobId>`, `speed: HashMap<JobId, SpeedSample>`.
   Drop `project` drill-in; keep `ProjectKey` as the group key.
2. Pure fns + table tests (same file, next to existing tests at `1070-1123`):
   - `group_jobs(jobs) -> Vec<Group>` preserving first-seen order; key from `project_meta`.
   - `group_progress(&Group) -> (done_eps, total_eps, bytes_done, bytes_total, fill)`.
   - `speed(&[Sample]) -> Option<f64>` over a ≤2 s window.
   - `effective_checked(checked, snapshot) -> Vec<JobId>` (intersection with live ids).
3. Render: header row per group (title, kind tag, checkbox, chevron, `eps`, `size`, `speed`, bar, state)
   per `v2-main.png`. Expanded → child rows. Collapsed state from `prefs.expanded[key]`, default
   `prefs.list_collapsed`; toggling persists via `App::persist()` (`mod.rs:255-258`).
4. Batch toolbar 开始/暂停/取消/删除 above the list; disabled when `effective_checked` is empty.
   Start/Pause/Cancel loop `control(id, JobAction)`; 删除 opens the existing delete dialog with
   `DeleteTarget::Jobs(ids)` (extend `DeleteTarget` `downloads.rs:98-111`).
5. Status bar: `output_dir` (already on `App`) bottom, 28 px.
6. Verify: fmt, clippy, `cargo test -p gui --bin gui native::downloads` (existing 39 + new).

## S3 — new-download dialog  (AC8–AC11)

Files: `gui/src/native/discover.rs`.

1. `Config` parts list (`discover.rs:2173-2228, 2276-2295`) → grid: N columns of fixed-width cells,
   number centred, selected = accent fill. Keep `ConfigRow` selection semantics untouched.
2. Add 反选 next to 全选 (`2047-2053, 2412-2417`): `selected = all − selected` (respecting admitted).
3. 高级配置 collapsible (default collapsed) containing the existing rate input (`395`, `412-445`)
   split into `[value][unit ▾]`, the directory row, and the renamed 设为此分类默认路径 switch
   (keep receipt-gated persist). Collapsed header shows right-aligned summary.
4. `RateUnit` enum + `rate_bytes_per_sec` pure fn + table test for 5 units + 0. Replace the
   `* 1_048_576` literal at `395` with it.
5. Verify: fmt, clippy, `cargo test -p gui --bin gui native::discover`.

## S4 — clipboard, paste box, retire discover page  (AC3, AC4)

Files: `gui/src/native/mod.rs`, `gui/src/native/discover.rs`, `gui/src/prefs.rs`, `gui/src/main.rs`.

1. `prefs.rs:60-64` `StartPage` default → `Downloads`.
2. `mod.rs`: rail loses 发现 and 账号; account section moves into preferences. Add toolbar paste box
   that routes through the existing resolve → `Outcome::Detail` → Config path.
3. Clipboard: on window activation, if `prefs.check_clipboard` → read once; if new → same path.
   `last_clipboard: Option<String>` on `App`. Nothing happens while off.
4. Delete dead search/browse code in `discover.rs` after `lsp` references confirm no callers.
5. Verify: fmt, clippy, `cargo test -p gui --bin gui`.

## S5 — Windows real-window verification  (AC12, AC13)

Build on Windows per Environment; drive with real pointer at minimum window size; confirm grid,
collapsed/expanded advanced, toolbar enable/disable, status bar, caption buttons. Record evidence.

## Commit plan

- ✨ feat(gui): add clipboard-check and list-collapsed preferences (S1)
- ✨ feat(gui): group the download queue with collapsible headers and batch actions (S2)
- ✨ feat(gui): present download configuration as a grid with collapsible advanced settings (S3)
- ♻️ refactor(gui): make the queue the main window and add link paste/clipboard intake (S4)

## Status (2026-12-28)

Implemented and committed on `feat/gui-idm` (`43d473e`..`a9e696c`), docs in `6d8e7f2`. Nothing pushed.

Verified after the last edit: `cargo fmt --check` clean; `cargo clippy -p gui -p bili_core
-p core-cli --all-targets -D warnings` clean; `cargo test -p gui` → `native::` 12/0,
`prefs::` 10/0, `backend::` 9/0; Windows MSVC `cargo build -p gui --release --locked` exit 0.

**S5 / AC12 (headless visual acceptance) is NOT done — blocked on a user decision.**
Per spec §29 the approved path is private Xvfb + nested Sway. On this host:
`sway` is not installed, apt candidate is 1.7 (spec wants recent), `sudo` needs a password.
Direct GPUI on Xvfb with lavapipe renders nothing (renderer initialises on llvmpipe, window is
`IsViewable`, capture is 0.00 % non-black), matching the spec warning. GPUI's own
`platform/linux/headless` client is an event loop without a renderer and cannot satisfy AC12.
Real-input driving on the user's desktop is forbidden by user directive.

Follow-ups not in this change: account button still on the rail (R1.3); per-batch thread
count is impossible in core (`max_jobs` fixed at `CoreService::new`) and stays a settings value.
