# Shared update protocol

## 1. Scope / trigger

Every shell (CLI, GUI, TUI) updates through this one protocol. `bili_core::update` owns release discovery, descriptor validation, archive verification and exit codes; `bili_core::install` owns the installation transaction. A shell owns only scheduling, presentation, channel precedence and the runtime check it runs against a staged payload.

Read this before adding an update command, a release asset, a package layout or a GUI updater.

**Status: Linux CLI update delivery is qualified; the static catalog is deployed. Native Windows CLI offline package acceptance passed on 2026-11-01.** Windows process startup retains canonical verbatim executable paths; §9 records the repair, actual package results and verification boundary. This GUI branch implements the shared protocol and passed native Windows offline package acceptance; see the GUI update specification. GUI release publication remains unchanged.

## 2. Signatures

```rust
// bili_core::update
pub const PROTOCOL: u32 = 1;              // descriptor + build_identity schema
pub const CHECK_INTERVAL_SECS: u64 = 86_400;
pub enum Product { Cli, Gui, Tui }        // serde: "cli" | "gui" | "tui"
pub enum Target { LinuxX86_64Gnu, WindowsX86_64Msvc }
pub enum Channel { Stable, PreRelease }   // serde: "stable" | "pre-release"
pub struct UpdateSettings { allow_pre_release: bool, check_updates: bool, auto_update: bool } // defaults: false, true, false
pub struct Identity;                      // Identity::new(Product, Target, &str) parses the version once
pub struct Descriptor;                    // Descriptor { schema_version, product, target, version, archive }
pub struct ArchiveRef;                    // ArchiveRef { name, format, sha256, size }
pub struct UpdateCandidate;               // UpdateCandidate { tag, version, channel, descriptor }
pub enum CheckOutcome {                   // Available carries the candidate; the other two carry the running version
    Available(UpdateCandidate),
    UpToDate { current: Version },
    NoCompatibleRelease { current: Version },
}
impl CheckOutcome {                      // the stable way for a shell to consume the result
    pub fn candidate(&self) -> Option<&UpdateCandidate>;
    pub fn is_available(&self) -> bool;
}
pub struct Updater;                       // Updater::new() pins the official HTTPS index and repository
impl Updater {
    pub async fn check(&self, identity: &Identity, channel: Channel) -> Result<CheckOutcome, UpdateError>;
    pub async fn download(&self, candidate: &UpdateCandidate, destination: &Path) -> Result<u64, UpdateError>;
    pub fn archive_url(&self, candidate: &UpdateCandidate) -> Result<Url, UpdateError>;
}
pub struct ReminderStore;                 // ReminderStore::new(dir)
impl ReminderStore {
    pub fn begin_check(&self, now_unix: u64, interval_secs: u64) -> Result<CheckPermit, UpdateError>;
    pub fn record_notification(&self, channel: Channel, version: &Version) -> Result<bool, UpdateError>;
}

// bili_core::install
pub const MARKER_FILE: &str = ".bili-install.json";
pub const CURRENT_FILE: &str = "CURRENT";
pub const VERSIONS_DIR: &str = "versions";
pub const UPDATE_DIR: &str = ".update";
impl InstallRoot { pub fn discover(current_exe: &Path) -> Result<Self, InstallError>; }
pub fn install_payload<F>(current_exe: &Path, identity: &Identity, candidate: &UpdateCandidate,
                          archive: &Path, validate: F) -> Result<Installed, InstallError>
    where F: FnOnce(&Staged<'_>) -> Result<(), InstallError>;
pub struct Installed { pub id: VersionId, pub version: Version }
```

`Identity::descriptor_name()` is `bili-update-<product>-<target>.json`. `Target::archive_kind()` is the only archive format a target may ship.

The block above is the surface a shell consumes, not an exhaustive listing of the crate's public items; constructors, field types and internal helpers are deliberately omitted. Take the real signatures from `bili_core/src/update/mod.rs` and `bili_core/src/install/mod.rs` before writing a shell.

## 3. Contracts

### Release assets

One GitHub Release, tagged `v<semver>`, may carry descriptors for several products and targets:

