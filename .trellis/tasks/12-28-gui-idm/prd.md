# GUI IDM window model: settings, season grouping, new-download dialog

## Goal

Redesign the native GPUI GUI into an IDM-style queue window driven by the
user's annotated OpenPencil design (v2). The main window becomes a download
queue grouped by season (collapsed by default, persisted expand state, batch
toolbar, per-row checkboxes); account leaves the rail and lives in settings;
the output path is shown only in the status bar. The new-download dialog uses
a grid episode selector (not a list) and a collapsible advanced section: rate
limit as `[value][unit ▾]`, a download-thread override, destination path, and a
"set as category default" switch. There is **no format control**.
The settings page gains a clipboard-link check switch (default off) and a
"list collapsed by default" switch.

Design source: `C:\Users\Administrator_\Desktop\BiliDL-设计稿\IDM模型(主窗口+弹窗)\BiliDL-IDM-v2.fig`
(`v2-main.png`, `v2-dialog.png`, `v2-dialog-collapsed.png`, `v2-settings.png`).

## Verified core facts (read from `bili_core/src`, worktree `feat/gui-idm`)

The thread setting extends core transfer behavior; the other controls reuse existing behavior.

| Fact | Evidence | Consequence |
|---|---|---|
| Grouping key is `ContentRef` on the plan's `SourceProject.reference` | `domain.rs:168-172` (`Video(Aid)/Bangumi(SeasonId)/Episode(EpisodeId)`), `domain.rs:620-626`, `context.project` on `StreamPlan` (`domain.rs:656`) | Bangumi groups by `Bangumi(season_id)`; multi-part videos group by `Video(aid)`. **Not** a `season_id` field on `JobSnapshot` — it is reached via `plan.context.project`. Jobs without a project are listed ungrouped. |
| `rate_limit` is a per-batch aggregate byte budget in **bytes/s** | `domain.rs:627-632` (`BatchSettings`, "One aggregate byte budget is shared by every resource admitted to this batch"), `download.rs:727` | The dialog's rate limit applies to the batch being created, not globally. `0`/empty → `None` (unlimited). |
| GUI already sets a per-batch `rate_limit` | `discover.rs:395` (`rate * 1_048_576`) | Relocate + add a unit dropdown; no new plumbing to core. |
| `max_jobs` limits simultaneous jobs | `CoreConfig.max_jobs` | Unchanged; not the task's download-thread setting. |
| `max_connections` limits total service connections | `CoreConfig.max_connections` | Separate from the GUI's default thread preference. The GUI host must not cap an explicit 64/128-thread request at the previous six connections. |
| No format option exists; container inferred from output path | `remux.rs:216` (`remux(inputs, topology, output, cancel)`), no `"mp4"/"mkv"` literals | No format control. Nothing to do. |
| Job control is per-job | `service.rs:360` `control(id, JobAction)`, `service.rs:350` `remove_jobs(ids, mode)` | Batch pause/resume = GUI loops `control` per id; delete is already batched via `remove_jobs`. |
| Snapshots arrive on a `watch` channel | `service.rs:365` `jobs()` | Row/group state is derived from `QueueSnapshot`, never stored as a second source of truth. |

## Requirements

### R1 — Settings page (do first; later steps depend on its switches)

- R1.1 Persisted prefs gain `check_clipboard: bool` (default **false**) and
  `list_collapsed: bool` (default **true**).
- R1.2 Both render with the existing `toggle(...)` switch helper (never a
  checkbox), under a 界面 group, with the sub-labels from `v2-settings.png`:
  "检查剪切板中的 B 站链接 — 窗口获得焦点时读取一次；识别到 BV / ep / ss 时弹出新建下载"
  and "列表默认折叠 — 记住每个剧集上次的展开状态".
- R1.3 Account management moves from the main-window rail to the settings
  page (账号 section). QR login stays native; a third-party verification
  requirement remains a persistent native stop with **no** browser/WebView
  path (spec §43).
- R1.4 The existing rate-limit setting remains in MiB/s; its unit label must
  not contradict the new dialog's unit list.

### R2 — Clipboard recognition (opt-in)

- R2.1 Read the clipboard **only** when the window gains focus and
  `check_clipboard` is on. No background listener, no polling, no timer.
- R2.2 Recognise only what `CoreService::resolve` already accepts
  (`ContentInput`); let core decide validity. The GUI does not implement a
  second URL parser.
- R2.3 On a new recognised link (different from the last one handled),
  open the new-download dialog prefilled with it. Never re-prompt for the
  same clipboard content twice.
- R2.4 Off by default; no clipboard access at all while off.

### R3 — Main window = queue

- R3.1 Rows grouped by the key in the table above. Group header shows
  title, a kind tag, per-group checkbox, chevron, aggregate `done/total`
  episodes, aggregate size, speed, progress bar and state
  (`v2-main.png`).
- R3.2 Groups collapsed by default per `list_collapsed`; each group's
  expanded/collapsed state is persisted per group key so it survives restart.
