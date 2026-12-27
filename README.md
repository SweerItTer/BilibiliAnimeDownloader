# Bilibili Anime Downloader

English | [简体中文](README.zh-CN.md)

BiliDL searches and downloads Bilibili videos. The native desktop app uses GPUI, the headless Rust CLI runs as `bili`, and both use the reusable `bili_core` library.

For everyday use, start with the [usage guide](USAGE.md). See the [full CLI reference](CLI.md) for all commands and flags.

## Download and install

Check [Releases](https://github.com/SweerItTer/BilibiliAnimeDownloader/releases) for downloads. The `v2.0.0-alpha.7` prerelease is planned to ship two application packages: a Windows x64 native GUI ZIP and a Linux x64 CLI archive.

When your package is available, check it against the release's `SHA256SUMS`. Extract the entire archive to a writable directory and keep its directory layout intact.

- **Windows x64 GUI:** Open `bili.exe` from the extracted ZIP. Keep `CURRENT` and `versions/` alongside it.
- **Linux x64 CLI:** Run `./bin/bili --help` from the extracted package directory.

If you installed the Linux-only [v2.0.0-alpha.6](https://github.com/SweerItTer/BilibiliAnimeDownloader/releases/tag/v2.0.0-alpha.6), manually extract the new package into a separate directory. Alpha 6 cannot update to the new layout in place.

## Build from source

Run the commands below from the repository root. Use `rustup` with the Rust version pinned in `rust-toolchain.toml` and Python 3.11.9 or later. The build script compiles the pinned FFmpeg 8.0.3 shared libraries; installing an `ffmpeg` command is not a substitute. See [BUILDING.md](BUILDING.md) for the full prerequisites and packaging instructions.

**Linux x86_64 CLI:** Install a C compiler, `make`, NASM, `pkg-config`, and Clang/libclang.

```sh
export FFMPEG_DIR="$PWD/target/native/x86_64-unknown-linux-gnu"
python3 scripts/build_ffmpeg.py --target x86_64-unknown-linux-gnu
cargo build -p core-cli --release --locked --target x86_64-unknown-linux-gnu
LD_LIBRARY_PATH="$FFMPEG_DIR/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
  ./target/x86_64-unknown-linux-gnu/release/bili --help
```

**Windows x86_64 GUI and CLI:** Use a Visual Studio 2022 x64 Developer PowerShell with MSVC and the Windows SDK. Install Clang/libclang and put MSYS2 Bash, `make`, NASM, and `diffutils` on `PATH` after the MSVC tools. The GUI needs the SDK's x64 `fxc.exe`. If it is not on `PATH`, set `GPUI_FXC_PATH` to its full path. For localized Visual Studio installs, see [BUILDING.md](BUILDING.md#windows-x86_64).

```powershell
rustup target add x86_64-pc-windows-msvc
$env:FFMPEG_DIR = "$PWD\target\native\x86_64-pc-windows-msvc"
python scripts/build_ffmpeg.py --target x86_64-pc-windows-msvc
cargo build -p core-cli -p gui --release --locked --target x86_64-pc-windows-msvc
$env:Path = "$env:FFMPEG_DIR\bin;$env:Path"
.\target\x86_64-pc-windows-msvc\release\bili.exe --help
```

For a distributable desktop ZIP, see the [GUI packaging instructions](gui/README.md#native-windows-build-and-packaging).

## Use BiliDL with Codex CLI or Claude Code

Install the assistant you want to use. These commands come from the [OpenAI Codex CLI guide](https://learn.chatgpt.com/docs/codex/cli) and the [Anthropic Claude Code quickstart](https://code.claude.com/docs/en/quickstart).

On Linux:

```sh
curl -fsSL https://chatgpt.com/codex/install.sh | sh
curl -fsSL https://claude.ai/install.sh | bash
```

In Windows PowerShell:

```powershell
powershell -ExecutionPolicy ByPass -c "irm https://chatgpt.com/codex/install.ps1 | iex"
irm https://claude.ai/install.ps1 | iex
```

Open a new terminal, start `codex` or `claude`, and follow its sign-in prompts. Give the assistant the path to the **CLI** package entry and let it run the command in the terminal. For example, ask it to run the following anonymous search, summarize the results, and stop without downloading:

```sh
./bin/bili search "KEYWORD" --type video --json --auth anonymous
```

Replace `KEYWORD` with your search term. In Windows PowerShell, use `.\bili.exe` from the CLI package instead. With `--json`, parse stdout one JSON record per line; keep stderr separate and check the process exit code before treating the request as successful.

### MCP

BiliDL has no built-in MCP endpoint. Do not use `mcp add` to register the `bili` executable; run it directly in the terminal. OMP and noVNC are external tools for testing the desktop UI, not part of BiliDL.

Never put Bilibili cookies, tokens, or other download credentials in assistant prompts. Only download content you are authorized to save. If Bilibili asks for additional verification, stop.

BiliDL uses the [MIT License with Commons Clause](LICENSE). FFmpeg and other dependencies have separate terms in the package notices.

## Community

See [Contributing](CONTRIBUTING.md) to report bugs, suggest features, or contribute changes. Please read the [Code of Conduct](CODE_OF_CONDUCT.md), [Security Policy](SECURITY.md), and [Accessibility statement](ACCESSIBILITY.md).
