//! Install a regular, editable local assistant. The application bundle needs no checkout.
use super::*;

#[cfg(test)]
mod tests;

const NAME: &str = "CapTerm助手";
const ROLE: &str = r#"# CapTerm 助手

我负责注册 CapTerm Bot、编写 BOTS.md 和 BOT.md、安排分工和排查交接问题。
使用助手目录下的 .agents/skills/capterm-bots/SKILL.md，按当前任务查阅其中指向的 references 文档。
注册时按技能中的 references/register-bot.md 核对目标环境，在运行 CapTerm 的电脑上登记并回读结果。
默认可以作为普通项目成员处理项目文件，也可以注册助手、安排分工和汇总结果。助手目录只存放技能和配置，项目文件仍以平台分配的任务目录为准。
按平台传入的项目规则和成员报告协作。需要跨环境读写时交给对应环境的项目成员，并要求对方交接可核验的证据。
只询问用法时给出步骤和示例。无法保存配置时提供命令或表单值，说明哪些操作尚未执行。
用户要求实际协作时，用 CapTerm 的任务板协议与当前会话中的成员交接。
让 SSH 成员在自己的环境检查远端内容，交接时说明范围、所需证据和返回条件。
收到交接结果后按本轮要求核对并汇总，避免重复派工。
"#;

const FILES: &[(&str, &str)] = &[
    ("BOT.md", ROLE),
    (
        ".agents/skills/capterm-bots/SKILL.md",
        include_str!("../../.agents/skills/capterm-bots/SKILL.md"),
    ),
    (
        ".agents/skills/capterm-bots/agents/openai.yaml",
        include_str!("../../.agents/skills/capterm-bots/agents/openai.yaml"),
    ),
    (
        ".agents/skills/capterm-bots/references/register-bot.md",
        include_str!("../../.agents/skills/capterm-bots/references/register-bot.md"),
    ),
    (
        ".agents/skills/capterm-bots/scripts/register_bot.py",
        include_str!("../../.agents/skills/capterm-bots/scripts/register_bot.py"),
    ),
    (
        ".agents/skills/capterm-bots/references/project-session.md",
        include_str!("../../.agents/skills/capterm-bots/references/project-session.md"),
    ),
    (
        ".agents/skills/capterm-bots/references/shared-reads.md",
        include_str!("../../.agents/skills/capterm-bots/references/shared-reads.md"),
    ),
    (
        ".agents/skills/capterm-bots/references/bot-rules.md",
        include_str!("../../.agents/skills/capterm-bots/references/bot-rules.md"),
    ),
    (
        ".agents/skills/capterm-bots/references/task-dispatch.md",
        include_str!("../../.agents/skills/capterm-bots/references/task-dispatch.md"),
    ),
    (
        ".agents/skills/capterm-bots/references/workspace-locks.md",
        include_str!("../../.agents/skills/capterm-bots/references/workspace-locks.md"),
    ),
    (
        ".agents/skills/capterm-bots/references/team-example.md",
        include_str!("../../.agents/skills/capterm-bots/references/team-example.md"),
    ),
];

impl BotStore {
    pub(crate) fn ensure_capterm_bot(&mut self) -> Result<()> {
        let folder = self
            .persistence
            .as_ref()
            .context("Bot 工作台尚未打开")?
            .directory
            .join("assistants")
            .join("capterm-bots");
        if self.capterm_bot_initialized
            && !self.bots.iter().any(|bot| legacy_coordinator(bot, &folder))
        {
            return Ok(());
        }
        self.transaction(|current| current.install_capterm_bot(&folder))
    }

    fn install_capterm_bot(&mut self, folder: &Path) -> Result<()> {
        if !self.capterm_bot_permissions_migrated {
            let folder = folder.to_str().context("CapTerm 助手目录不是 UTF-8")?;
            for bot in &mut self.bots {
                if bot.profile_id == LOCAL_PROFILE
                    && same_project_directory(LOCAL_PROFILE, &bot.working_dir, folder)
                    && bot.coordination_only == Some(true)
                {
                    bot.coordination_only = Some(false);
                }
            }
            self.capterm_bot_permissions_migrated = true;
        }
        if let Some(bot) = self
            .bots
            .iter_mut()
            .find(|bot| legacy_coordinator(bot, folder))
        {
            bot.coordination_only = Some(false);
        }
        // Check again under the store write lock in case another window just installed it.
        if self.capterm_bot_initialized {
            return Ok(());
        }
        let working_dir = folder.to_str().context("CapTerm 助手目录不是 UTF-8")?;
        for &(relative, content) in FILES {
            let path = folder.join(relative);
            if path.try_exists()? {
                ensure!(
                    path.symlink_metadata()?.is_file(),
                    "{} 必须是普通文件",
                    path.display()
                );
                continue;
            }
            let parent = path.parent().unwrap();
            fs::create_dir_all(parent)?;
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            file.write_all(content.as_bytes())?;
            file.persist_noclobber(&path)
                .with_context(|| format!("安装内置助手文件 {}", path.display()))?;
        }
        // Older app versions may have saved the assistant without the migration flag.
        if !self.bots.iter().any(|bot| {
            bot.profile_id == LOCAL_PROFILE
                && same_project_directory(LOCAL_PROFILE, &bot.working_dir, working_dir)
        }) {
            let mut name = NAME.to_owned();
            for n in 2.. {
                if !self
                    .bots
                    .iter()
                    .any(|bot| bot.name.eq_ignore_ascii_case(&name))
                {
                    break;
                }
                name = format!("{NAME}-{n}");
            }
            self.save_definition(BotDefinition {
                id: String::new(),
                name,
                role: "Bot 配置与协作".into(),
                description: "使用 capterm-bots 注册和配置助手、编写 BOTS.md 和 BOT.md，规划本机与 SSH 成员的分工与交接。".into(),
                profile_id: LOCAL_PROFILE.into(),
                working_dir: working_dir.to_owned(),
                coordination_only: Some(false),
                workspace_mode: workspace::WorkspaceMode::Project,
                cli: BotCli::Codex,
                color: String::new(),
                avatar: None,
                hidden: false,
                visible_project_id: None,
                default_model: String::new(),
                executable: String::new(),
                project_subdirectory: String::new(),
                workspace_read_only: false,
                bypass_permissions: false,
            })?;
        }
        self.capterm_bot_initialized = true;
        Ok(())
    }
}

fn legacy_coordinator(bot: &BotDefinition, folder: &Path) -> bool {
    bot.coordination_only.is_none()
        && bot.profile_id == LOCAL_PROFILE
        && bot.workspace_mode == workspace::WorkspaceMode::Project
        && folder
            .to_str()
            .is_some_and(|path| same_project_directory(LOCAL_PROFILE, &bot.working_dir, path))
}
