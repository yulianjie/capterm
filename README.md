# CapTerm

**简体中文** · [English](README.en.md)

CapTerm 是用 Rust 和 [GPUI Kit](https://github.com/longbridge/gpui-kit) 构建的原生 SSH 工作台。你可以在一个窗口里操作终端、浏览 SFTP 文件、编辑远程文本并查看主机状态。在同一标签栏中，macOS 和 Linux 可以打开本机默认 Shell，Windows 可以打开 PowerShell、命令提示符和 WSL。

[下载安装包](https://github.com/yulianjie/capterm/releases/latest) · [快速开始](#快速开始) · [构建与发布](#构建与发布)

![CapTerm 深色工作台，左侧显示 SFTP 文件，中间是 SSH 终端，右侧显示会话与主机监控](docs/screenshots/ssh-workbench.jpg)

## 功能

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

密码用于目标主机认证，跳板使用私钥或 SSH Agent。加密私钥可先加载到本机 SSH Agent。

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
