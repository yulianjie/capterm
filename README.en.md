# CapTerm

[简体中文](README.md) · **English**

CapTerm is a native SSH workbench built with Rust and [GPUI Kit](https://github.com/longbridge/gpui-kit). Use the terminal, browse SFTP files, edit remote text, and monitor the host in one window. Run your default shell on macOS and Linux or open PowerShell, Command Prompt, and WSL on Windows in the same tab bar.

[Download CapTerm](https://github.com/yulianjie/capterm/releases/latest) · [Quick start](#quick-start) · [Build and release](#build-and-release)

![CapTerm in dark mode with SFTP files on the left, an SSH terminal in the center, and sessions and host monitoring on the right](docs/screenshots/ssh-workbench.jpg)

## Features

- **Bot workspace.** Coordinate local and SSH assistants in one conversation. Bind each assistant to its own directory, CLI and model. Follow assignments in the shared task table, call graph, or an individual assistant’s transcript.
- **SSH, Telnet, and sessions.** Save, group, and search sessions, choose a distinct icon for each one, and drag tabs to reorder them. CapTerm restores the tab order on startup. SSH supports jump hosts, connection tests, network proxies, and TCP forwarding. Telnet sessions have their own terminals.
- **VNC and RDP.** VNC displays the remote desktop in a CapTerm tab with keyboard and mouse control. It supports no authentication and classic VNC passwords. Classic VNC traffic is unencrypted. Use a trusted network, VPN, or SSH local forward. RDP opens in an external client for login. Windows uses Remote Desktop Connection, macOS uses Windows App with `rdp://` support, and Linux uses Remmina with its RDP plugin.
- **Interface text size.** Change the interface text size immediately in Settings → Appearance → Interface Text Size. Terminal text size has its own setting under Terminal.
- **OpenSSH configuration.** Preview the import, then link the configuration file for future sync or copy its hosts as local sessions. The preview flags skipped entries and unsupported options. Export local sessions as OpenSSH configuration snippets.
- **Terminal and send bar.** Scrollback includes logical line numbers, timestamps, and command blocks. Search by text or regular expression. The send bar suggests completions from session history and common commands. Press Tab or click to accept a suggestion. The send bar also supports line-by-line execution, whole-draft paste, and reusable snippets. Background terminal alerts can appear in both CapTerm and the system notification center.
- **Scrollback limit.** Each terminal tab keeps 10,000 history rows by default. Adjust the limit under Settings → Terminal → Scrollback History. The change applies to newly opened tabs. Rows beyond the limit are discarded and cannot be searched or exported.
- **SFTP and text editing.** Drag files into the SFTP pane to upload. Open, resize, or close the transfer panel from the status bar and panel controls. Drag editor tabs to reorder them. The editor highlights shell configuration such as `.bashrc` and offers manual refresh and read-only log following for local and SFTP files. Log following scrolls to the end and shows up to the last 500 lines from a 256 KiB read. Overwriting a remote file from the editor requires the server's OpenSSH `posix-rename@openssh.com` extension.
- **Local files.** Browse Windows files from PowerShell and Command Prompt tabs, and Linux files from the WSL distribution, in the left file pane. The pane can follow the terminal directory, and Linux text files in WSL open in a read-only preview.
- **Host monitoring and layout.** View CPU, memory, disk, network, load, and process data through the current SSH connection without installing a collector on the server. Available metrics vary by remote operating system. The workbench has dark and light themes, collapsible sidebars that remember resized widths, and a focus mode.

![CapTerm's light-theme remote editor with SFTP files on the left and process monitoring on the right](docs/screenshots/remote-editor.jpg)

The screenshots show CapTerm's Chinese interface running against an isolated local SSH demo host with sample terminal output, remote files, and metrics. See the [design notes and interactive prototype](design/README.md) for more scenarios. Customize SSH and WSL terminal text highlighting with the [Linux highlight rules](docs/linux-highlights.md).

## Download

Choose the package for your operating system and architecture on [GitHub Releases](https://github.com/yulianjie/capterm/releases/latest).

| System | File and installation |
| --- | --- |
| Windows x64 | Run `*-setup.exe`, or extract `*-portable.zip` and run `capterm.exe`. |
| macOS 15 or later | Choose `*-macos-arm64.dmg` for Apple Silicon or `*-macos-x86_64.dmg` for Intel. Open the disk image and drag CapTerm into Applications. |
| Ubuntu 24.04 | Choose `*-linux-amd64.deb` for x86-64 or `*-linux-arm64.deb` for ARM64. Install with `sudo apt install ./<filename>.deb`. CapTerm needs a desktop session with Vulkan support. |

Windows checksums are in `SHA256SUMS.txt`. macOS and Linux checksums are in `SHA256SUMS-unix.txt`. Use `Get-FileHash -Algorithm SHA256`, `shasum -a 256`, or `sha256sum` to verify downloads.

The macOS app uses an ad hoc signature and has no Apple notarization. On first launch, macOS may require Open Anyway under System Settings → Privacy & Security. Local PowerShell, Command Prompt, WSL, and dragging SFTP downloads out of the window are Windows features.

## Quick start

1. Press `Ctrl+Shift+P` to open the command palette. Enter `user@host[:port]` for SSH, `telnet://host[:port]` for Telnet, `vnc://host[:port]` for VNC, or `rdp://host[:port]` for RDP. VNC defaults to port 5900, and RDP defaults to port 3389. Use New Session on the right to save a connection. In Settings → SSH & Sessions, choose how a click opens a saved session that runs in a CapTerm tab.
2. On the first SSH connection, verify the host key fingerprint and choose whether to trust it for this connection or save it in CapTerm's own `known_hosts` file. To replace a saved key, enter the corresponding hostname.
3. Run commands in the terminal or open a remote text file from the SFTP pane on the left. After SSH disconnects, press `Enter` in the terminal or click the reconnect prompt to reconnect in the current tab. Press `Ctrl+Shift+F` to search terminal output and `Ctrl+Shift+Enter` to toggle focus mode.
4. Open a `.md` or `.markdown` file from the local or SFTP file pane and click **Markdown 预览** in the editor toolbar. The preview includes unsaved edits and shows up to the first 1 MiB. Click **返回源码** to resume editing.

Password authentication is available for the target host. Jump hosts use a private key or SSH agent. Load encrypted private keys into your local SSH agent.

### Work with local and remote assistants

Bot conversations render Markdown headings, lists, tables and code blocks. Use the copy button beside a reply to copy its Markdown source. Both chat and file previews show placeholders for images and open web links in your browser when clicked.

Use **主对话 CLI** in the conversation header to choose the coordinator environment and CLI. Keep automatic discovery or pin Codex, Claude Code, OpenCode, Pi or DeepSeek Harness. Each conversation remembers its choice, and new conversations inherit the last selection. You can specify an executable outside the environment’s PATH.

On Windows, installed WSL distributions appear in the coordinator menu and in the assistant location picker. A WSL assistant browses Linux directories and queries and runs the CLI inside that distribution using its own account and configuration.

1. Install and sign in to a supported CLI on your computer. CapTerm looks for Codex CLI, Claude Code, OpenCode 1.x or 2.x, Pi, and DeepSeek Harness in that order. Switch to Bot to chat with the local assistant.
2. Choose New Assistant (新建助手). Select this computer or an SSH host, name the assistant and choose its CLI. Open a project in the directory browser and confirm the folder. Leave the description blank to generate one from the folder’s `agent.md`.
3. Use Choose Model (选择模型) to query the CLI on that machine, or keep its default. A model specified in a message takes precedence over the assistant default, for example `@Proofreader use model lab/reviewer to check the release notes`.
4. Describe work in the main conversation or address an assistant with `@`. An assistant can report progress and delegate follow-up work to a registered peer, who receives the shared task board. Expand the task table for global task IDs and statuses, or the call graph for parent and child assignments. Open a node or an assistant’s history to inspect requests, replies and diagnostics.

Local Codex uses its configured provider and model. If OpenAI explicitly rejects that model, the local assistant retries once with the same account's default model and labels the result in the timeline. Local DeepSeek Harness needs a working version with a global tool guard and authentication through `DEEPSEEK_API_KEY`.

The remote SSH login shell must support POSIX syntax. Remote assistants use the credentials and permissions configured for each CLI on its host. A custom executable reads a task from stdin, writes its reply to stdout, and can read the requested model from `CAPTERM_BOT_MODEL`. Supply an absolute path if the noninteractive SSH session cannot find the executable. [Design and implementation notes](docs/design/bot-mode.md)

On macOS and Linux, choose Local Terminal (本地终端) from the tab bar's plus menu or the command palette to open your default shell in CapTerm.

## Build and release

Building on Windows x64 requires Rust 1.95 or later with the MSVC toolchain, Visual Studio C++ Build Tools, and the Windows SDK.
Building on macOS requires Rust 1.98 or later and the Xcode toolchain.

```powershell
cargo run --locked
cargo test --locked
```

Local packaging requires Inno Setup 6.3 or later in the 6.x series and PowerShell 7. Set `-Version` to the version in `Cargo.toml`. Packages are written to `dist/`.

```powershell
cargo build --release --locked
./scripts/package-windows.ps1 -Version 0.1.0 -Executable target/release/capterm.exe
```

The [Windows build workflow](https://github.com/yulianjie/capterm/actions/workflows/windows.yml) verifies the Windows build on pushes to `main`, pull requests targeting `main`, and manual dispatch. To release, update the version in `Cargo.toml` and `Cargo.lock`, push the commit to `main`, and push the matching `vX.Y.Z` tag. The [Desktop release workflow](https://github.com/yulianjie/capterm/actions/workflows/release.yml) checks the version and publishes packages and checksums after the Windows, macOS, and Linux builds pass. You can also dispatch it from `main` to add macOS and Linux packages to an existing release using its tag.

```powershell
git tag -a v0.1.0 -m "CapTerm v0.1.0"
git push origin v0.1.0
```

## License

CapTerm uses the [Apache License 2.0](LICENSE). The bundled [Microsoft ConPTY and OpenConsole](assets/windows/conpty/LICENSE) use the MIT license. [Maple Mono NF CN](assets/fonts/MapleMono-OFL.txt) and [Noto Sans SC](assets/fonts/NotoSansSC-OFL.txt) use the SIL Open Font License 1.1. See the [Lucide and Feather notices](assets/licenses/Lucide-Feather.txt) for icon licensing.
