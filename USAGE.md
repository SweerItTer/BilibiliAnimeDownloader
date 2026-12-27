# BiliDL user guide

[简体中文](USAGE.zh-CN.md) · [Full CLI reference](CLI.md)

## Getting started

The published [v2.0.0-alpha.6](https://github.com/SweerItTer/BilibiliAnimeDownloader/releases/tag/v2.0.0-alpha.6) is a Linux x86_64 CLI package. It does not include the Windows GUI or the update command. This guide describes the Windows GUI in the current source. To try a local build, follow the [native build and packaging guide](gui/README.md). Extract the complete Windows GUI ZIP to a writable folder and run `bili.exe` from there. Keep `CURRENT` and `versions/` with it.

Local package and offline interaction checks do not qualify live Bilibili search or browsing, QR sign-in, account-specific quality or media downloads end to end. Installing a GUI update from a published release has not been verified either.

## Find and add downloads

1. In Discover, search by keyword or paste a video or episode link. Choose Video, Bangumi or Film. Video keyword results have sorting and channel filters; section browsing has its own filters, such as genre. Search does not start a download.
2. Open a cover to see details and choose episodes or parts. A single video or direct episode link has one download action. To configure several results together, turn on bulk selection. While results or details load, the app shows elapsed time and lets you cancel.
3. In Download Configuration, choose the account or anonymous access before checking qualities. The menu shows the qualities actually available for each selected part with that account, and starts with the highest available choice. If an item cannot provide a quality you explicitly selected, choose a supported one or uncheck that part. The app does not silently substitute a lower tier. A quality label is not a file dimension: a widescreen 1080P source can be 1920 × 804, and saving it does not upscale it or add black bars.
4. Set the output folder for this batch, or also choose **Set as default** for future downloads. The batch shares one speed limit (`0` means unlimited); changing it here does not change the default in Settings. Choose **Start download** to add the checked parts to the queue. Any parts that could not be added remain selected so you can try again.

## Accounts and verification

Open Accounts from the button at the bottom of the sidebar. It shows **Guest** (访客) or your account name. Choose session-only sign-in or **Keep me signed in** (保持登录状态) before getting a QR code. Scan the code in the Bilibili mobile app and confirm there. By default the credentials stay in memory and are cleared when BiliDL closes. Remembering a login uses the system credential store. Switching accounts applies to future tasks; a stopped task that offers credential replacement can be changed on its own.

Download only what you have permission to save. Signing in does not bypass membership, purchase, region, age, other access restrictions, or DRM. If Bilibili requires third-party verification, BiliDL stops the affected operation and keeps the draft or stopped task. It does not automatically retry the challenge or open a browser. Ordinary QR sign-in is separate from that challenge.

## Follow tasks and check saved files

Open **Downloads** (下载) in the sidebar for **In Progress**, **Failed**, and **Completed**. You can filter by content type and sort by when items were added. Seasons and multipart videos are grouped in their original order. The phase tells you whether a task is queued, transferring, remuxing, verifying, or saving. The transfer counter shows downloaded bytes and the actual total when known. If the total is unknown, it shows the byte count without a percentage. A transfer at 100% is not necessarily saved yet.

Use **Pause** and **Resume** in **In Progress**. Interrupted tasks remain there for manual continuation. On resume, the counter includes all retained video and audio bytes that can safely be reused. It may drop if data must be discarded. A failed task shows its error and the applicable retry, attachment, or account action.

For a completed item, use **Open file location** to find it in Windows Explorer. **Media Information** shows the saved file's actual dimensions and other available details. It recomputes SHA-256 and checks file size against the download record. A missing file cannot be verified; a changed file does not pass the check.

When deleting, **Remove record only** keeps files. **Also recycle task files** sends only verified files belonging to the task to the Windows Recycle Bin. Modified or unrelated files stay in place. Recover recycled files from the system Recycle Bin.

## Window, keyboard, and appearance

Use the title bar to move the window, and its controls to minimize, maximize/restore, or close it. Confirming close pauses downloads and saves resumable state. `Tab` and `Shift+Tab` move between controls. With the window active, press `H` to return to Discover without clearing results or drafts, `U` to open Accounts, or `/` to focus Discover search. These three shortcuts are inactive in text fields and while a dialog or native picker is open.

In Settings, choose Light, Dark, or System independently of the accent color. For a background image, opacity controls how much of the image you see, and brightness controls how bright it is. Crop and blur are separate controls.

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
