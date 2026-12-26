# CapTerm

[简体中文](README.md) · **English**

CapTerm brings coding assistants and SSH sessions into one native desktop app. In the Bot workspace, a lead assistant breaks down your request, assigns tasks to assistants running locally, in WSL on Windows, or on SSH hosts, and combines their results. You can follow the conversation, open a terminal, edit files over SFTP, and monitor the hosts from the same window.

[Bot collaboration](#bot-collaboration) · [Draft release notes with two assistants](#bot-quick-start) · [Download](#download) · [Terminal and remote connections](#terminal-and-remote-connections)

![CapTerm's Bot workspace with pending questions and conversations on the left, a release discussion in the center, and a graph of assistant tasks and dependencies on the right](docs/screenshots/bot-collaboration.png)

In this Windows screenshot with demo data, the image build (`#22`) is complete and deployment (`#23`) is waiting for the database migration (`#21`). Open **Waiting for you (等待你)** on the left and choose how to run the migration so the database assistant can continue.

## Bot collaboration

- **Split work across assistants.** Each assistant has its own execution environment, launch directory, task target, CLI, and default model. The lead assistant plans and summarizes. Assistants can hand off a defined next step directly. CapTerm checks working directories and dependencies before launching tasks. Independent tasks can run in parallel.
- **Choose where an assistant is available.** Right-click the assistant in the target project and select **Edit Assistant (编辑助手)**. Under **Visibility (可见范围)**, keep the global default or select **Project only (项目可见)**. Other projects retain their history.
- **Follow assignments and handoffs.** Each task has a short ID within the conversation. Assistants can pass outputs, evidence, and open items to the next assignee. The call graph on the right uses solid lines for assignments and dashed lines for dependencies. Select a task to see its request, reply, and CLI logs.
- **Step in when an assistant needs you.** **Waiting for you (等待你)** gathers open questions across conversations. Choose an answer or add details as prompted so the assistant can continue in the original CLI session. To work in the terminal yourself, open the working directory from the task details or choose **Take over in terminal (在终端中接管)** when the task has a resumable native CLI session.

## Bot quick start

**Ask the built-in CapTerm assistant (`CapTerm助手`).** The first time you open the Bot workspace, CapTerm adds a local assistant with the [`capterm-bots` skill](.agents/skills/capterm-bots/SKILL.md) and a three-person example. It uses your local Codex CLI and its configured model by default. Sign in to Codex, then select `CapTerm助手` in the sidebar and ask it to draft a project `BOTS.md` and a `BOT.md` for each team member. For SSH handoffs, add both assistants to the same project conversation. See the [local and SSH walkthrough (Chinese)](docs/bots-md.md#本机与-ssh-助手试跑).

### Draft release notes with two assistants

1. **Set up a CLI.** Install and sign in to Codex CLI, Claude Code, OpenCode 1.x or 2.x, Pi, or DeepSeek Harness on your computer. Confirm it works in your terminal. The lead assistant and both members can share the same CLI for this walkthrough.
2. **Register two assistants.** Switch to **Bot** at the top of the window. Open the **New (新建…)** dropdown on the left and choose **New Assistant (新建助手…)**. Create `ChangeReview` and `TestCheck` with the local environment, **Project root (项目根目录)** as the task target, and the same CLI. In **Description (简介)**, give `ChangeReview` the description “Review Git changes and summarize user-visible changes” and `TestCheck` the description “Find the repository's test commands and list the checks to run before release.” The lead assistant uses these descriptions to assign work. Leave the model blank to use the CLI's configuration.
3. **Add a project and send the request.** Add the local Git repository folder as a project from the Bot sidebar. Create a collaboration conversation in the project, select both members, and choose the authenticated lead assistant CLI. Then send the following message.

   > Have ChangeReview ask me who the release notes are for (Users or Maintainers), then summarize the last five commits for that audience. In parallel, have TestCheck read the docs and test configuration and list the checks to run before release. Combine their findings into a release notes draft. Keep the review read-only.

4. **Answer the question and read the draft.** When `ChangeReview` asks about the audience, choose “Users” in **Waiting for you (等待你)**. Follow both assistants in the **Tasks (任务)** panel on the right. If the sidebar is collapsed, open it with **Task Board (任务板)** in the conversation header. Once both tasks finish, read the lead assistant's draft in the same conversation.

To assign a task directly, send `@TestCheck List the test commands to run before release` in the collaboration conversation. Use `@全体` to send the same request to every member assistant. Select an assistant in the left sidebar to open a direct conversation, assign it work, or see its tasks from other conversations.

### Set up a Bot team with the Codex skill

Open a Codex session at the root of the CapTerm source repository to use [`$capterm-bots`](.agents/skills/capterm-bots/SKILL.md). To use it in another project, copy the entire [`capterm-bots` folder](.agents/skills/capterm-bots) into that project's `.agents/skills/` directory, then open Codex in that project. Send this prompt to Codex, adjusting the assistant names as needed.

```text
$capterm-bots Design a team for this project with three assistants named Dev, QA, and Reviewer.
Give me the registration settings for each assistant. Draft BOTS.md for the project root
and a BOT.md for each assistant's own directory.
Have Dev inspect the implementation and QA check test coverage independently.
Reviewer should wait for both results. Give me a read-only prompt to try in CapTerm.
```

In CapTerm, register or reuse the assistants, save the rule files, and add all three members to a project conversation. Send the generated prompt without `@` mentions so the lead assistant can assign work using the project rules. On the **Task Board (任务板)**, check that Reviewer starts only after both earlier tasks succeed. The [three-assistant example (Chinese)](.agents/skills/capterm-bots/references/team-example.md) includes complete rule files and prompts to try.

### Project rules, assistant skills, and task directories

**Set up each assistant.** Select the assistant’s own folder (助手目录) and place its [BOT.md](docs/examples/BOT.md) there. The CLI always starts in the assistant’s folder so it can load its skills. Each assignment specifies the target project or subdirectory separately.

**Save project rules.** Create `BOTS.md` in the folder selected under **Add Project (添加项目…)**. Describe who handles each task, which tasks can run in parallel, and how to combine the results. The lead assistant reads the file before each scheduling decision. Its delegation rules take precedence over conflicting conversation defaults. See the [writing guide (Chinese)](docs/bots-md.md) and [sample BOTS.md](docs/examples/BOTS.md). Replace the sample names with your conversation’s member names.

For example, a reviewer can start Codex in `/home/dev/bots/reviewer` and work on `/srv/shop/api`. CapTerm reads `/srv/shop/BOTS.md` for the project and `/home/dev/bots/reviewer/BOT.md` for the reviewer. The CLI keeps its startup directory for skill discovery. **Open directory** opens the task files. **Take over in terminal** resumes a compatible native session in its original startup directory.

On the same host, the task specifies the target path. Across environments, CapTerm includes the target machine and mapped path. The CLI's existing file permissions still apply.

**Execute project work and coordinate.** The built-in `CapTerm助手` defaults to the project root, so it can edit project files, receive remote project rules, delegate work, and summarize results. Switch it to **Coordination only (仅协调)** in the assistant editor when a text-only coordinator is desired.

**Share selected folders.** Under **Conversation Settings → 跨助手只读授权**, specify which assistant can read which folder. Local and SSH assistants can use `list_directory` and `read_file` in either direction over the existing SSH connection. Each direction needs its own grant. See the [two-way setup example (Chinese)](docs/bots-md.md#跨助手只读授权).

To run an assistant over SSH or in WSL, select a saved SSH host or an installed WSL distribution when registering the assistant. When an assistant needs project files in another environment, add that environment's root directory under **Working directory mappings (工作目录映射)** in the project row. Each member uses its own environment's CLI credentials, permissions, and model settings. The SSH login shell must support POSIX syntax.

### Handoffs and recovery

The lead assistant plans, resolves exceptions, and summarizes. Workers can hand off the next step with `delegate` or request independent work with `assign`. A board lookup continues the same task. The next worker waits for completion. CapTerm verifies the SHA-256 of required files listed in `evidence_files` on both ends. Directory mappings do not copy files.

If the lead assistant pauses, completed tasks and evidence stay on the board. Choose **继续主助手决策** to resume the decision. If the previous outcome is unknown, verify it first, then choose **核对后继续决策**. See the [handoff and recovery guide (Chinese)](docs/design/bot-mode.md#任务记录与转派).

**You can usually leave CLI Executable (CLI 可执行文件) blank.** If CapTerm cannot find the command or the project needs a launcher, enter its full path on the machine that runs the assistant. Clear or replace that path when switching CLIs. See the [Pi, OpenCode, and DeepSeek Harness (DSH) setup guide (Chinese)](docs/bot-cli-setup.md) for project skills, subagents, and startup errors. The [Bot workspace guide](docs/design/bot-mode.md) covers model selection and history storage.

## Terminal and remote connections

![CapTerm's SSH workbench with SFTP files on the left, an SSH terminal in the center, and sessions and host monitoring on the right](docs/screenshots/ssh-workbench.jpg)

Press `Ctrl+Shift+P` (`⌘P` on macOS) to open the command palette. Enter `user@host[:port]` for SSH, `telnet://host[:port]` for Telnet, `vnc://host[:port]` for VNC, or `rdp://host[:port]` for RDP. Use **New Session (新建会话)** on the right to save a connection. On your first SSH connection, verify the host key fingerprint and choose how to trust it. After a disconnect, press `Enter` in the terminal to reconnect.

**Seeing `Failed to open channel (ConnectFailed)` when assistants run in parallel?** Terminals, SFTP, and remote tasks can share one SSH connection. See [SSH session limits and server configuration (Chinese)](docs/ssh-max-sessions.md) to check the server logs, adjust `MaxSessions` for one account, and verify a new connection.

- **Sessions and forwarding.** Group and search saved sessions, reorder tabs, and restore their order on startup. SSH supports multiple jump hosts, proxies, TCP forwarding, and per-hop handshake and authentication status. Preview OpenSSH configuration before linking it for sync or copying its hosts into CapTerm. You can also export saved sessions as OpenSSH configuration. You can authenticate to the destination host with a password. Jump hosts use private keys or an SSH agent.
- **Terminal and local shells.** Search scrollback by text or regular expression and view logical line numbers, timestamps, and command blocks. The send bar offers completions from command history and common commands, plus reusable snippets. Open a local terminal from the tab bar's **+** menu. Windows offers PowerShell, Command Prompt, and WSL. macOS and Linux use your default shell.
- **SFTP and file editing.** Browse local and remote files from the left panel, and drag files into it to upload them. VNC and Telnet tabs automatically hide the panel. Returning to SSH or a local terminal restores your previous choice to show or hide it. Preview Markdown, edit remote text, or follow logs in the editor. Overwriting a remote file from the editor requires the server's `posix-rename@openssh.com` extension. WSL files can be opened in a read-only preview.
- **Host monitoring.** Track CPU, memory, disk, network, load, and process data through the current SSH connection. Available metrics depend on the remote operating system.
- **Remote desktop.** VNC opens in a CapTerm tab, defaults to port 5900, and supports keyboard and mouse control and classic VNC passwords. Classic VNC traffic is unencrypted. A VPN or an SSH local forward can carry the connection. RDP defaults to port 3389 and opens in a system client. Use Remote Desktop Connection on Windows, Windows App with `rdp://` support on macOS, or Remmina with its RDP plugin on Linux.
  - **VNC display.** **Fit to window (自适应窗口)** is on by default. On single-screen servers that allow resizing, the remote resolution follows changes to the window, sidebars, and fullscreen mode. Other desktops scale proportionally. The toolbar shows the actual resolution. Use the monitor menu to switch to a fixed resolution of 1080p, 2K (2560×1440), 4K (3840×2160), or the initial resolution, or to turn **Fit to window** back on. Click the desktop and press `F11` to toggle fullscreen. Press `Esc` or move the pointer to the top center to exit.
  - **VNC clipboard.** Text sharing is on by default for each new tab. You can turn it off in the clipboard menu. Remote copies update the local clipboard only while the desktop has focus in the foreground. Local text is sent only on paste (`Ctrl+V`, `Ctrl+Shift+V`, `Shift+Insert`, or `⌘V` on macOS) or when you choose **Send local clipboard to remote**. The limit is 1 MiB per transfer. For Unicode text, use a server that supports Extended Clipboard.
  - **RDP display.** CapTerm asks the external client to match the remote resolution to its own window and enables smart sizing on Windows. Support depends on the client and remote system. Launching RDP leaves the current CapTerm tab's layout unchanged.
- **Appearance.** Choose a light or dark theme, collapse the sidebars, or enter focus mode. Set the interface and terminal text sizes independently under **Settings → Appearance → Interface Text Size (界面字号)** and **Settings → Terminal (终端)**.

See the [design notes and interactive prototype](design/README.md), the [remote editor screenshot](docs/screenshots/remote-editor.jpg), and the [Linux terminal highlight rules](docs/linux-highlights.md).

## Download

The Bot interface above is from the current source tree. To run it, see [Build and release](#build-and-release). Published installers are available on [GitHub Releases](https://github.com/yulianjie/capterm/releases/latest).

| System | File and installation |
| --- | --- |
| Windows x64 | Run `*-setup.exe`, or extract `*-portable.zip` and run `capterm.exe`. |
| macOS 15 or later | Choose `*-macos-arm64.dmg` for Apple Silicon or `*-macos-x86_64.dmg` for Intel. Open the disk image and drag CapTerm into Applications. |
| Ubuntu 24.04 | Choose `*-linux-amd64.deb` for x86-64 or `*-linux-arm64.deb` for ARM64. Install with `sudo apt install ./<filename>.deb`. CapTerm needs a desktop session with Vulkan support. |

Windows checksums are in `SHA256SUMS.txt`. macOS and Linux checksums are in `SHA256SUMS-unix.txt`. To verify a package, use `Get-FileHash -Algorithm SHA256` on Windows, `shasum -a 256` on macOS, or `sha256sum` on Linux.

The macOS package uses an ad hoc signature. On first launch, macOS may require **Open Anyway** under **System Settings → Privacy & Security**. Windows supports dragging SFTP files out of the CapTerm window.

## Build and release

CapTerm is built with Rust and [GPUI Kit](https://github.com/longbridge/gpui-kit). Windows x64 requires Rust 1.95 or later with the MSVC toolchain, Visual Studio C++ Build Tools, and the Windows SDK. macOS requires Rust 1.98 or later and the Xcode toolchain. The [Desktop release workflow](.github/workflows/release.yml) lists the system dependencies for Ubuntu 24.04.

```sh
cargo run --locked
cargo test --locked
```

Local Windows packaging requires Inno Setup 6.3 or a later 6.x version and PowerShell 7. Set `-Version` to the version in `Cargo.toml`. Packages are written to `dist/`.

```powershell
cargo build --release --locked
$metadata = cargo metadata --no-deps --format-version 1 | ConvertFrom-Json
$version = ($metadata.packages | Where-Object name -eq 'capterm').version
./scripts/package-windows.ps1 -Version $version -Executable target/release/capterm.exe
```

To release, update the version in `Cargo.toml` and `Cargo.lock`, push the commit to `main`, and push the matching `vX.Y.Z` tag. [Windows build](https://github.com/yulianjie/capterm/actions/workflows/windows.yml) checks `main` and pull requests targeting it.

[Desktop release](https://github.com/yulianjie/capterm/actions/workflows/release.yml) checks the tag against the package version and creates a public [prerelease](https://github.com/yulianjie/capterm/releases). Each runner tests, packages, verifies, and uploads its own build. Packages are available as soon as they arrive. Two Apple Silicon runners build the macOS packages in parallel. The Intel build targets `x86_64-apple-darwin` and runs its tests under Rosetta.

Windows uploads `SHA256SUMS.txt` with its packages. Once all four macOS and Linux packages are available, the workflow generates `SHA256SUMS-unix.txt` from their GitHub SHA-256 digests. The prerelease becomes the latest stable release after both manifests match all six packages. If a job fails, completed packages stay on the prerelease page and the app still checks the previous stable release. Rerun failed jobs after resolving the problem. Uploads stop if a file with the same name has different contents.

For a manual backfill, set `release_tag` to an existing release tag to build macOS and Linux packages. Select `reuse_macos` to build only Linux packages. Select `verify_only` to test packaging without changing a release. Actions retains test artifacts for one day. A full verification run also opens the cross-built app on an Intel Mac and checks for its main window.

## License

CapTerm uses the [Apache License 2.0](LICENSE). The bundled [Microsoft ConPTY and OpenConsole](assets/windows/conpty/LICENSE) use the MIT license. [Maple Mono NF CN](assets/fonts/MapleMono-OFL.txt) and [Noto Sans SC](assets/fonts/NotoSansSC-OFL.txt) use the SIL Open Font License 1.1. See the [Lucide and Feather notices](assets/licenses/Lucide-Feather.txt) for icon licensing.
