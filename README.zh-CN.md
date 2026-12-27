# Bilibili Anime Downloader

[English](README.md) | 简体中文

BiliDL 用于搜索和下载 Bilibili 视频。原生桌面应用使用 GPUI；Rust 命令行工具 `bili` 无需图形界面。两者共用可复用的 `bili_core` 库。

日常操作请看[使用手册](USAGE.zh-CN.md)；所有命令和参数见[完整 CLI 参考](CLI.zh-CN.md)。

## 下载与安装

**已发布：** [v2.0.0-alpha.6](https://github.com/SweerItTer/BilibiliAnimeDownloader/releases/tag/v2.0.0-alpha.6) 是 Linux x86_64 命令行预发布版。该版本没有 Windows 或桌面 GUI 发布包。

**当前源码：** 此分支包含原生桌面应用，可构建 Windows x86_64 GUI 和 CLI。Windows GUI ZIP 和下载进度改进已在本地验证，尚未发布。

- **Linux CLI：** 从 [Releases](https://github.com/SweerItTer/BilibiliAnimeDownloader/releases) 下载压缩包并核对校验值。完整解压，不拆分目录，在解压目录运行 `./bin/bili --help`。
- **Windows GUI 或 CLI：** 如果 Releases 或可信构建提供了对应的 ZIP，先核对校验值，再完整解压到可写目录。保留根目录的 `bili.exe`、`CURRENT` 和 `versions/`。打开 GUI 包的 `bili.exe` 即可启动；使用 CLI 时，在 CLI 包根目录打开 PowerShell，运行 `.\bili.exe --help`。

## 从源码构建

在仓库根目录运行以下命令。用 `rustup` 安装 `rust-toolchain.toml` 固定的 Rust 版本，并准备 Python 3.11.9 或更高版本。脚本会构建固定版本 FFmpeg 8.0.3 的共享库，单独安装 `ffmpeg` 命令不能替代这一步。完整依赖与打包说明见 [BUILDING.md](BUILDING.md)。

**Linux x86_64 CLI：** 安装 C 编译器、`make`、NASM、`pkg-config` 和 Clang/libclang。

```sh
export FFMPEG_DIR="$PWD/target/native/x86_64-unknown-linux-gnu"
python3 scripts/build_ffmpeg.py --target x86_64-unknown-linux-gnu
cargo build -p core-cli --release --locked --target x86_64-unknown-linux-gnu
LD_LIBRARY_PATH="$FFMPEG_DIR/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
  ./target/x86_64-unknown-linux-gnu/release/bili --help
```

**Windows x86_64 GUI 和 CLI：** 使用装有 MSVC 和 Windows SDK 的 Visual Studio 2022 x64 Developer PowerShell。安装 Clang/libclang，并在 `PATH` 中把 MSYS2 的 Bash、`make`、NASM 和 `diffutils` 放在 MSVC 工具之后。GUI 需要 SDK 的 x64 `fxc.exe`；若不在 `PATH` 中，把 `GPUI_FXC_PATH` 设为它的完整路径。非英文 Visual Studio 的额外设置见 [BUILDING.md](BUILDING.md#windows-x86_64)。

```powershell
rustup target add x86_64-pc-windows-msvc
$env:FFMPEG_DIR = "$PWD\target\native\x86_64-pc-windows-msvc"
python scripts/build_ffmpeg.py --target x86_64-pc-windows-msvc
cargo build -p core-cli -p gui --release --locked --target x86_64-pc-windows-msvc
$env:Path = "$env:FFMPEG_DIR\bin;$env:Path"
.\target\x86_64-pc-windows-msvc\release\bili.exe --help
```

需要生成可分发的桌面版 ZIP 时，参阅 [GUI 打包说明](gui/README.md#native-windows-build-and-packaging)。

## 配合 Codex CLI 或 Claude Code 使用

按需选择一个助手安装。以下命令来自 [OpenAI 的 Codex CLI 指南](https://learn.chatgpt.com/docs/codex/cli)和 [Anthropic 的 Claude Code 快速入门](https://code.claude.com/docs/en/quickstart)。

Linux：

```sh
curl -fsSL https://chatgpt.com/codex/install.sh | sh
curl -fsSL https://claude.ai/install.sh | bash
```

Windows PowerShell：

```powershell
powershell -ExecutionPolicy ByPass -c "irm https://chatgpt.com/codex/install.ps1 | iex"
irm https://claude.ai/install.ps1 | iex
```

打开新终端，运行 `codex` 或 `claude`，按提示登录。把 **CLI** 的启动路径告诉助手，让它直接在终端执行。比如请它运行下面的匿名搜索，汇总结果后停止，不要下载：

```sh
./bin/bili search "KEYWORD" --type video --json --auth anonymous
```

将 `KEYWORD` 换成实际搜索词。在 Windows PowerShell 中，改用 CLI 包里的 `.\bili.exe`。使用 `--json` 时，按行解析标准输出，每行是一条 JSON 记录；单独处理标准错误，并检查进程退出码后再判断是否成功。

### MCP

BiliDL 没有内置 MCP 端点。不要用 `mcp add` 把 `bili` 注册成服务，直接在终端运行即可。OMP 和 noVNC 是测试桌面界面的外部工具，不属于 BiliDL。

不要在助手提示词中填写 Bilibili Cookie、令牌或其他下载凭据。只下载你有权保存的内容。如果 Bilibili 要求额外验证，请停止。

BiliDL 采用[附加 Commons Clause 的 MIT 许可证](LICENSE)。FFmpeg 和其他依赖的条款见软件包内的声明。

## 社区

请参阅[贡献指南](CONTRIBUTING.md)来报告问题、提出功能建议或贡献代码，并阅读[行为准则](CODE_OF_CONDUCT.md)、[安全政策](SECURITY.md)和[无障碍说明](ACCESSIBILITY.md)。
