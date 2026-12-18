# Pi、OpenCode 和 DeepSeek Harness（DSH）配置指南

**注册成员助手时，先把「CLI 可执行文件」留空。** 如果执行机器能找到命令，且命令在项目目录中能加载所需的模型、技能和工具，就可以一直留空。已有专用启动脚本的助手，先核对脚本做了哪些事，再决定是否移除。

| 在「CLI」中选择 | 留空时 CapTerm 如何启动成员 | 何时需要额外配置 |
| --- | --- | --- |
| [Pi](#pi) | `pi --print --mode json` | 项目尚未受信任，或流程依赖额外的系统提示词、子助手扩展。 |
| [OpenCode](#opencode) | `opencode run --format json` | 项目需要固定版本、独立的数据目录、特定提供方或额外的工作流说明。 |
| [DeepSeek Harness](#deepseek-harnessdsh) | `dsh --profile headless --json -` | 需要配置 Headless 凭据、提供方、插件或额外的技能目录。通常在 Headless 配置中完成即可。 |

表中列出新任务的基本命令，CapTerm 会按需补充模型、续聊和权限参数，并通过标准输入发送任务。**「CLI」决定参数和输出解析方式，「CLI 可执行文件」只指定运行哪个程序。** 在该字段填写单个程序或启动脚本的路径，例如 `/home/example/.local/bin/capterm-pi`。把 `pi --approve` 整行填进去会导致程序查找失败。

## 配置前先确认执行环境

1. 在 Bot 左栏新建助手，或右键已有助手选择「编辑助手」。核对执行环境、系统用户和助手目录。CLI 在助手目录中启动并发现技能。跨环境时需配置项目根目录映射。任务详情中的「启动目录」用于核对 CLI 配置，「任务目录」用于核对项目文件。参见 [工作目录与执行位置](design/bot-mode.md#工作目录与执行位置)。
2. 在「运行配置」里选择 CLI。找不到命令时填写该机器上的完整路径。Windows 本机可以识别受支持的 npm 启动器和 DeepSeek Harness 桌面安装中的 CLI。下文的 Shell 示例适用于 Linux、macOS 和 WSL。
3. 默认模型先留空，权限选「CLI 默认」。切换 CLI 时，检查并清空或更换旧的程序路径和模型。保存后发一条新任务，验证能否使用项目需要的技能和工具。

这里的**成员助手**包括私聊和被 `@` 点名的助手。**主助手**负责派工与汇总，使用独立的启动设置。CLI 内部的子助手由各自的 CLI 或扩展管理，和 CapTerm 任务板上的成员分开配置。

## Pi

普通问答可以直接用 `pi`。如果助手能回答问题却找不到项目技能，先检查 [Pi 的项目信任设置](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/security.md#understand-project-trust)。Pi 可以读取 `AGENTS.md`，同时跳过尚未获准加载的 `.pi/skills/`、`.agents/skills/` 和项目扩展。

### 专用启动脚本做了什么

以下是一个已部署的 `capterm-pi` 示例。脚本和扩展由项目自行部署，CapTerm 安装包不包含这些文件。

| 脚本配置 | 作用 | 想直接运行 `pi` 时如何处理 |
| --- | --- | --- |
| 固定 Pi 和 Node.js 路径 | 让非交互任务使用匹配的运行环境。 | 在同一用户的终端确认 `pi --version` 和 `node --version`。 |
| `--approve` | 本次运行信任指定工作目录中的项目资源。 | 审核项目后，在 Pi 交互界面保存该目录的信任决定。仅对已确认的项目授权。 |
| `--append-system-prompt .pi/capterm-workflow.md` | 补充项目流程、技能触发条件和分工规则。 | 将对应说明合并到可信项目的 `.pi/APPEND_SYSTEM.md`，保留原有说明。 |
| `--extension <扩展入口>` | 当项目有 `.pi/agents/` 时，加载提供 `subagent` 工具的扩展。 | 按扩展说明安装到 `.pi/extensions/` 等可发现的位置，并验证能调用项目角色。仅放置角色文件不会安装扩展。 |

该示例的子助手扩展还读取 `CAPTERM_PI_APPROVED_WORKSPACE`，仅向在同一实际目录运行的项目角色传递 `--approve`。这是该扩展的约定。迁移时也要验证子助手是否能加载技能，不能仅检查父进程。

**如何核对。** 在项目目录中，下面的命令会通过 Pi 的 RPC 接口列出可用命令，不发送模型请求。将 `pi` 换成实际的启动脚本路径再运行一次，比较结果里的 `skill:` 条目。若关闭了技能命令显示，还要检查 Pi 的技能设置。

```sh
printf '%s\n' '{"type":"get_commands"}' | pi --offline --no-session --mode rpc
```

在一个性能优化项目中，Pi 1.8.0 直接启动时列出 0 个技能，加 `--approve` 后和使用 `capterm-pi` 时均列出 27 个。这个结果只说明该项目的技能发现情况。工作流说明是否生效、子助手能否执行，仍需分别验证。详见 [Pi 配置目录](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/configuration.md)和 [Pi CLI 参数](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/cli.md)。

## OpenCode

OpenCode 2.x 主助手选用 `cannbot-vk/<模型>` 时，可以加载执行账户安装在全局 `opencode/plugins/cannbot-vk.js` 的提供方插件。其他用户插件、工具、MCP、技能及网页搜索仍受主助手策略约束。[OpenCode 插件策略](https://opencode.ai/docs/policies/#mcp-servers-skills-and-plugins)

**普通项目直接用 `opencode`。** 先用 `opencode --version` 确认版本，用 `opencode models` 检查目标模型。项目技能可以放在 `.opencode/skills/<名称>/SKILL.md` 或兼容的 `.agents/skills/<名称>/SKILL.md`，项目角色可放在 `.opencode/agents/`。按需通过项目配置加载额外说明。参见 [OpenCode 技能](https://opencode.ai/docs/skills/)、[助手](https://opencode.ai/docs/agents/)和[配置](https://opencode.ai/docs/config/)。

**有专用启动脚本的项目先比较两套环境。** 例如，某验证项目用 `capterm-opencode-validation` 固定 OpenCode 1.18.27，加载 SDK 运行环境，单独设置数据、缓存和状态目录，并通过 `OPENCODE_CONFIG_CONTENT` 指定模型与工作流说明。同一台机器上直接运行 `opencode` 得到的是 2.2.7。清空路径会绕过这些设置，可能改变版本、登录状态、模型和工作流。

在目标目录分别用默认命令和启动脚本运行 `--version`、`run --help` 和 `models`。确认项目依赖的 SDK、模型和指令也能在默认环境使用后，再考虑移除脚本。1.x 和 2.x 的项目配置与调试命令有差异，先看 `opencode debug --help`。若列出 `skill`，可用 `opencode debug skill` 核对已发现的技能。

## DeepSeek Harness（DSH）

**普通项目直接用 `dsh`，重点检查 `headless` 配置。** CapTerm 自动传入 `--profile headless --json -`，末尾的 `-` 表示从标准输入读取任务。在执行机器上运行 `dsh --version` 和 `dsh --profile headless --help`，确认支持 `--json` 和 `--session-id`。

- **凭据与模型。** 默认 Headless 配置不沿用桌面登录。使用官方提供方时，在执行环境中配置 `DEEPSEEK_API_KEY`。使用第三方提供方时，确认它已在 `headless` 配置中注册，并能读取对应凭据。默认模型可留空，手动指定时填写 `provider/model`。CapTerm 通过临时 `--patch` 指定模型，需要 DSH `0.2.1-rc.5` 或更新版。
- **模型列表。** CapTerm 查询提供方前会检查 `$DSH_HOME/profiles/headless/package.json`，`DSH_HOME` 默认是 `~/.dsh`。若提示缺少 Headless 配置，在执行机器上用同一用户运行 `dsh --profile headless --help`，确认文件已生成，再点「选择模型…」。
- **项目技能。** 启用 `skill-filesystem` 后，默认从项目根目录的 `.dsh/skills/` 和 `.agents/skills/` 等位置发现技能。从工作目录开始向上查找，最近包含 `.git` 的目录是项目根目录，找不到时使用工作目录。
- **子助手。** Headless 可通过 `subagent` 和 `tool-subagent` 插件派工。用 `dsh --profile headless --dump-config` 在执行机器上检查实际启用的插件，避免公开包含凭据的配置输出。Pi 的角色文件和扩展不会自动转换成 DSH 的配置。

如果技能放在仓库的子项目下，可在 `$DSH_HOME/profiles/headless/cordis.patch.yml` 中合并以下设置。换成执行机器上的实际路径，保留已有目录。这项配置对共用该 Headless 配置的助手生效。

```yaml
- id: skill-filesystem
  config:
    customSkillDirs:
      - /srv/repo/plugins/example/.agents/skills
```

如果不同项目必须使用独立的 `DSH_HOME` 或启动环境，才需要考虑专用脚本。脚本应保留 CapTerm 传入的 `--version`、`--profile`、`--patch` 和任务参数。模型查询还会在调用脚本前检查配置目录，因此要让 CapTerm 所在的执行环境也能找到对应的 Headless 配置。

参见 [DSH Headless](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/bundle/headless/README.md)、[技能目录](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/skill/skill-filesystem/README.md)和[子助手](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/subagent/subagent/README.md)。

## 执行权限与主助手

| CLI | 成员选择 Bypass 时 | 主助手调度时 |
| --- | --- | --- |
| Pi | CapTerm 设置 `CAPTERM_BOT_BYPASS_PERMISSIONS=1`，由扩展或启动器决定是否处理。它不会自动添加 `--approve`。 | 保留 Pi 的扩展加载机制，支持由扩展注册的模型提供方。禁用工具、技能和上下文文件发现，并用 `--no-approve` 跳过需要项目信任的资源。 |
| OpenCode | 传入 `--auto`，保留显式拒绝规则。 | 使用隔离配置，限制工具和项目资源。WSL、SSH 上核对原生会话数据库需要目标端的 Python 3 和 `sqlite3` 标准库。 |
| DSH | 设置 `DSH_PERMISSION_MODE=danger-full-access`，并传入 `--permission-mode danger-full-access --approval-policy never`。 | 每轮使用临时 `DSH_HOME`，禁用项目指令和文件系统技能。使用官方提供方时需让主助手进程能读取 `DEEPSEEK_API_KEY`。 |

优先使用「CLI 默认」。只读审查可给 Codex 成员选择「Codex 文件只读沙箱」。CapTerm 在启动和工作台内续聊时使用该沙箱，终端接管不可用。外部工具和服务仍使用各自的访问权限。遇到技能缺失、启动参数错误或登录失败时，先查配置。主助手续聊和隔离细节见 [Bot 工作台说明](design/bot-mode.md)。

## 启动失败怎么查

- **并行任务立即报 `Failed to open channel (ConnectFailed)`。** 此时 SSH 尚未启动远端 CLI。先按 [SSH 并发通道限制与远端配置](ssh-max-sessions.md)核对服务端是否记录了 `no more sessions`。
- **`Unknown option: -`，很快退出且没有回复。** 先看「编辑助手 → 运行配置」。例如选了 Codex CLI 却保留 `capterm-pi`，Pi 就会收到 Codex 的 `exec --json … -`。要用 Pi 就选回 Pi 并保留匹配的脚本，要用 Codex 就清空旧路径或指定正确的 `codex`。自动重试只会补充任务指令，无法替你改启动参数。
- **命令能启动，技能或角色却消失。** 比较相同目录下默认命令和脚本的版本、项目信任、技能目录与扩展。模型列表正常只能说明模型查询成功。
- **脚本能手动运行，CapTerm 收不到结果。** 检查脚本是否保留标准输入、原样转发参数和退出码，并只向标准输出写入 CLI 的事件流。Shell 脚本可用 `exec "$cli_bin" "$@"` 转发，额外诊断写到标准错误。
