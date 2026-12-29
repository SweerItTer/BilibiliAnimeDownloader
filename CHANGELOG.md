# Changelog

## Unreleased

## [2.0.0] - 2026-12-29

### ✨ Features

- Manage downloads in a dedicated queue with full-width progress bars. Single downloads stay on one row; multi-download projects can be collapsed. The side panel shows an overview, saved files, media checks, and source information without shifting the queue.
- Show the signed-in account's Bilibili avatar in the GUI.
- Store GUI settings, download records, and update data in `data/` next to the launcher. Import legacy Windows settings and history without moving downloaded media. Remembered sign-in stays in the OS keyring and is not imported automatically. History still opens files at their original locations.
- Save only the merged media by default. Subtitles and danmaku are opt-in. The GUI can save subtitles as SRT or ASS; danmaku is saved as one ASS file.

### 🐞 Fixes

- Keep the custom Windows title bar while using native Windows behavior for its controls and system menu.
- Offer only qualities with usable media addresses and don't silently downgrade the requested quality. Recover audio from the selected quality's response when the initial catalog omits it, while still allowing legitimate video-only downloads.
- Retry eligible failed remuxes from verified retained media, and distinguish transfer progress from media that is ready to open.

### 📦 Build/Packaging

- Publish the Windows x64 native GUI as a ZIP and the Linux x64 CLI as an archive.

## [2.0.0-alpha.9] - 2026-12-28

### ✨ Features

- Open directly to the download queue in a smaller 960×680 window with a tighter navigation rail.
- Paste a Bilibili link into the GUI, or opt in to reading the clipboard for a link when the window gains focus.
- Select episodes in a grid, enter the download speed limit as a value and unit, and save the output folder as the default for that content category.
- Expand or collapse download groups, set whether groups start collapsed, and select a whole group for bulk queue actions such as start, pause, cancel, or delete.
- Set a default of 1–128 download threads in Settings and override it for individual downloads in Advanced. Downloads transfer byte ranges in parallel when the source supports safe range requests.

### 🐞 Fixes

- Make the Windows title bar controls more compact and fix minimize, maximize, and close clicks.

### 👷 CI/CD

- Run each target's locked tests and the GUI build as separate jobs in parallel with the CLI/SDK build instead of one serial chain, keeping every check and the `CI result` gate.

## [2.0.0-alpha.8] - 2026-12-27

### ✨ Features

- Restructure the native GUI around browsing, content details and one shared single/bulk download dialog. Add strict per-part quality checks, batch directories and rate limits, retained admission receipts, grouped three-state history, media information, Windows file location and ownership-verified recycling.
- Add saved Light, Dark and System GUI appearance with neutral surfaces, readable status colors and restrained corners. Keep the accent color, background brightness and image opacity independent.
- Add shared credential profiles with opt-in remembering and per-job account selection. Keep QR sign-in native. When Bilibili requires third-party verification, explain the stop without opening a browser.
- Add shared video search sorting to Core, CLI and GUI: relevance, views, newest, danmaku, favorites and comments. Preserve server pagination and reject unsupported category/order combinations before authentication or network requests.
- Replace the desktop shell with native GPUI and a sea-blue default. Add window-local Tab, Shift+Tab, H, U and `/` shortcuts without intercepting text entry or dialogs. Keep GUI update checks separate from CLI packages and headless validation.
- Add `download --list-resolutions` and readable `qualities` output: one table per part retains descriptions, dimensions, frame rate and codecs, with separate login/VIP requirements and returned-address evidence. Queries create no download jobs and keep machine-readable JSON output.
- Add a shared update protocol in `bili_core` and the `bili update [--check] [--pre-release[=true|false]]` command on top of it: per-product release descriptors, SemVer-precedence selection across stable and pre-release channels, verified archive download, a versioned install layout with an atomic `CURRENT` pointer, and a throttled reminder that announces each available version at most once per channel.
- Discover updates through one bounded static HTTPS catalog shared by CLI, GUI and TUI; retain product/target isolation and stable/pre-release SemVer precedence without client Releases API calls or API keys.

### 🐞 Fixes