| Asset | Meaning |
|---|---|
| `<package>.tar.gz` / `.zip` | Product package; existing names are preserved |
| `bili-update-<product>-<target>.json` | Descriptor for exactly that product and target |
| `bili-native-source-<target>.tar.gz` | Matching FFmpeg source, recipe and notices |
| `SHA256SUMS` | Checksums over the published assets |

`bili-<target>-release.tar.gz` (Linux) and `bili-<target>-release.zip` (Windows) are the current CLI package names. Every product publishes its own descriptor asset, so a GUI release never overwrites the CLI descriptor and one tag can serve several product/target lines. A release without a descriptor for this product and target is skipped — the check continues with other qualifying newer releases rather than concluding that no update exists.

### Descriptor

```json
{
  "schema_version": 1,
  "product": "cli",
  "target": "x86_64-unknown-linux-gnu",
  "version": "2.0.0",
  "archive": {
    "name": "bili-x86_64-unknown-linux-gnu-release.tar.gz",
    "format": "tar.gz",
    "sha256": "<64 lowercase hex characters>",
    "size": 12345678
  }
}
```

- `schema_version` must equal `PROTOCOL`; unknown extra fields are ignored for forward compatibility.
- `product` and `target` must equal the compiled identity; `version` must equal the release tag, the descriptor and the identity the new payload reports, and must be strictly greater than the running version. None of these fields decides what the running shell is; they are checked against it.
- `archive.name` is a plain basename (no separators, no `..`, no leading dot, ≤128 characters), `format` must be the target's only legal format, `sha256` is 64 lowercase hex characters, `size` is between 1 and 512 MiB.
- The publisher must find the archive exactly once among the release assets and verify its advertised size against `archive.size` before including the descriptor in the static index.

### Static index and publication

The deployed official client entry is `https://sweeritter.github.io/BilibiliAnimeDownloader/updates/v1/index.json`. The client performs one bounded HTTPS GET; it never calls the Releases API, supplies a shared API key, scrapes HTML, or falls back to API discovery.

```json
{
  "schema_version": 1,
  "releases": [
    { "tag": "v2.0.0", "descriptors": [] }
  ]
}
```

Each `descriptors` element is the existing descriptor object above, not another URL. The index has at most 1,000 releases and 1 MiB of decoded response bytes; excess is an explicit error, never a truncated successful check. Unknown extra fields are ignored. Tags must be unique canonical `v<semver>` values, and each release has at most one descriptor per product/target. A published release without a supported descriptor remains present with an empty array: removing it would incorrectly turn `NoCompatibleRelease` into `UpToDate`.

The existing release workflow publishes qualified archives and descriptor assets first, then rebuilds and deploys this complete catalog through Actions-based GitHub Pages. Its approved manual entry rebuilds/deploys the catalog only: it must not build or publish an application release or bypass the tag/main release gates. Only the CI publisher uses the Releases API and its existing `GITHUB_TOKEN`; users need no token.
The publisher excludes drafts, noncanonical tags and tags whose prerelease flag disagrees with SemVer; it validates descriptor schema, identity, tag version, archive name, format, digest and advertised archive size. Invalid present descriptors fail publication rather than silently disappearing.

Keep stable and pre-release history together. A later publication of an older tag must not overwrite a newer channel pointer; Rust selects by SemVer precedence rather than publication order. Publish the index via Pages, not as an application release asset, without changing the installer/layout protocol. Serialize publication so overlapping releases cannot deploy an older catalog last.

### Selection

1. Fetch and validate the complete static index; reject an unsupported schema, malformed index, duplicate tag or duplicate product/target descriptor.
2. Compare with `semver` **precedence**: build metadata never makes a version newer. Only a strictly higher version is a candidate, so a downgrade is not expressible.
3. `Stable` accepts versions without a pre-release segment; `PreRelease` accepts both and takes the highest of the two. It never steps down to a pre-release when a stable version is higher.
4. The highest remaining release that ships a valid descriptor for the compiled product and target wins. Missing descriptors are skipped; `NoCompatibleRelease` means every newer release in the selected channel lacks one. A qualifying matching descriptor that fails validation is an error, never a silent skip.
5. Downloads still use the official repository's tag-specific `/releases/download/<tag>/<archive.name>` URL. The index cannot choose another repository or supply an arbitrary download URL.

### Configuration

