# CapTerm

**简体中文** · [English](README.en.md)

CapTerm 是用 Rust 和 [GPUI Kit](https://github.com/longbridge/gpui-kit) 构建的原生 SSH 工作台。你可以在一个窗口里操作终端、浏览 SFTP 文件、编辑远程文本并查看主机状态。在同一标签栏中，macOS 和 Linux 可以打开本机默认 Shell，Windows 可以打开 PowerShell、命令提示符和 WSL。

[下载安装包](https://github.com/yulianjie/capterm/releases/latest) · [快速开始](#快速开始) · [构建与发布](#构建与发布)

![CapTerm 深色工作台，左侧显示 SFTP 文件，中间是 SSH 终端，右侧显示会话与主机监控](docs/screenshots/ssh-workbench.jpg)

## 功能

- **Bot 工作台**。在一个会话中协调本机和 SSH 助手。每个助手绑定自己的目录、CLI 和模型。可用 `@` 派工，查看共享任务表、调用图和每个助手的会话记录。
- **SSH、Telnet 与会话管理**。保存、分组和搜索会话，为各会话选择图标，并拖动标签调整顺序。下次启动会恢复标签顺序。SSH 航线逐跳显示握手与认证状态，支持多级跳板、连接测试、网络代理及 TCP 转发。Telnet 会话提供独立的终端。
- **VNC 和 RDP**。VNC 在 CapTerm 标签页中显示远程桌面，支持键盘、鼠标、无认证和经典 VNC 密码。经典 VNC 流量未加密，可通过可信网络、VPN 或 SSH 本地转发使用。RDP 在独立客户端中打开并登录。Windows 使用系统自带的远程桌面连接，macOS 使用兼容 `rdp://` 的 Windows App，Linux 使用安装了 RDP 插件的 Remmina。
- **界面字号**。在「设置 → 外观 → 界面字号」即时调整界面文字。终端内容的字号在「设置 → 终端」单独设置。
- **OpenSSH 配置**。逐项预览导入结果，将配置文件链接为可同步的会话，或复制为本地会话。预览会列出跳过的配置和不适用的选项。本地会话可导出为 OpenSSH 配置片段。
- **终端与发送栏**。滚动历史带逻辑行号、时间戳和命令块，支持普通和正则搜索。发送栏根据会话历史与常用命令提示补全，可用 Tab 或点击采纳。仍可逐行执行、整段粘贴及插入可复用的命令片段。后台终端的提醒可同时出现在应用内和系统通知中心。
- **滚屏历史上限**。每个终端标签默认保留 10,000 行历史。可在「设置 → 终端 → 滚屏历史」调整，新打开的标签使用新上限。超出上限的旧行会被淘汰，无法再搜索或导出。
- **SFTP 与文本编辑**。可拖入文件上传，并从状态栏查看、调整或关闭传输面板。文件编辑器支持拖动排列标签、`.bashrc` 等 Shell 配置高亮、手动刷新和只读日志跟随。日志跟随自动滚到末尾，最多读取 256 KiB 并显示最近 500 行。本地文件和 SFTP 文件均支持。覆盖保存远程编辑需要服务端支持 OpenSSH 的 `posix-rename@openssh.com` 扩展。
- **本地文件**。在左侧面板浏览 PowerShell 和 CMD 的 Windows 文件，以及 WSL 发行版中的 Linux 文件。文件面板可以跟随终端目录，WSL 中的 Linux 文本以只读方式预览。
- **主机监控与布局**。通过当前 SSH 连接查看 CPU、内存、磁盘、网络、负载和进程，无需在服务器安装采集程序。可用指标随远端系统而异。工作台提供深色和浅色主题、记住拖动宽度的可收起侧栏和专注模式。

![CapTerm 浅色远程编辑器，左侧是 SFTP 文件列表，右侧是进程监控](docs/screenshots/remote-editor.jpg)

截图来自实际运行的 CapTerm，使用本机隔离的 SSH 演示环境。终端输出、远程文件和监控数据均为示例。更多场景见[设计说明和交互原型](design/README.md)。SSH 与 WSL 的终端文本高亮可通过 [Linux 高亮规则](docs/linux-highlights.md)自定义。

## 下载

从 [GitHub Releases](https://github.com/yulianjie/capterm/releases/latest) 选择对应系统和架构的安装包。

| 系统 | 文件与安装方式 |
| --- | --- |
| Windows x64 | 运行 `*-setup.exe`，或解压 `*-portable.zip` 后运行 `capterm.exe`。 |
| macOS 15 及以上 | Apple Silicon 选择 `*-macos-arm64.dmg`，Intel 选择 `*-macos-x86_64.dmg`。打开磁盘映像，把 CapTerm 拖到「应用程序」。 |
| Ubuntu 24.04 | x86-64 选择 `*-linux-amd64.deb`，ARM64 选择 `*-linux-arm64.deb`。使用 `sudo apt install ./<文件名>.deb` 安装，需要支持 Vulkan 的图形环境。 |

Windows 包的校验值在 `SHA256SUMS.txt`，macOS 和 Linux 包的校验值在 `SHA256SUMS-unix.txt`。可分别用 `Get-FileHash -Algorithm SHA256`、`shasum -a 256` 或 `sha256sum` 核对。

macOS 包使用临时签名，未经过 Apple 公证。首次打开时，系统可能要求在「系统设置 → 隐私与安全性」中选择「仍要打开」。PowerShell、CMD、WSL 和将 SFTP 文件拖出窗口的功能仅在 Windows 提供。

## 快速开始

1. 按 `Ctrl+Shift+P` 打开命令面板。SSH 输入 `user@host[:port]`，Telnet 输入 `telnet://host[:port]`，VNC 输入 `vnc://host[:port]`，RDP 输入 `rdp://host[:port]`。VNC 默认端口为 5900，RDP 默认端口为 3389。也可以从右侧「新建会话」保存连接。「设置 → SSH 与会话 → 单击打开方式」控制已保存的标签页会话如何打开。
2. 首次连接 SSH 时，核对主机密钥指纹，再选择仅本次信任或保存到 CapTerm 的独立 `known_hosts`。替换已保存的密钥需要输入对应主机名。
3. 连接后在终端运行命令，或从左侧 SFTP 面板打开远程文本。SSH 断开后，在终端按 `Enter` 即可在当前标签重连，也可以点击重连提示。按 `Ctrl+Shift+F` 搜索终端输出，按 `Ctrl+Shift+Enter` 切换专注模式。
4. 从本地或 SFTP 文件面板打开 `.md` 或 `.markdown` 文件，点击编辑器工具栏的「Markdown 预览」即可查看排版，包括尚未保存的修改。大文件预览显示前 1 MiB。点击「返回源码」继续编辑。

密码用于目标主机认证，跳板使用私钥或 SSH Agent。加密私钥可先加载到本机 SSH Agent。

### 与本地助手和远程助手协作

Bot 对话会直接排版消息中的 Markdown，包括标题、列表、表格和代码块。点击回复旁的复制按钮可以取得原始 Markdown。对话和文件预览都用占位图标显示图片，点击网页链接会在浏览器中打开。

主会话标题栏的「主对话 CLI」可以选择运行环境和 CLI。默认按顺序自动查找，也可以固定使用 Codex、Claude Code、OpenCode、Pi 或 DeepSeek Harness。选择保存在当前会话中，并作为新会话的初始设置。「所选 CLI 的程序路径」可用于指定 PATH 以外的安装。

Windows 会列出已安装的 WSL 发行版。可以在主对话菜单选择「WSL · 发行版」，也可以在新建助手时把该发行版选为运行位置。助手在发行版内浏览 Linux 目录、查询模型并执行任务，使用该发行版的登录和模型配置。自动生成简介时，会读取助手工作目录的说明，交给当前主对话选择的 CLI 摘要。

1. 本机安装并登录一种受支持的 CLI。CapTerm 依次查找 Codex CLI、Claude Code、OpenCode 1.x 或 2.x、Pi 和 DeepSeek Harness。切到「Bot」，即可向本地助手发消息。
2. 点击「新建助手」，选择本机或 SSH 主机、填写名称并选择 CLI。在目录浏览器中打开项目文件夹，确认后保存。简介留空时，本地助手会读取该目录的 `agent.md` 生成简介。
3. 点击「选择模型」查看该机器上 CLI 报告的模型和来源，也可以保留 CLI 默认值。消息里的模型指定优先于助手默认模型，例如 `@校对 使用模型 lab/reviewer 检查发布说明`。
4. 在主会话里描述任务或点名助手。助手可以回报自己的进度、把后续工作委派给另一位已注册助手，后者会收到任务表快照。展开「任务表」查看全局任务 ID、执行状态和助手报告，展开「调用图」查看每一轮的调用关系。点节点或从助手卡片打开会话记录，查看请求、回复和诊断。

本地 Codex 沿用所选提供方和模型。若官方提供方明确拒绝配置中的模型，本地助手会用同一账户的默认模型重试一次，时间线会显示「账户默认模型」。本地 DeepSeek Harness 需要可运行且支持全局工具拦截的版本，并通过 `DEEPSEEK_API_KEY` 配置认证。

远程 SSH 登录 Shell 需要支持 POSIX 语法。远程助手沿用目标机器上的 CLI 登录和权限。自定义 CLI 从标准输入读取任务，向标准输出返回回复，可通过 `CAPTERM_BOT_MODEL` 读取指定的模型。非交互 SSH 找不到可执行文件时，可以填写远端完整路径。[设计与任务分解](docs/design/bot-mode.md)

在 macOS 和 Linux 上，从标签栏的「＋」菜单或命令面板选择「本地终端」，即可在 CapTerm 中打开本机默认 Shell。

## 构建与发布

在 Windows x64 上构建需要 Rust 1.95 或更高版本的 MSVC 工具链、Visual Studio C++ Build Tools 和 Windows SDK。
macOS 构建需要 Rust 1.98 或更高版本和 Xcode 工具链。

```powershell
cargo run --locked
cargo test --locked
```

本地打包需要 Inno Setup 6.3 或更高的 6.x 版本和 PowerShell 7。将 `-Version` 设为 `Cargo.toml` 中的版本号，生成的文件位于 `dist/`。

```powershell
cargo build --release --locked
./scripts/package-windows.ps1 -Version 0.1.0 -Executable target/release/capterm.exe
```

[Windows build](https://github.com/yulianjie/capterm/actions/workflows/windows.yml) 在推送到 `main`、面向 `main` 的 PR 和手动运行时验证 Windows 构建。发布时更新 `Cargo.toml` 和 `Cargo.lock` 中的版本号，把提交推送到 `main`，再推送对应的 `vX.Y.Z` 标签。[Desktop release](https://github.com/yulianjie/capterm/actions/workflows/release.yml) 核对标签与项目版本，待 Windows、macOS 和 Linux 构建及验证通过后，将安装包和校验文件发布到 GitHub Releases。也可以从 `main` 手动运行该工作流，按已发布的标签补充 macOS 和 Linux 包。

```powershell
git tag -a v0.1.0 -m "CapTerm v0.1.0"
git push origin v0.1.0
```

## 许可证

CapTerm 使用 [Apache License 2.0](LICENSE)。随应用分发的 [Microsoft ConPTY 和 OpenConsole](assets/windows/conpty/LICENSE) 使用 MIT 许可证。[Maple Mono NF CN](assets/fonts/MapleMono-OFL.txt) 和 [Noto Sans SC](assets/fonts/NotoSansSC-OFL.txt) 使用 SIL Open Font License 1.1。图标的许可见 [Lucide 和 Feather 声明](assets/licenses/Lucide-Feather.txt)。
