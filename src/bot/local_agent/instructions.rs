//! Project collaboration rules and each worker's own instructions have
//! different origins. Never discover a worker file by walking the project.
use std::{collections::BTreeMap, sync::Arc};

use super::*;
use crate::bot::{LOCAL_PROFILE, shell_path};
use tokio::task::JoinSet;

#[derive(Clone, Copy)]
enum RuleFile {
    Project,
    Assistant,
}

impl RuleFile {
    fn name(self) -> &'static str {
        match self {
            Self::Project => "BOTS.md",
            Self::Assistant => "BOT.md",
        }
    }

    async fn read(
        self,
        directory: &str,
        distro: Option<&str>,
        connection: Option<&Connection>,
    ) -> Result<Option<String>> {
        let name = self.name();
        let bytes = if connection.is_some() || distro.is_some() {
            let dir = shell_path(directory, true);
            let path = shell_path(&format!("{}/{name}", directory.trim_end_matches('/')), true);
            // Check and read on the guest. In particular "~" refers to its user.
            let script = format!(
                "test -d {dir} && test -x {dir} || exit 45; test ! -L {path} || exit 46; test -e {path} || exit 44; test -f {path} || exit 46; exec head -c {} < {path}",
                MAX_AGENT_FILE_BYTES + 1
            );
            let (exit, bytes) = if let Some(connection) = connection {
                remote::read_rule_file(connection, &script, MAX_AGENT_FILE_BYTES + 1).await?
            } else {
                let (_keep, mut cancel) = oneshot::channel();
                let (exit, bytes, _) = wsl::capture(
                    distro.context("未指定 WSL 发行版")?,
                    &script,
                    &[],
                    &mut cancel,
                    Duration::from_secs(22),
                    MAX_AGENT_FILE_BYTES + 1,
                )
                .await?;
                (exit, bytes)
            };
            match exit {
                TaskExit::Exited(44) => return Ok(None),
                TaskExit::Exited(45) => bail!("无法访问 {name} 所在目录 {directory}"),
                TaskExit::Exited(46) => bail!("{name} 必须是普通文件"),
                TaskExit::Exited(0) => bytes,
                other => bail!("无法读取 {name}（{other:?}）"),
            }
        } else {
            let dir = crate::folder_picker::local_path(directory)?;
            ensure!(fs::metadata(&dir).await?.is_dir(), "{name} 所在目录无效");
            let path = dir.join(name);
            match fs::symlink_metadata(&path).await {
                Ok(meta) => ensure!(meta.is_file(), "{name} 必须是普通文件"),
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error).with_context(|| format!("无法检查 {name}")),
            }
            let file = fs::File::open(&path).await?;
            read_limited(file, MAX_AGENT_FILE_BYTES)
                .await
                .with_context(|| format!("{name} 超过 24 KiB 或无法读取"))?
        };
        ensure!(bytes.len() <= MAX_AGENT_FILE_BYTES, "{name} 超过 24 KiB");
        let raw = std::str::from_utf8(&bytes).with_context(|| format!("{name} 必须是 UTF-8"))?;
        let text = raw.trim_start_matches('\u{feff}');
        ensure!(!text.contains('\0'), "{name} 含有无效字符");
        Ok((!text.trim().is_empty()).then(|| text.to_owned()))
    }
}

pub(crate) async fn read_project_instructions(
    choice: &CoordinatorChoice,
    connection: Option<&Connection>,
    working_dir: &str,
) -> Result<Option<String>> {
    if working_dir.is_empty() {
        return Ok(None);
    }
    RuleFile::Project
        .read(working_dir, choice.distribution.as_deref(), connection)
        .await
        .with_context(|| format!("无法读取项目目录 {working_dir} 中的 BOTS.md"))
}

pub(crate) async fn read_bot_instructions(
    profile: &str,
    directory: &str,
    connection: Option<&Connection>,
) -> Result<Option<String>> {
    ensure!(
        super::super::on_device(profile) == connection.is_none(),
        "BOT.md 所在执行环境未连接或不匹配"
    );
    let distro = wsl::distribution(profile);
    ensure!(
        profile == LOCAL_PROFILE || distro.is_some() || connection.is_some(),
        "无法识别助手执行环境"
    );
    RuleFile::Assistant
        .read(directory, distro, connection)
        .await
        .with_context(|| format!("无法读取助手目录 {directory} 中的 BOT.md"))
}

pub(crate) struct AssistantSource {
    pub(crate) bot_id: String,
    pub(crate) profile: String,
    pub(crate) directory: String,
    pub(crate) connection: Option<Arc<Connection>>,
}