`update` is an optional block in the ordinary settings file (explicit `--config` only):

```json
{ "update": { "allow_pre_release": false, "check_updates": true, "auto_update": false } }
```

Absent keys keep these defaults, so older settings files stay valid. The root object still rejects unknown keys. A shell's flag wins for one invocation: `allow_pre_release = true` plus `--pre-release=false` checks the stable channel.

`auto_update` is a GUI-only preference. The CLI refuses an explicit `update` command while it is true and explains the setting; it never installs anything on its own. Its automatic reminder is check-only.

### GUI integration

The native GUI implements this shared protocol, including its own headless validation entry and versioned package. Native Windows package/runtime acceptance is recorded in the [GUI update integration specification](../../gui/backend/update-protocol.md); CLI acceptance does not substitute for that evidence. Linux GUI window/runtime qualification remains separate.

The GUI uses this same `Updater` with a compile-time `Identity(Product::Gui, target, version)`; a CLI-only release never authorizes installing a CLI package into a GUI installation. Missing GUI descriptors produce the same no-compatible outcome, not a CLI fallback. The GUI owns async scheduling, check/result presentation and its `auto_update` preference, not discovery or installation logic. Explicit channel choice overrides saved `allow_pre_release` for that operation.

Before activation, the GUI supplies its own headless staged-payload validator: check candidate product/target/version and the packaged native closure without opening a window or invoking the CLI. GUI acceptance must exercise that validator and failure preservation; the CLI doctor is not a substitute.

The shared catalog, descriptors, identity/channel rules and pre-activation failure preservation apply across shells. Windows GUI activation selects a separately validated version without overwriting the current EXE/DLLs. Restart first joins the backend and update workers, then launches the stable entry with the original arguments. No BAT/helper handoff or post-activation automatic rollback is used. Linux GUI package inspection does not establish native window/runtime qualification.

### Installation layout

```text
<root>/.bili-install.json     marker: schema_version, layout_version, bootstrap_protocol, product, target
<root>/CURRENT                one payload id, "v-" + 32 lowercase hex
<root>/versions/<id>/         one complete payload per version
<root>/.update/               private staging for one transaction
```

- The root is found by walking up at most five directories from the running executable. There is no install-prefix override and no marker search elsewhere.
- `bin/bili` (Linux) or `bili.exe` (Windows) is the payload entry; the native library closure lives with it in the same version directory.
- On Windows, runtime validation and stable-entry startup pass the existing executable's `fs::canonicalize` result to `Command`. Keep the verbatim path prefix: filesystem extraction and metadata can succeed for a normal path that Win32 process creation rejects. Do not shorten the test installation, relocate the candidate or strip the prefix as a substitute. This changes process invocation only; filesystem path/component limits remain in force.
- The transaction verifies the archive's size, digest and layout, expands it into the private staging directory, checks every payload identity, runs the caller's `validate` callback, and only then replaces `CURRENT` with a single rename. A failure before that rename leaves the previous pointer untouched.
- Tar file symlinks may precede their target entries. Extraction checks lexical containment and refuses writes through symlink parents; after the complete archive is extracted, `archive::check_links` must reject dangling, cyclic, directory and out-of-tree targets before inventory validation or the staged callback. Do not require a symlink target to exist while later archive entries are still pending.
- Files outside the layout are never touched. No automatic rollback, no background daemon and no startup repair process is part of this protocol.

### Identity and the shell's validation callback

The identity is compiled into the shell (product, target, version) and is the only authority for what may be installed. Package metadata is checked against it and can never widen it. The CLI's callback runs the staged payload as `--json doctor` with a private profile and an empty inherited environment, then requires the `schema_version: 1` / `type: "doctor"` envelope, `data.build_identity.{product,target,version,update_protocol}` equal to the candidate identity, and a successful `data.native` object. A GUI passes its own headless equivalent; it must not accept a payload it could not run.

Automatic reminders are shell policy: human terminal only, never with machine-readable output, never for offline diagnostics, at most once per 24 hours, at most one announcement per channel and version, silent on failure, and never changing the command's exit code. Offline diagnostics means commands that must not reach the network, such as `doctor`, `update` itself and login/logout/job inspection. A local business command still qualifies: `merge` on local files is a tracked business command, so it can trigger the automatic check even though it needs no Bilibili request. The reminder directory is per product, target and *selected* channel — not the channel of whichever release was found.

