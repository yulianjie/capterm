---
name: capterm-bots
description: 在 CapTerm 中注册本机、WSL 或 SSH 助手，把已有技能配置成 Bot，编写 BOTS.md 和 BOT.md，安排多助手并行、依赖和交接。用于声明或调整任务读写范围、排查跨会话锁冲突、任务等待和规则未生效的问题。
---

# 配置 CapTerm Bot 团队

先确定当前任务和自己的角色，只读取下表中与当前步骤相关的文档。任务进入下一阶段时再按需查阅，避免一次加载整套资料。

| 当前需要 | 查阅 |
| --- | --- |
| 注册、复用助手，或把已有技能配置为 Bot | [注册操作指南](references/register-bot.md) |
| 添加项目、邀请成员、配置跨环境工作目录映射 | [项目与协作会话](references/project-session.md) |
| 编写或排查项目 BOTS.md 和助手 BOT.md | [两级规则](references/bot-rules.md) |
| 主助手拆分任务，执行助手转派、交接或检查前序依赖 | [派工与交接](references/task-dispatch.md) |
| 多任务共用项目文件、调整读写范围、排查路径锁等待或审批恢复 | [动态读写锁](references/workspace-locks.md) |
| 授权助手查看另一台机器上的目录和文件 | [跨助手只读授权](references/shared-reads.md) |
| 需要可复制的开发、测试、评审配置和试跑消息 | [三人协作示例](references/team-example.md) |

CLI 从助手目录启动以加载技能，项目文件按本次任务目录定位。仅协调的助手将项目文件操作交给项目成员。遵守用户授权和当前执行环境的权限。

用户只问用法时给出步骤和示例。要求实际配置时先核对现状，保留已有设置，完成后说明改动和验证结果。