- Match PGC filtering to the Bilibili web index, including source-provided fields and sorting. Preserve compatible selections between Anime and Chinese Animation and explain unavailable filters.
- Return to the top after successful discovery pagination or filter changes while preserving position on failed or cancelled requests.
- Keep internal sidecar JSON/lock files in the state directory, migrate old ownership records, and remove empty generated project folders after recycling media while preserving unrelated files.
- Bound cover texture caching, skip offscreen image work and avoid copying every result card during each frame.

- Use the current WBI search endpoint and obtain server-issued device cookies when needed. Pause subsequent API requests after HTTP 429 according to `Retry-After`, instead of allowing repeated requests during the cooldown.
- Retry remuxing complete downloads from their validated local checkpoints without requiring fresh media addresses. Keep incomplete recovery and strict representation, file hash and output checks.
- Explain when an old task references an unavailable account and direct users to select an existing account, instead of asking a currently logged-in user to scan again.
- Preserve the active account's task identity when upgrading to remembered login, and offer a direct retry with the current account for old failed tasks. Allow complete media to finish local remux even when the captured account is unavailable; requested sidecar failures remain visible.

- Treat API frame-rate labels as catalogue metadata while retaining strict native packet-copy timing checks, so a mislabeled frame rate does not reject a completed transfer. Preserve original representation keys and recovery files.
- Simplify account menus and download configuration: show larger quality lists, pin folder/default controls, use a vector close icon, and remove Skip and the duplicate close action. Support opt-in saved login in an explicit persistent GUI profile.

- Move GUI search beside the category tabs, increase text input padding, round filter surfaces and selected sort buttons, and center the empty search prompt. Add an explicit anonymous live launch with private storage and no response replay.

- Keep search, browsing and detail requests visibly pending until they finish or are cancelled. Disable paging and bulk-selection controls during pending work, and retain actionable retry errors until dismissal or retry. Give foreground operations priority over bounded cover requests, retry transient API GET failures within configured limits, and retain safe failure stages and HTTP status codes.
- Preserve validated video and audio bytes after pause or a dropped connection. Show actual downloaded and total bytes when the total is known, and distinguish transferring, remuxing, verifying and saving.
- Recheck a completed file's size and SHA-256 when opening Media Information. Report files that are missing or no longer match the saved result.
- Fill the detail page with a responsive full-width episode grid and a compact single-part download action. Wrap download-dialog episode choices across its available width. Preserve original part selection when reopening details or deliberately preparing a removed task again.
- Keep whole-video and explicit-part detail drafts separate, so opening `?p=2` after the whole video retains the requested original part through configuration and admission.
- Distinguish provider quality names from video pixel dimensions in download preparation and history; retain widescreen source dimensions without resizing or silently selecting a lower quality.
- Blend GUI background opacity once over a neutral light/dark base, with a separate neutral brightness control. Full opacity and brightness preserve original colors; changing the accent does not tint the image.
- Keep the GUI header and window controls readable over background photos, remove duplicate title-bar branding, and disable history verification actions while another request is pending.
- Keep disabled GUI button labels readable in Light and Dark appearances by applying the native disabled tint once.
- Bound download preparation to a floating dialog, move batch limits into collapsed advanced options, and inherit a separately saved default limit for new drafts. Show concrete obtainable quality choices instead of advertised-only or duplicate highest options.
- Preserve portrait and landscape cover proportions in the GUI, use poster slots for Bangumi/Film, remove the redundant category caption, and center single-line input text with clearly muted hints.
- Restrict the Windows recycle-bin adapter to its supported platform so Linux GUI workspace checks can compile.
- Keep packaging-time diagnostic profiles in an independent system temporary directory, so Windows extended staging paths do not make the CLI doctor reject its private profile.
- Ignore a null or non-numeric top-level play URL quality when matching returned-address evidence, falling back to the direct segment quality as the representation parser already does.
- Fill a missing `support_formats` description from the same-ID accepted-quality description instead of showing a generic label; richer per-format descriptions still win.
- Recheck the selected version under the installation lock to prevent stale updaters from activating an older payload; validate staged payloads against the candidate identity.
- Isolate staged doctor checks from the developer working directory and DLL search path.
- Keep canonical Windows executable paths when validating staged updates and starting installed payloads, so deeply nested directories do not fail at process creation. Retain complete package/native checks and preserve the old version before activation.
- Restore ordinary Windows workspace checks while retaining static CRT enforcement for shipping bootstraps; correct cross-platform bootstrap tests and updater Clippy failures.
- Accept Linux update archives whose file symlinks precede their targets; retain final checks for missing, cyclic, directory and out-of-tree link targets.