## 4. Validation / error matrix

| Condition | Classification |
|---|---|
| Draft, noncanonical tag, prerelease flag disagrees with the version | Publisher excludes release |
| Invalid index JSON/shape, duplicate or noncanonical tag | `UpdateError::MalformedIndex` |
| Duplicate product/target descriptor within one release | `UpdateError::AmbiguousDescriptor` |
| Every qualifying newer release lacks a descriptor for this product and target | `CheckOutcome::NoCompatibleRelease` |
| Descriptor schema, product, target or version disagrees | `UpdateError::{UnsupportedSchema, ProductMismatch, TargetMismatch, VersionMismatch}` |
| Unsafe archive name, impossible format, bad digest or invalid size | `UpdateError::{UnsafeAssetName, ArchiveKindMismatch, DigestMismatch, SizeMismatch}` |
| Named archive absent, advertised twice, or advertised size disagrees | Publisher rejects catalog publication |
| More than 1,000 index releases | `UpdateError::TooManyReleases` (never "up to date") |
| Transport, HTTP status, rate limit, oversized body, timeout | `UpdateError::{Transport, HttpStatus, RateLimited, ResponseTooLarge, Timeout}` |
| Reminder state locked by another process | `UpdateError::Busy`; the caller must not wait |
| Running executable not in a packaged installation | `InstallError::NotPackaged` |
| Marker or `CURRENT` missing or mismatched | `InstallError::{MarkerInvalid, CurrentInvalid, MarkerMismatch}` |
| Candidate not newer, payload identity disagrees, layout or inventory wrong, digest wrong | `InstallError::{Downgrade, PayloadIdentity, ArchiveLayout, InventoryMismatch, ArchiveDigest}` |
| File symlink is dangling, cyclic, resolves to a directory or escapes the extracted tree | `InstallError::ArchiveLayout` |
| Validation callback rejected the staged payload | `InstallError::Validator` |

Shells map these to their own exit codes; the CLI uses 2 only for local input and configuration errors, and 4 for remote, remote-metadata, lock, corruption and filesystem failures. Error text is static: no URL, header, body or credential ever reaches a message.

CLI archive-layout, inventory, payload-identity and staged-runtime rejections have distinct static operation labels, all retaining exit 4. A generic `Corruption` envelope alone is not evidence of a path-length failure.

## 5. Good / base / bad

Good: a GUI calls `Updater::check` for `Product::Gui`, shows the candidate, downloads it into a private directory, and runs its own headless payload check before letting `install_payload` replace `CURRENT`.

Base: an offline diagnostic command prints its report and never performs a network check.

Bad: a shell calls the Releases API, parses release assets itself, compares versions with `Ord` (build metadata), treats an incomplete index as "up to date", or installs a payload whose runtime validation it never ran.

## 6. Tests

Required discovery coverage: a complete static-index HTTP response, stable/pre-release union and precedence, build metadata, out-of-order publication, missing GUI versus CLI descriptors, matching descriptor defects, duplicate tags/descriptors, schema and byte/count bounds, HTTP failures, redirect allow-list and absence of API fallback. Publisher coverage must retain descriptor-less releases, exclude drafts/inconsistent tags, and reject descriptor/archive identity or size defects before deployment. Preserve reminder intervals, failed-check throttling, per-channel deduplication, busy locks, clock rollback, corrupt state, settings compatibility, flag strictness, exit-code classes, and doctor envelope/size rejection.

`archive_file_links_can_precede_targets_but_must_resolve` must place a tar symlink before its target, accept the contained file once extraction finishes, read the linked bytes, and reject a target that remains missing. The real Linux package exposed this ordering assumption; an archive test that writes every target first cannot regress it.