/// Read once per distinct host and directory for this decision. The coordinator
/// uses short role descriptions; only the selected worker gets its full file.
pub(crate) async fn load_assistant_profiles(
    bots: &mut [CoordinatorBot],
    sources: Vec<AssistantSource>,
    project_profile: &str,
    project_connection: Option<&Arc<Connection>>,
) -> Result<()> {
    let mut groups = BTreeMap::new();
    for source in sources {
        let connection = if source.profile == project_profile {
            project_connection.cloned().or(source.connection)
        } else {
            source.connection
        };
        // Listing candidates must not open all unrelated SSH hosts or prompt
        // for their credentials. Dispatch re-reads the selected member's file.
        if !super::super::on_device(&source.profile) && connection.is_none() {
            continue;
        }
        let (_, members) = groups
            .entry((source.profile, source.directory))
            .or_insert_with(|| (connection, Vec::new()));
        members.push(source.bot_id);
    }
    let quota = (24 * 1024 / bots.len().max(1)).min(1536);
    let mut reads = JoinSet::new();
    let mut pending = groups.into_iter();
    loop {
        while reads.len() < 4 {
            let Some(((profile, directory), (connection, members))) = pending.next() else {
                break;
            };
            reads.spawn(async move {
                let rules =
                    read_bot_instructions(&profile, &directory, connection.as_deref()).await;
                (members, rules)
            });
        }
        let Some(result) = reads.join_next().await else {
            break;
        };
        let (members, rules) = result.context("读取助手配置的任务中断")?;
        for bot in bots.iter_mut().filter(|bot| members.contains(&bot.id)) {
            match &rules {
                Ok(Some(text)) => {
                    let excerpt = excerpt_head(text.trim(), quota);
                    bot.profile.push_str("\nBOT.md (current assistant role, overrides older profile text within project scope):\n");
                    bot.profile.push_str(&excerpt);
                    bot.needs_project_rule = false;
                }
                Ok(None) => {}
                Err(_) => {
                    // A broken file affects this candidate only. A direct
                    // assignment will show the exact error before launching.
                    bot.profile.push_str(
                        "\nBOT.md unavailable. Configuration must be fixed before launch.",
                    );
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn assistant_role_is_scoped_bounded_and_eligible_without_a_description() -> Result<()> {
        let root = tempfile::tempdir()?;
        let folder = root.path().to_str().unwrap();
        let source = || AssistantSource {
            bot_id: "k".into(),
            profile: LOCAL_PROFILE.into(),
            directory: folder.to_owned(),
            connection: None,
        };
        let roster = || {
            vec![
                CoordinatorBot {
                    needs_project_rule: true,
                    id: "k".into(),
                    name: "K".into(),
                    profile: "local".into(),
                },
                CoordinatorBot {
                    needs_project_rule: true,
                    id: "r".into(),
                    name: "R".into(),
                    profile: "other".into(),
                },
            ]
        };
        fs::write(root.path().join("BOTS.md"), "project rules").await?;
        let mut bots = roster();
        load_assistant_profiles(&mut bots, vec![source()], LOCAL_PROFILE, None).await?;
        assert!(bots[0].needs_project_rule && !bots[0].profile.contains("project rules"));
        fs::write(
            root.path().join("BOT.md"),
            format!("\u{feff}核对离线证据{}tail", "审".repeat(1200)),
        )
        .await?;
        load_assistant_profiles(&mut bots, vec![source()], LOCAL_PROFILE, None).await?;
        assert!(!bots[0].needs_project_rule && bots[0].profile.contains("核对离线证据"));
        assert!(!bots[0].profile.contains("tail"));
        assert!(bots[1].needs_project_rule && !bots[1].profile.contains("核对离线证据"));
        assert!(
            read_bot_instructions(LOCAL_PROFILE, folder, None)
                .await?
                .unwrap()
                .ends_with("tail")
        );
        assert!(
            read_bot_instructions("unconnected-ssh", folder, None)
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn optional_personal_file_rejects_malformed_inputs_and_never_walks_to_parent()
    -> Result<()> {
        let root = tempfile::tempdir()?;
        let own = root.path().join("child");
        fs::create_dir(&own).await?;
        fs::write(root.path().join("BOT.md"), "parent").await?;
        let file = own.join("BOT.md");
        let read = || read_bot_instructions(LOCAL_PROFILE, own.to_str().unwrap(), None);
        assert!(read().await?.is_none());
        fs::write(&file, "\u{feff}  ").await?;
        assert!(read().await?.is_none());
        for invalid in [vec![0xff], vec![0], vec![b'x'; MAX_AGENT_FILE_BYTES + 1]] {
            fs::write(&file, invalid).await?;
            assert!(read().await.is_err());
        }
        fs::remove_file(&file).await?;
        fs::create_dir(&file).await?;
        assert!(read().await.is_err());
        Ok(())
    }
}
