# CapTerm

**简体中文** · [English](README.en.md)

CapTerm 是一款原生 Bot 协作与 SSH 工作台。你可以把运行在本机、Windows 的 WSL 或 SSH 主机上的开发助手加入同一会话，由主助手拆解任务、分派给成员并汇总结果。终端、SFTP、远程文件编辑和主机监控也在同一个窗口中。

[Bot 协作](#bot-协作) · [用两个助手准备发布说明](#bot-快速开始) · [下载](#下载) · [终端与远程连接](#终端与远程连接)

![CapTerm 的 Bot 协作会话。左边是等待你和会话列表，中间是发布讨论，右边的调用图展示助手任务及其依赖](docs/screenshots/bot-collaboration.png)

图中，镜像构建（`#22`）已经完成，部署（`#23`）还在等数据库迁移（`#21`）。从左侧「等待你」打开问题，选定迁移方式，数据库助手就能继续。截图取自 Windows 原生窗口，使用演示数据。

## Bot 协作

- **让助手分工。** 每位助手选择执行环境、助手目录、任务目标、CLI 和默认模型。主助手规划和汇总，明确的后续工作由执行助手直接交接。CapTerm 核对目录和依赖后启动。独立工作可以并行。
- **设置助手可见范围。** 在目标项目中右键助手，选择「编辑助手 → 可见范围」。默认全局可见，也可以选择「项目可见」，将助手限定在选项下方显示的项目。其他项目保留历史记录。[查看范围切换规则](docs/design/bot-mode.md#助手可见范围)
- **设置执行权限。** 注册助手可在「运行配置」中选择 CLI 默认权限或 Bypass。Codex 也支持文件只读沙箱，适用于审查和查询任务。Codex、Claude Code、OpenCode 和 DeepSeek Harness 使用各自的权限模式。Pi 扩展与自定义启动器可读取 `CAPTERM_BOT_BYPASS_PERMISSIONS=1`。为主助手选择支持 Bypass 的 CLI 后，可在主助手菜单中单独设置。
- **看清工作交给了谁。** 会话里每项任务都有短编号。助手转派任务时，可以把产出、证据和待办交给下一位成员。右侧调用图用实线表示派工、虚线表示依赖，点任务即可查看请求、回复和 CLI 日志。
- **在需要时介入。** 「等待你」汇总各会话待处理的问题。你可以选择答案或按提示补充说明，让助手带着回答在原 CLI 会话继续。需要亲自操作时，可从任务详情打开工作目录，或对支持原生恢复的任务选择「在终端中接管」。

## Bot 快速开始

**直接问内置的「CapTerm助手」。** 首次打开 Bot 工作台时，CapTerm 会在本机添加这位助手，随附 [`capterm-bots` 技能](.agents/skills/capterm-bots/SKILL.md)和三人协作示例。默认使用本机的 Codex CLI 和它的模型设置。登录后点左栏的「CapTerm助手」即可私聊，例如「帮我写开发、测试和评审的 BOTS.md 和各自的 BOT.md」。要让它与 SSH 助手交接，请把双方加入同一协作会话，参见[本机与 SSH 助手试跑](docs/bots-md.md#本机与-ssh-助手试跑)。

### 用两位助手准备发布说明

1. **准备 CLI。** 在本机安装并登录 Codex CLI、Claude Code、OpenCode 1.x 或 2.x、Pi、DeepSeek Harness 中的一种，确认它在终端可用。第一次可以让主助手和两位成员共用这个 CLI。
2. **注册两位助手。** 在窗口顶部切到「Bot」，展开左栏的「新建…」菜单，选择「新建助手…」。创建「变更梳理」和「测试检查」，分别选择各自的「助手目录（CLI 启动目录）」，把「任务目标」设为「项目根目录」。两位助手可以共用本机的同一个 CLI。分别在「简介」中填写「查看 Git 变更并归纳用户可见的改动」和「检查仓库的测试入口并列出发布前的验证项」。主助手根据介绍自动派工。模型可留空，沿用 CLI 配置。
3. **添加项目并发送任务。** 从 Bot 左栏添加 Git 仓库所在的本机文件夹。在项目内新建协作会话，勾选两位成员，选用已登录的主助手 CLI，再发送以下消息。

   > 请让变更梳理查看最近 5 个提交，先通过「等待你」问我说明是给用户还是维护者看的，再按选定的读者梳理改动。同时让测试检查查看仓库文档和测试配置，列出发布前要跑的检查。等两位返回结果后，汇总成一份发布说明草稿。仅查看仓库内容，保留文件原样。

4. **回答问题，查看草稿。** 当「变更梳理」询问目标读者时，在「等待你」里回答「给用户看」。从右侧「任务」面板查看两位助手的进度，右栏收起时可点会话头的「任务板」。两项任务完成后，在同一会话阅读主助手汇总的草稿。

要指定负责人，可以在协作会话里发送 `@测试检查 列出发布前要跑的测试命令`。用 `@全体` 可把同一条请求发给每位执行助手。点左栏助手的名字可打开私聊，单独派工或查看它在其他会话中的任务。

### 用 Codex 技能配置 Bot 团队

在 CapTerm 源码仓库根目录打开 Codex 会话，即可使用 [`$capterm-bots`](.agents/skills/capterm-bots/SKILL.md)。要在其他项目中使用，先把整个 [`capterm-bots` 目录](.agents/skills/capterm-bots)复制到目标项目的 `.agents/skills/` 下，再从该项目打开 Codex。把下面的请求发给 Codex，按需替换助手名称。

```text
$capterm-bots 请为当前项目设计开发、测试和评审三位助手。
给出每位助手的注册信息，起草项目根目录的 BOTS.md 和各助手目录的 BOT.md。
让开发和测试分别检查实现和用例，等两份结果都返回后再由评审复核。
请给我一条只读试跑消息。
```

在 CapTerm 中按建议注册或复用助手，保存规则文件，再把三位成员加入项目的协作会话。发送生成的试跑消息时不加 `@`，让主助手按项目规则分工。打开「任务板」，确认「开发」和「测试」的任务都成功后，「评审」才开始复核。也可以直接使用[三人协作示例](.agents/skills/capterm-bots/references/team-example.md)中的配置和试跑消息。

### 项目规则、助手技能和任务目录

**配置助手职责。** 在「新建助手」或「编辑助手」中选择「助手目录」，把该助手的 [BOT.md](docs/examples/BOT.md) 放在这里。CLI 始终从助手目录启动，以便加载原有技能。项目或子目录作为本次任务目标传给助手。

**保存项目分工。** 在「添加项目…」选中的文件夹根目录创建 `BOTS.md`，写下谁负责哪类任务、哪些工作可以并行、结果如何汇总。主助手每次调度前都会读取它，派工要求与会话默认提示词冲突时以项目规则为准。参见 [双配置编写指南](docs/bots-md.md)和[可直接复制的示例](docs/examples/BOTS.md)。

例如，测试助手从 `/home/dev/bots/reviewer` 启动 Codex，项目为 `/srv/shop`，任务目标为项目子目录 `api`。CapTerm 自动读取两份 Markdown 文件，助手无需切换 CLI 启动目录。

| 文件或目录 | 用途 |
| --- | --- |
| `/srv/shop/BOTS.md` | 主助手据此分工、决定交接顺序和验收条件 |
| `/home/dev/bots/reviewer/BOT.md` | 测试助手的职责、操作限制和交付方式 |
| `/home/dev/bots/reviewer/` | 执行助手每次启动 CLI 和发现技能的目录 |
| `/srv/shop/api/` | 本次要检查或修改的目录，随任务发送 |

同一环境下只需提供任务路径，跨环境时 CapTerm 会注明目标机器和映射后的路径。任务详情中的「打开目录」定位到任务文件，「在终端中接管」使用原生会话的启动目录。任务目标不会扩大 CLI 文件访问权限。

**既能执行项目任务，也能协调。** 内置「CapTerm助手」默认使用项目根目录，可以直接修改项目文件、接收远端项目规则、派工并汇总结果。需要只做协调时，可在编辑助手中切换为「仅协调（助手目录）」。

**按需互读文件。** 在「会话设置 → 跨助手只读授权」指定谁能读取哪个目录。本机与 SSH 成员可以用 `list_directory` 和 `read_file` 查看对方授权的目录和文本，复用已有 SSH 连接。参见[双向授权示例](docs/bots-md.md#跨助手只读授权)。

要让助手在远程主机或 WSL 中执行，在「新建助手」中选择相应执行环境。若助手要跨环境处理项目文件，在项目行的「工作目录映射」中配置目标根目录。每位成员使用执行环境中的 CLI 登录、权限和模型配置。SSH 登录 Shell 需支持 POSIX 语法。参见 [工作目录与执行位置](docs/design/bot-mode.md#工作目录与执行位置)。

### 直接交接与恢复

主助手负责初始计划、例外和汇总。下一步明确时，执行助手通过 `delegate` 交接，前序完成后由平台启动接手者。独立工作可用 `assign` 并行安排。补查仍属于原任务，审批额度不会把受阻任务改成成功。需要传递文件时，用 `evidence_files` 列出项目相对路径。平台核对两端文件的 SHA-256，目录映射不会自动复制文件。

主助手暂停时，已完成的任务和证据会保留。在会话中选择「继续主助手决策」。若提示结果未知，请先核实执行状态，再选择「核对后继续决策」。参见[交接协议](docs/design/bot-mode.md#任务记录与转派)和[重启与连接中断处理](docs/design/bot-mode.md#重启或连接中断后)。

**「CLI 可执行文件」通常可以留空。** 找不到命令或项目需要专用启动脚本时，填写执行机器上的完整路径。切换 CLI 时记得清空或更换旧路径。参见 [Pi、OpenCode 和 DeepSeek Harness（DSH）配置指南](docs/bot-cli-setup.md)，了解项目技能、子助手和启动报错的排查方法。模型配置和历史存储方式见 [Bot 工作台说明](docs/design/bot-mode.md)。

## 终端与远程连接

![CapTerm 的 SSH 工作台。左侧是 SFTP 文件，中间是 SSH 终端，右侧是会话和主机监控](docs/screenshots/ssh-workbench.jpg)

按 `Ctrl+Shift+P`（macOS 上按 `⌘P`）打开命令面板。SSH 输入 `user@host[:port]`，Telnet 输入 `telnet://host[:port]`，VNC 输入 `vnc://host[:port]`，RDP 输入 `rdp://host[:port]`。也可以从右侧「新建会话」保存连接。首次连接 SSH 时，核对主机密钥指纹，再选择信任方式。断开后可以在终端按 `Enter` 重连。

**多个 Bot 并行时出现 `Failed to open channel (ConnectFailed)`？** 终端、SFTP 和远程任务可能共用一条 SSH 连接。参见 [SSH 并发通道限制与远端配置](docs/ssh-max-sessions.md)，核对服务端日志，按账号调整 `MaxSessions` 并验证新连接。

- **会话与转发。** 会话支持分组、搜索、标签排序和恢复，SSH 支持多级跳板、代理、TCP 转发以及逐跳查看握手与认证状态。OpenSSH 配置可以预览后链接同步、复制为本地会话或导出。目标主机可用密码认证，跳板使用私钥或 SSH Agent。
- **终端与本地 Shell。** 终端历史支持文本和正则搜索，显示逻辑行号、时间戳与命令块。发送栏可以从历史和常用命令补全，也可复用命令片段。在标签栏的「＋」菜单中可打开本地终端。Windows 提供 PowerShell、CMD 和 WSL，macOS 与 Linux 使用本机默认 Shell。
- **SFTP 与文件编辑。** 从左侧面板浏览本地和远程文件，拖入文件上传。切到 VNC 或 Telnet 时，文件面板自动隐藏。返回 SSH 或本地终端时，面板恢复之前的展开或收起状态。在编辑器中预览 Markdown、编辑远程文本或跟随日志。覆盖保存远程编辑需要服务端支持 `posix-rename@openssh.com`。WSL 文件可只读预览。
- **主机监控。** 通过 SSH 连接查看 CPU、内存、磁盘、网络、负载和进程。可用指标随远端系统而异，CapTerm 通过当前 SSH 会话读取这些数据。
- **远程桌面。** VNC 在 CapTerm 标签内显示桌面，默认端口为 5900，支持键盘、鼠标和经典 VNC 密码。经典 VNC 使用明文传输，可通过 VPN 或 SSH 本地转发使用。RDP 默认端口为 3389，在系统的 RDP 客户端中打开。Windows 使用远程桌面连接，macOS 使用支持 `rdp://` 的 Windows App，Linux 使用安装了 RDP 插件的 Remmina。
  - **VNC 显示。** 默认开启「自适应窗口」。支持动态调整的单屏桌面会随窗口、侧栏和全屏状态调整远程分辨率。多屏桌面或服务端不允许调整时，画面按原比例缩放。工具栏显示实际分辨率。点击显示器图标可固定为 1080p、2K（2560×1440）、4K（3840×2160）或连接时的分辨率，也可以切回「自适应窗口」。点击桌面后按 `F11` 切换全屏，按 `Esc` 或将鼠标移到屏幕顶部中央可退出。
  - **VNC 剪贴板。** 每个新标签默认共享文本，可在剪贴板菜单中关闭。仅当前台远程桌面有焦点时，远程复制的文本才会写入本地剪贴板。本地文本仅在使用粘贴快捷键（`Ctrl+V`、`Ctrl+Shift+V`、`Shift+Insert`，macOS 也支持 `⌘V`）或选择「发送本地剪贴板到远程」时发送。单次上限为 1 MiB，中文建议使用支持扩展剪贴板的服务端。
  - **RDP 显示。** CapTerm 请求外部客户端根据其窗口大小调整分辨率。Windows 同时启用智能缩放。实际效果取决于客户端和远程系统，当前 CapTerm 标签的布局保持不变。
- **外观。** 支持浅色和深色主题、可收起侧栏和专注模式。「设置 → 外观 → 界面字号」与「设置 → 终端」中的字号可分别调整。

更多界面和配置见[设计说明和交互原型](design/README.md)、[远程编辑器截图](docs/screenshots/remote-editor.jpg)和 [Linux 终端高亮规则](docs/linux-highlights.md)。

## 下载

上方 Bot 界面对应当前源码，可按[构建与发布](#构建与发布)中的命令运行。已发布版本的安装包见 [GitHub Releases](https://github.com/yulianjie/capterm/releases/latest)。

| 系统 | 文件与安装方式 |
| --- | --- |
| Windows x64 | 运行 `*-setup.exe`，或解压 `*-portable.zip` 后运行 `capterm.exe`。 |
| macOS 15 及以上 | Apple Silicon 选择 `*-macos-arm64.dmg`，Intel 选择 `*-macos-x86_64.dmg`。打开磁盘映像，把 CapTerm 拖到「应用程序」。 |
| Ubuntu 24.04 | x86-64 选择 `*-linux-amd64.deb`，ARM64 选择 `*-linux-arm64.deb`。运行 `sudo apt install ./<文件名>.deb`，需要支持 Vulkan 的图形环境。 |

Windows 包的校验值在 `SHA256SUMS.txt`，macOS 和 Linux 包的校验值在 `SHA256SUMS-unix.txt`。可分别用 `Get-FileHash -Algorithm SHA256`、`shasum -a 256` 或 `sha256sum` 核对。

macOS 包使用临时签名，首次打开时，系统可能要求在「系统设置 → 隐私与安全性」中选择「仍要打开」。将 SFTP 文件拖出窗口的功能在 Windows 提供。

## 构建与发布

CapTerm 使用 Rust 和 [GPUI Kit](https://github.com/longbridge/gpui-kit) 构建。Windows x64 需要 Rust 1.95 或更高版本的 MSVC 工具链、Visual Studio C++ Build Tools 和 Windows SDK。macOS 需要 Rust 1.98 或更高版本和 Xcode 工具链。Ubuntu 24.04 的系统依赖见 [Desktop release 工作流](.github/workflows/release.yml)。

```sh
cargo run --locked
cargo test --locked
```

Windows 本地打包需要 Inno Setup 6.3 或更高的 6.x 版本和 PowerShell 7。将 `-Version` 设为 `Cargo.toml` 中的版本号，生成的文件位于 `dist/`。

```powershell
cargo build --release --locked
$metadata = cargo metadata --no-deps --format-version 1 | ConvertFrom-Json
$version = ($metadata.packages | Where-Object name -eq 'capterm').version
./scripts/package-windows.ps1 -Version $version -Executable target/release/capterm.exe
```

发布时更新 `Cargo.toml` 和 `Cargo.lock` 的版本号，把提交推送到 `main`，再推送对应的 `vX.Y.Z` 标签。[Windows build](https://github.com/yulianjie/capterm/actions/workflows/windows.yml) 验证 `main` 和目标为 `main` 的 PR。

[Desktop release](https://github.com/yulianjie/capterm/actions/workflows/release.yml) 核对标签与版本号后，在 [Releases](https://github.com/yulianjie/capterm/releases) 建立公开的预发布页。每台构建机独立测试、打包、校验并直接上传，已上传的包可立即下载。两个 macOS 包分别在两台 Apple Silicon 机器上并行构建。Intel 版以 `x86_64-apple-darwin` 为目标，用 Rosetta 运行测试。

Windows 同时上传 `SHA256SUMS.txt`。四个 macOS 和 Linux 包上传后，工作流根据 GitHub 记录的 SHA-256 生成 `SHA256SUMS-unix.txt`。全部六个包与两份校验文件一致后才转为正式版并更新 Latest。若有任务失败，已上传的包保留在预发布页，客户端仍检查上一个正式版。修复问题后可重跑失败的任务，同名文件的内容不一致时工作流会中止上传。

手动运行时，填写已有的 `release_tag` 可补充 macOS 和 Linux 包，勾选 `reuse_macos` 只构建 Linux 包。勾选 `verify_only` 可在不修改 Release 的情况下演练打包，产物在 Actions 保留一天。完整演练还会在 Intel Mac 上打开交叉编译的应用并检查主窗口。

## 许可证

CapTerm 使用 [Apache License 2.0](LICENSE)。随应用分发的 [Microsoft ConPTY 和 OpenConsole](assets/windows/conpty/LICENSE) 使用 MIT 许可证。[Maple Mono NF CN](assets/fonts/MapleMono-OFL.txt) 和 [Noto Sans SC](assets/fonts/NotoSansSC-OFL.txt) 使用 SIL Open Font License 1.1。图标的许可见 [Lucide 和 Feather 声明](assets/licenses/Lucide-Feather.txt)。