Observed results (2026-10-30): feature baseline `6b6906c` ([CI 40993213232](https://github.com/SweerItTer/BilibiliAnimeDownloader/actions/runs/40993213232)) and version-only QA candidate `09a11f0` ([CI 40997142311](https://github.com/SweerItTer/BilibiliAnimeDownloader/actions/runs/40997142311)) passed Linux/Windows CLI-source builds and tests, MSVC package inspection, and Ubuntu 22.04/24.04 package checks.
Full-workspace Clippy passed before the forward-link repair; the repair then passed all 19 installer tests, affected-core all-target Clippy, and workspace formatting.

An earlier Linux package smoke passed extraction, checksums, source/configuration, dependency closure, and clean-environment outer-entry `--help`, `--version`, and doctor (`FFmpeg 8.0.3`). Its separate PTY smoke ran three local fixture merges successfully: the second same-cache merge preserved the reminder cache bytes and `last_checked_unix`, and a fresh-profile JSON TTY run emitted eight valid envelopes without writing an update cache. That smoke had no compatible newer descriptor, so a visible new-version announcement and notification deduplication were not exercised.

The later Windows live smoke updated baseline `6b6906c` to the version-only QA release `2.0.0-alpha.6.updater-test.20261030.2`. It covered stable/pre-release selection and explicit flag precedence, failure with a blocked installation lock, real archive download, staged doctor, `CURRENT` activation, the new outer entry and native runtime, retention of the old executable and user files, and a repeated no-op update. Its profile and runtime environment were isolated; it made no Bilibili request.

The Linux live smoke downloaded that same release but rejected its valid forward library symlinks. After the repair, a temporary SDK consumer used the actual core transaction to install the previously hash-verified official archive, validate the staged CLI in a cleared environment, and switch `CURRENT`. The outer entry reported the new version and FFmpeg 8.0.3; the old payload, bootstrap and user file retained their hashes.
This proves the repaired install path with a real package, not a complete post-repair live CLI update. The new CLI's network attempt stopped at exhausted GitHub quota before installation.

## 7. Wrong versus correct

Wrong: shell copies candidate selection or re-derives the identity from `BUILD_INFO.json`; wrong: accepting a truncated `doctor` report; wrong: writing `CURRENT` directly from a shell.

Correct: one `Identity` from compile-time values, one `check`, one verified archive, one `validate` callback, and one `CURRENT` rename performed by `install_payload`.

## 8. Repair and acceptance evidence

The installation lock now protects a fresh `CURRENT` read and comparison with the selected payload's build metadata. A stale process cannot activate an older or equal-precedence candidate, including a version differing only in SemVer build metadata. Invalid selected metadata fails closed before staging.

`Staged::identity` now describes the candidate after its metadata and executable digest have been checked. The CLI still requires the staged doctor's reported product, target and version to match that candidate.

Ordinary Windows workspace checks no longer require static CRT. Every shipping bootstrap build enables `packaged`; that feature rejects a Windows build without `crt-static`. Packaging still inspects the actual PE imports and refuses non-system DLL dependencies.

The staged doctor runs in a private directory with a cleared environment. Windows system directories come from Win32, not inherited `PATH` or `SystemRoot`. Its regression uses a real DLL available on a developer path: validation must fail until the DLL is installed beside the payload.

Matching-source qualification passed for [A `9b483d3`](https://github.com/SweerItTer/BilibiliAnimeDownloader/actions/runs/41090277429) and [version-only B `dacb1d0`](https://github.com/SweerItTer/BilibiliAnimeDownloader/actions/runs/41090823279): Linux/Windows builds and tests, Windows 2022 package inspection, and Ubuntu 22.04/24.04 package checks. B changes only the CLI version and its lockfile entry.

Actual Linux (WSL2) and native Windows CLI runs used the public static index and tagged GitHub archives to update A to `2.0.0-alpha.6.updater-test.20261031.1`. They verified channel/flag precedence, failure preservation under a held lock, archive installation and staged doctor, `CURRENT` activation, new version/native doctor, unchanged bootstrap/old payload/user file, and repeated no-op updates. Linux A was rebuilt locally with the existing locked source/native/package recipe; Windows A and both B packages came from matching-source CI. No developer loader override or Bilibili request was used. Local Linux execution is not glibc 2.35 qualification; that evidence comes from the independent Ubuntu 22.04 package check.

**Historical Windows failure (follow-up in §9):** the shallower isolated installation completed those checks; the deeper test installation returned `Corruption` before activation after correcting its profile fixture. Its `CURRENT`, old payload, bootstrap and user file remained unchanged. At that point the cause was not located; shallower-path success alone did not establish it. The maintainer deferred Windows self-update qualification on 2026-10-31. Original receipts were retained on that acceptance host under ignored `target/update-checks/static-cutover-20261030/`.

Windows isolation fixtures must create physical `USERPROFILE/AppData/Roaming` and `USERPROFILE/AppData/Local` directories. Setting `APPDATA`/`LOCALAPPDATA` alone did not satisfy `directories::ProjectDirs::from("", "", "bili")`: both A and B doctor failed with `locate private platform directories`; creating that directory tree restored B doctor with unchanged binaries and environment. This fixture error is separate from the unresolved deeper-installation failure.

Additionally, the published `2.0.0-alpha.6` package predates this protocol: it contains no installation marker and no release descriptor, so it cannot update itself. The first compatible installation has to be installed manually.

## 9. Windows process-path repair

Tracks [issue #12](https://github.com/SweerItTer/BilibiliAnimeDownloader/issues/12). The original coalesced error did not identify a cause. Native Windows probes on 2026-11-01 separated successful filesystem lookup from process creation: a Rust `Command` launched the same native EXE and its imported adjacent DLL with ordinary paths of 190 and 244 characters, but failed to spawn at 262, 280, 334 and 406 characters with Win32 error 3. `fs::canonicalize` succeeded at every depth; passing its verbatim path to `Command` ran that same EXE/DLL successfully through 410 characters including the prefix.

The CLI staged doctor and Windows bootstrap now keep that canonical path. The installer still extracts into its private staging tree, checks every archive/inventory/identity condition and runs the real native validator before committing `CURRENT`. No candidate relocation, running-file replacement or helper is needed for this process-path fix. Linux process invocation is unchanged.

Regression coverage:

- `staged_doctor_runs_with_local_dlls_at_multiple_path_depths` compiles a real native EXE/DLL and runs the isolated doctor at short and over-260-character paths, including spaces and Chinese names. The existing missing-DLL control still rejects DLLs available only through the developer's inherited `PATH`.
- `windows_launch_starts_a_deep_unicode_payload_and_forwards_its_exit` starts a real Rust payload through the bootstrap's launch function and checks exit forwarding. A standalone native regression run failed with the old launch and all six bootstrap tests passed with the repair.
- Ignored `update::package_tests::offline_windows_packages_update_at_multiple_depths` requires explicit clean baseline/descriptor/archive fixtures and uses the actual core transaction and CLI validator. It measures ordinary-path spawn outcomes without requiring that every Windows configuration reject them, verifies preservation after a rejection following the real doctor, activates at several depths, runs the new outer entry's version/native doctor, and rejects a stale retry. `BUILDING.md` gives the fixture variables and command.

Actual native Windows acceptance on 2026-11-01 used Windows 11 build 26200, Rust 1.98.1, VS 2022 MSVC 14.44 and locally source-built pinned FFmpeg 8.0.3. The generated baseline was `2.0.0-alpha.6`; the version-only controlled candidate was `2.0.0-alpha.6.windows-test.20261101.1`. Package inspection passed source, inventory, dependency-license, native DLL and isolated doctor checks.

| Installation-root UTF-16 units | Staged EXE UTF-16 units | Ordinary-path process control | Repaired transaction |
| --- | --- | --- | --- |
| 37 | 175 | exit 0 | passed |
| 180 | 318 | spawn error 3 | passed |
| 312, with spaces/Chinese names | 450 | spawn error 3 | passed |

Every case ran the real candidate doctor before an injected rejection, preserved all 418 original/user files, then activated successfully and ran the new outer entry's version/native doctor. A repeated candidate was rejected before validation. The deepest outer entry was invoked through an extended absolute path; this does not qualify every external shell's handling of an ordinary absolute path longer than 260 characters.

The source checks passed formatting, targeted all-target Check/Clippy, 190 core/CLI/bootstrap behavioral tests and 44 Python tests. The real-package test passed separately. Safe receipts and exact archive hashes stay under ignored `target/update-checks/windows-20261101/`; generated QA versions are not committed or published. This proves offline Windows installation with real source-built packages, not a new public release download or a new Linux runtime acceptance. No Bilibili request or remembered credential was used.
