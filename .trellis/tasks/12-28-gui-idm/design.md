# Design: GUI IDM window model

Branch `feat/gui-idm`. Anchors are `file:line` at `f3111f3`. Read `prd.md` first.

## What already exists (do not rebuild)

| Need | Existing code | Action |
|---|---|---|
| Group jobs by source | `ProjectKey::Source(ContentRef)` / `project_meta()` `downloads.rs:59-96,125-127`; drill-in via `QueueView.project` | Keep the key. Replace drill-in with inline collapsible headers (R3.1-3.2). |
| New-download dialog | `Config` view + `ConfigRow` + `Config::{intent,matches,accept}` `discover.rs:265-365,2173-2228` | Keep the model. Restyle parts list → grid; add 高级配置 + 反选 (R4). |
| Preselect URL episode | Core narrows `?p=`/`ep`; `Outcome::Detail` selects the sole resolved part `discover.rs:720-747,1832-1848` | Nothing. Already correct. |
| Quality default = highest actual | `ConfigRow::set_initial_quality` → `catalog.select(quality: None)` `discover.rs:148-161,2297-2314` | Nothing. |
| Admission | `submit_config` → `Operation::Enqueue{selections,output_dir}` → `plan_in_directory` + `enqueue` `discover.rs:1008-1042`, `backend.rs:32-43,595-647` | Nothing. |
| Per-batch rate limit | `rate_limit: (rate>0).then_some(rate*1_048_576)` `discover.rs:395` | Add unit dropdown before this conversion (R4.4). |
| Default dir switch | 设为默认目录 already persists after first receipt `discover.rs` (~2119) | Rename to 设为此分类默认路径, keep the receipt-gated semantics. |
| Delete batch | `remove_jobs(ids, mode)` `backend.rs:574`, `DeleteTarget` `downloads.rs:98-111` | Reuse for toolbar 删除. |
| Caption buttons | `caption_button()` `widgets.rs:124-138` | Keep verbatim. |
| Switches | `toggle(id,text,selected,cx,change)` `preferences.rs:301-339` | Reuse for R1.2, R4.3. |

## What is genuinely new

1. **Prefs**: `check_clipboard: bool = false`, `list_collapsed: bool = true` in `GuiPrefs` (`prefs.rs:81-144`, `#[serde(default)]` → AC1 free). Expand-state map `expanded: BTreeMap<String,bool>` keyed by group key string.
2. **Selection state**: `QueueView.checked: HashSet<JobId>` (today there is none — `downloads.rs:113-123`). Checked set is recomputed against the current snapshot at action time, same pattern as `deletion_selection()` (`downloads.rs:846-866`), so removed jobs never linger.
3. **Speed**: not computed anywhere today. Derive from consecutive `QueueSnapshot`s in `QueueView`: keep `(revision, t, downloaded)` per job; speed = Δbytes/Δt over the last ≤2 s window. Pure fn `speed(samples) -> Option<f64>` + table test. This is presentation only (core owns bytes).
4. **Clipboard**: none exists. On GPUI window-activation event (`on_window_appearance_changed`/focus event in `mod.rs`), if `check_clipboard` → `cx.clipboard().read_text()`; if it differs from `last_clipboard` → treat as URL input through the existing resolve path. Core decides validity (R2.2).
5. **URL paste box**: toolbar input reusing the existing resolve/`Outcome::Detail` flow (`discover.rs:577-633` `ReadRequest`).
6. **Unit conversion**: pure fn `rate_bytes_per_sec(value: f64, unit: RateUnit) -> Option<u64>`; `RateUnit = {KiBps, MiBps, GiBps, Kbps, Mbps}`. Byte units ×1024ⁿ, bit units ×1000ⁿ ÷ 8. `0` → `None`.

## Structural decision: what happens to `Page::Discover`

`Page` has five variants (`mod.rs:30-37`). The IDM main window has no discover page. Plan:

- `Page::Downloads` becomes the main window content: paste box, batch toolbar, grouped queue, status bar.
- `Page::Discover` search/browse UI is **removed** from the rail. The `Config` view (new-download dialog) is kept and becomes `Page::NewDownload` (or stays reachable as a layer) — it is the dialog.
- `Page::Preferences` gains 界面 switches and the 账号 section (moved from the rail).
- Startup page default changes `StartPage::Discover` → `Downloads` (`prefs.rs:60-64`).

Risk: `discover.rs` is 2706 lines with search/browse code that becomes dead. Decision: remove it in the same change rather than leave dead code, but keep the resolve/config/admission path. Verify with `lsp` references before deleting each symbol.

## Implementation order (each step compiles, clippy-clean, committed separately)

1. **S1 prefs + settings** — `prefs.rs` fields; two switches in `preferences.rs`; AC1, AC2. (No UI reachability dependency; later steps read these fields.)
2. **S2 queue grouping + collapse + selection + toolbar + status bar + speed** — `downloads.rs`, `mod.rs`; AC5, AC6, AC7. Keep `native::downloads::tests` (39) green.
3. **S3 new-download dialog** — `discover.rs` `Config`: grid, 全选/反选, 高级配置 collapsible, rate pair + unit, rename default-dir switch; AC8–AC11.
4. **S4 clipboard + paste box + remove discover page** — `mod.rs`, `discover.rs`; AC3, AC4.
5. **S5 Windows verification** — real window, min size, real pointer; AC12, AC13.

S1→S2→S3 are independent in files but ordered so prefs exist first. S4 depends on S2's main window existing.

## Download-thread settings

The GUI stores a default (initially 4) and offers an optional override in
Advanced. It captures the effective value (1–128) in the existing job
context at admission. No explicit context value on older records means
single-stream transfer. This does not change the simultaneous-job limit.

Core probes for exact byte ranges and a strong representation validator
before parallelizing. Requests share the service connection semaphore and
the batch's rate budget. Keep bounded range buffers and write only contiguous
bytes with the existing digest, sync, and checkpoint path. Never mix ranges
across validators; an unsupported range capability can use the existing
single-stream transfer, not evade throttling or access errors.

Format control, tray, and drag-and-drop stay out of scope.
