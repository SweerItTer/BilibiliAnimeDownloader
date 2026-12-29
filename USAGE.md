# BiliDL user guide

[简体中文](USAGE.zh-CN.md) · [Full CLI reference](CLI.md)

## Getting started

Download the Windows x64 GUI ZIP from [Releases](https://github.com/SweerItTer/BilibiliAnimeDownloader/releases). Extract the entire ZIP to a writable folder and run `bili.exe` inside it. Keep `CURRENT` and `versions/` with it. For a local build, follow the [native build and packaging guide](gui/README.md).

Settings, download history, unfinished downloads, and update data live in `data/` next to the launcher. On first launch, the app imports settings and history that do not yet have a local copy. It does not move finished files or import login credentials. Keep `data/` when updating; history continues to use the original absolute file paths.

Local package and offline interaction checks do not qualify live Bilibili search or browsing, QR sign-in, account-specific quality or media downloads end to end. Installing a GUI update from a published release has not been verified either.

## Start a download

1. Paste a Bilibili link or enter an ID in the field at the top left, or choose **+ New** (新建) at the top right.
2. Select the episodes or parts and a quality available to the selected account. The app does not silently substitute a lower quality.
3. Open **Advanced** (高级配置) to change the speed limit, per-task connections or destination, or configure subtitles and danmaku. A category's default folder is saved only after at least one task is accepted.
4. Choose **Download** (下载). Accepted tasks start when a slot is free; the rest queue. If admission fails, the dialog distinguishes media preparation from task creation errors.

Set the default folder in **Settings → Downloads**. It applies to new tasks and persists across restarts. Without a selection, new downloads go to `data/downloads/`. A folder selected in the New dialog normally applies only to that download.

## Accounts and verification

Open the account menu at the top right to sign in, switch accounts, sign out, or open Settings. Choose session-only sign-in or **Keep me signed in** (保持登录状态) before getting a QR code. Scan it in the Bilibili app and confirm there. Session-only credentials stay in memory; remembered credentials use the system credential store. Switching accounts applies to future tasks; a stopped task that offers credential replacement can be changed on its own.

Download only what you have permission to save. Signing in does not bypass membership, purchase, region, age, other access restrictions, or DRM. If Bilibili requires third-party verification, BiliDL stops the affected operation and keeps the draft or stopped task. It does not automatically retry the challenge or open a browser. Ordinary QR sign-in is separate from that challenge.

## Follow tasks and check saved files

The main queue shows **All** tasks by default. Filter by status or content type. Start, pause, cancel, and delete actions are above the task list. Seasons and multipart videos are grouped in their original order. The progress column omits the transfer percentage if the total is unknown. A transfer at 100% is not necessarily saved yet.

Use **Pause** and **Resume** in **In Progress**. Interrupted tasks remain there for manual continuation. On resume, the counter includes all retained video and audio bytes that can safely be reused. It may drop if data must be discarded. A failed task shows its error and the applicable retry, attachment, or account action.

Click a task to open **Overview**, **Files**, and **Source**. In **Files**, open the recorded location of the video or an attachment. **Media Information** checks the saved file's actual dimensions, size, and SHA-256. A missing or changed file does not pass verification.

When deleting, **Remove record only** keeps files. **Also recycle task files** sends only verified files belonging to the task to the Windows Recycle Bin. Modified or unrelated files stay in place. Recover recycled files from the system Recycle Bin.

## Window, keyboard, and appearance

Use the title bar to move the window. Closing asks for confirmation only when queued or active work would be paused. `Tab` and `Shift+Tab` move between controls. Press `U` to open Accounts when no text field or dialog has focus.

Use sliders for background transparency, brightness, blur, and UI scaling. The background is strongest at **0% transparency** and hidden at **100%**. Drag a crop corner to resize it or drag inside the crop to move it, then choose **Apply crop**.

## Updates

In Settings, open **About and Updates** and select **Check for updates**. Stable is the default channel; Beta also checks prereleases. Automatic checks are on by default, and automatic installation is opt-in on supported packages. Development executables can check but cannot install updates. If your older GUI installation lacks `CURRENT` and `versions/`, install the new package manually the first time. The updater needs a published GUI package for your platform; a CLI release cannot update the GUI.

After a verified update installs, the open window and existing jobs keep running on the old version. Restart BiliDL to use the new version. The previous version and your files remain in place.

## CLI quick start

Run these from the extracted Linux CLI package. Replace `KEYWORD` and `VIDEO_ID` with a keyword and a result's ID. Anonymous access does not load a saved account.

```sh
./bin/bili search "KEYWORD" --type video --auth anonymous
./bin/bili download VIDEO_ID --parts 1 --auth anonymous
```

See the [CLI reference](CLI.md) or [中文命令行参考](CLI.zh-CN.md) for the full command and option reference.