- R3.3 Batch toolbar 开始 / 暂停 / 取消 / 删除 acts on every checked row
  (and a checked group = all its rows). Pause/resume loops
  `control(id, JobAction)`; delete reuses the existing `DeleteTarget` flow
  with `remove_jobs(ids, mode)`.
- R3.4 Status bar shows the output directory; the dialog does not repeat it.
- R3.5 No discover/search page in the main window. Adding a download is
  via a paste box in the toolbar or clipboard recognition (R2).
- R3.6 Keep the Windows caption-button fix (`caption_button()` in
  `widgets.rs`, non-focusable, `.window_control_area(area)` + `.on_click`).

### R4 — New-download dialog

- R4.1 Episode selection is a **grid** (7 columns, 28 cells in the design),
  numbers centred, not a list. URL-pointed episode preselected (existing
  "unique/explicit resolved parts initially select themselves" rule,
  spec §27). 全选 / 反选 at the top-right.
- R4.2 Quality selector stays outside the advanced section (one concrete
  selector, default = highest *actual* obtainable choice; advertising a
  quality does not make it selectable — spec §27).
- R4.3 高级配置 is collapsed by default. Collapsed header shows the
  effective rate limit (right-aligned, ending before
  the chevron). Expanding reveals: 限速 `[value][unit ▾]` with `0 = 不限`;
  保存到 path row; "设为此分类默认路径" switch (off).
- R4.4 Rate unit list (user decision): `KiB/s · MiB/s · GiB/s · kbps · Mbps`.
  Byte units are 1024-based; bit units are 1000-based and divided by 8 when
  converted to `bytes/s`. Conversion is one pure function with a table test
  covering every unit and the 0 case.
- R4.5 Settings supplies the default download thread count (initially 4).
  Advanced configuration can override it for the current selection. Empty
  means use the default. Both accept integers 1–128 inclusive. Persist the
  effective count on each admitted task; later default changes do not alter
  existing tasks or change how many jobs run at once.
- R4.6 **No format control.**
- R4.7 "Set as category default path": when on, the chosen folder becomes
  the default for that category in prefs and the dialog closes with the
  batch admitted. When off, the path applies to this batch only.
- R4.8 Keep the path and primary action visible while the episode grid
  scrolls; validate on the real minimum-size window (spec §105).

## Acceptance Criteria

- [ ] AC1 Prefs file round-trips `check_clipboard` (default false) and
      `list_collapsed` (default true); a prefs file without the keys loads
      with defaults.
- [ ] AC2 Both switches render as switches and flip the persisted value.
- [ ] AC3 With `check_clipboard` off, focusing the window never opens the
      dialog even if the clipboard holds a valid link.
- [ ] AC4 With it on, focusing with a new valid link opens the dialog
      prefilled; the same clipboard content does not re-prompt; an invalid
      string is ignored with no dialog.
- [ ] AC5 Jobs group by `Bangumi(season)` / `Video(aid)`; expand state
      persists per group across restart; `list_collapsed` governs the
      default.
- [ ] AC6 Checking a group checks all its rows; 开始/暂停/取消/删除 act on
      exactly the checked set; with nothing checked the buttons are disabled.
- [ ] AC7 Output directory appears in the status bar and not in the dialog's
      collapsed state.
- [ ] AC8 Dialog shows a centred grid; the URL episode is preselected;
      全选/反选 work; quality default is the highest actual choice.
- [ ] AC9 Advanced section collapsed by default with a right-aligned summary
      that does not overflow; expanded shows rate pair, path row, switch.
- [ ] AC10 Rate unit conversion table test passes for all five units + 0.
- [ ] AC11 No format control exists in the dialog; output extension is
      unchanged from today.
- [ ] AC12 Verified in the real Windows GUI window at minimum size with
      real pointer input (not state tests); min/max/close caption buttons
      still work.
- [x] AC13 Rust formatting, focused Clippy with `-D warnings`, and focused
      download and GUI regression tests pass.
- [x] AC14 Test default inheritance and 1/128 acceptance plus 0/129 rejection.
      Loopback HTTP verifies concurrent requests, the shared service cap,
      exact assembled bytes, retained-prefix resume, and the single-stream
      fallback where safe byte ranges are unavailable.

## Out of scope

- System tray / hide-to-tray: GPUI 0.2.2 has no `StatusItem` on
  Windows/Linux and no `Window::hide()`. Would need Win32 `Shell_NotifyIcon`.
- Any format/container selection.
- Drag-and-drop of URLs (no drag-drop code in GUI or core).

## Notes

- Branch `feat/gui-idm`, created from `fix/ci-build-cache` (PR #20 head
  `f3111f3`). PR #20 stays CI-only.
- Commit with English Gitmoji Conventional Commits via the `commit`
  namespace, in implementation order, separate from PR #20's CI commits.
- No live Bilibili calls; verify with the offline-replay rig
  (`scripts/debug_gui.py`, isolated profile).
- Keep Rust 1.98.1 / GPUI 0.2.2 / gpui-component 0.5.1; do not re-lock.