### 💥 Breaking Changes

- Replace the genre-only `BrowseQuery` and `BrowseConditions` Rust fields with typed source filter groups, exact values and advertised sorting. Matched SDK consumers must update their callers and rebuild.
- Add optional `CoreConfig.api_replay` and exported `OfflineApiReplay` for isolated response-data checks. Struct-literal and matched SDK consumers must rebuild; `CoreConfig::new` keeps replay disabled by default.
- Extend public Rust discovery, plan, error and job structs with typed filters and optional metadata. Source consumers must supply the new fields and rebuild matched SDK binaries; older serialized state defaults missing optional fields. OS recycling is supplied through the trusted host adapter in `CoreConfig`.
- Add `sort` to the public Rust `SearchQuery` struct. Source callers must supply `SearchSort` and rebuild matched consumers; serialized queries without the field retain the default order.
- The stable package entry remains unchanged, but the CLI and native runtime now live under `versions/<id>/`, selected by `CURRENT`. `2.0.0-alpha.6` cannot update to this layout; manually extract the first compatible package into a new directory rather than overwriting an Alpha 6 installation. No automatic migration is provided.

### 📝 Documentation

- Document installation, local builds, CLI use from Codex and Claude Code, and the absence of a built-in MCP server. Link to separate English and Chinese user guides.
- Add community conduct, contribution, security and accessibility guidance, plus issue forms and a pull request template.
- Document the shared CLI update protocol, Windows path handling and reproducible offline package acceptance; retain historical Linux/Windows results and the GUI's implemented product isolation and headless validation contract.

### 📦 Build/Packaging

- Use release code generation for Windows CI tests to stay within MSVC's import-library object limit without dropping either Core library format.
- Package the GUI with the shared versioned layout, a product-specific descriptor and a static GUI-subsystem bootstrap. Inspect the actual PE subsystem, GUI system dependencies and full source/license/native closure; preserve long Windows font/license paths during staging and cleanup.
- Fingerprint native compiler version output as bytes so localized MSVC diagnostics do not fail the FFmpeg source build when their encoding differs from Python's locale.
- Use system XCB and xkbcommon libraries for Linux GUI builds and package checks, without adding those dependencies to the CLI.
- Remove WebView2 and its license payload from the Windows GUI. Check that the Windows archive has no bundled browser runtime.
- Stage Linux and Windows CLI builds with their matching FFmpeg source and product-only checksums.
- Emit a `bili-update-cli-<target>.json` descriptor beside each CLI package, check it against the packaged CLI's own `--json doctor` identity, and cover it in the product checksums.

### 👷 CI/CD

- Route pull requests through Docs, CLI (`core-cli`, `bili_core`, and `core-bootstrap`), GUI, or full-workspace checks with a stable `CI result` gate; keep tag releases on the full offline qualification path.
- Reuse validated native FFmpeg, synthetic-corpus/tool, and Rust build caches without skipping current Rust builds or checks.
- Fix the truncated Linux build-container digest so the matrix job can pull the published CI image.
- Retry the pinned FFmpeg source download on transient connection failures; the SHA-256 pin still rejects any bad bytes.
- Archive successful CI runs' non-product handoffs in GHCR with digest-pinned readback before deleting Actions copies. Use a trusted default-branch workflow; preserve failed-run inputs and both SDK verification modes without uploading the unused rlib SDK archive.
- Publish the Windows x86_64 GUI ZIP with the Linux CLI from the same tag workflow. Both packages require independent verification before publication.
- Rebuild and deploy the static update catalog after publication. Manual runs can refresh the catalog without building or publishing a release.
- Keep `Cargo.lock` checkouts LF on both Linux and Windows so the byte-for-byte SHA-256 check matches across platforms.


### ✅ Tests

- Add disposable debugging of the actual native GUI with private settings/tasks/output, memory-only accounts, required process-local proxy restrictions and no update worker. Preserve the private settings destination when resetting appearance.
- Add bounded local API response replay for the real Core and GUI detail/selection/configuration path; reject missing responses without live fallback and remove the alternate Review GUI. Supply reproducible synthetic scenarios through `scripts/debug_gui.py`.
- Add an offline child-process crash regression for committed job recovery, uncommitted media tails and Range continuation with ETag and SHA-256 checks. This covers process termination, not physical power-loss qualification.

## [2.0.0-alpha.7] - 2026-12-27

The Linux and Windows packages passed independent qualification, but publication rejected the Windows `Cargo.lock` digest because CRLF checkout changed the bytes. No release assets were published. The tag is retained.

## [2.0.0-alpha.6] - 2026-10-29

### ✨ Features

- Add the Linux x86_64 `bili` CLI over reusable `bili_core`: search, downloads that merge video and audio, saved subtitle and danmaku files, and anonymous or explicitly remembered login.

### 🐞 Fixes

- Validate search and video responses, and preserve explicit access, verification, and subtitle/comment file failures.
- Include HTTP status codes and distinguish connection failures from timeouts without logging private request data.
- Apply URL safety checks to QR challenges and stream backups; preserve managed output integrity.
- Fix option validation and download-size checks in the basic package test.
- Trust only the checked-out repository inside the release container so Git can validate the tag and branch.
- Include the synthetic test video's checksum manifest in the bundle sent to the independent package checker.

### 📦 Build/Packaging

- Build trimmed FFmpeg 8.0.3 shared libraries from pinned source and package them with the CLI, matching source, checksums, and notices. No FFmpeg executable is shipped or invoked.

### 👷 CI/CD

- Use the same build, offline qualification, and publish workflow for every version tag; the tag controls only GitHub prerelease/latest metadata.
- Require offline package, dependency, native-library, license, isolated CLI, and synthetic managed-remux checks before publication. Online media checks are separate manual acceptance and do not gate publication; external-service access is not guaranteed.
- Configure Python 3.13 explicitly in the publisher because its receipt verifier requires `tomllib`; do not rely on the Ubuntu runner's default Python.
- Reuse a pinned Ubuntu 22.04 image containing Python, Rust, and build tools for Linux builds. Rebuild the image when its inputs change and check it on a fresh runner before use.
- Check packages on separate machines without the build environment. Rust builds reject a toolchain version that differs from the checked-out source.
- Check the repository's current default branch before publishing, so renaming it does not break releases.
- Upload verification reports from the VM that creates them, including failed checks; failed offline checks still block publication.

### 📝 Documentation

- Add concise CLI usage and separate native build instructions.

### Verified / Known Limitations

- Local alpha.6 package validation and offline merge passed. The actual offline gate and publisher verification/metadata scripts passed locally; hosted CI repeats the required checks before publication.
- The diagnostics changes passed Rust formatting, workspace all-target Clippy, and 105 Rust tests (1 ignored). Packaging scripts passed 12 Python tests.
- Recovery stability and performance have not been fully tested.
- GUI, Aria2, verification WebView, search sorting, and corrupted-segment repair are not delivered.
- The application uses the MIT License with Commons Clause. FFmpeg is separately licensed LGPL-2.1-or-later; preserve its source, replacement rights, and notices. The application's restriction does not apply to FFmpeg.

### 💥 Breaking Changes

- Replace the legacy Python/Qt application with a Rust CLI-first workspace. The GUI is not delivered in this Alpha.

## [2.0.0-alpha.5] - 2026-10-29

This attempt was canceled during build after local preflight reproduced the publisher's missing `tomllib` under Ubuntu 22.04's default Python 3.10. No draft or public files were created. The tag is retained.

## [2.0.0-alpha.4] - 2026-10-29

The package built and passed offline checks, but anonymous API access from the GitHub-hosted verifier returned HTTP 412 and blocked publication. The identical candidate passed anonymous discovery, download and merge locally. The tag is retained; no public files were published.

## [2.0.0-alpha.3] - 2026-10-29

The CLI package was built, but the independent anonymous `info` check failed with a generic `Transport` error. No public files were published; the precise remote cause was not established. Its tag is retained.

## [2.0.0-alpha.2] - 2026-10-29

The CLI package built successfully, but the independent offline check stopped because its test video's manifest was missing. No application files were published. Its tag is retained; alpha.3 includes the manifest.

## [2.0.0-alpha.1] - 2026-10-29

The first release attempt stopped at Git's repository-ownership check before building a package. No application files were published. Its tag is retained; alpha.2 contains the fix.
