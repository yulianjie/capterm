use super::{
    BotCli, BotConversation, BotProject, BotRunStatus, BotStore, CoordinatorUsage, LOCAL_PROFILE,
    board::TaskStatus, is_default_project,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct NativeCoordinatorThread {
    pub(crate) id: String,
    pub(super) binding: String,
    pub(super) used_account_default: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pi_session_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) opencode_created_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) dsh_session_binding: Option<String>,
}

pub(crate) struct NativeCoordinatorStart {
    pub(crate) previous: Option<NativeCoordinatorThread>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum NativeCoordinator {
    InFlight {
        turn: String,
        configuration: String,
    },
    Ready {
        turn: String,
        configuration: String,
        thread: NativeCoordinatorThread,
    },
}

impl NativeCoordinator {
    fn turn(&self) -> &str {
        match self {
            Self::InFlight { turn, .. } | Self::Ready { turn, .. } => turn,
        }
    }

    fn configuration(&self) -> &str {
        match self {
            Self::InFlight { configuration, .. } | Self::Ready { configuration, .. } => {
                configuration
            }
        }
    }

    fn status(&self) -> BotRunStatus {
        match self {
            Self::InFlight { .. } => BotRunStatus::Running,
            Self::Ready { .. } => BotRunStatus::Succeeded,
        }
    }
}

impl BotConversation {
    // A group can have many independent worker sessions. Only the coordinator
    // represents the conversation itself. A DM uses its own assistant's CLI.
    pub(crate) fn native_session_id(&self) -> Option<&str> {
        if let Some(bot) = &self.direct_bot_id {
            return self
                .runs
                .iter()
                .rev()
                .find(|run| &run.bot_id == bot)?
                .native_session_id();
        }
        match self.native_coordinator.as_ref()? {
            NativeCoordinator::Ready { thread, .. } => Some(&thread.id),
            NativeCoordinator::InFlight { .. } => None,
        }
    }

    fn native_coordinator_configuration(&self, projects: &[BotProject]) -> Result<Option<String>> {
        if self.archived || self.direct_bot_id.is_some() {
            return Ok(None);
        }
        let (profile, directory) = if is_default_project(&self.project_id) {
            (self.coordinator.profile_id(), &self.working_dir)
        } else {
            let Some(project) = projects
                .iter()
                .find(|project| project.id == self.project_id)
            else {
                return Ok(None);
            };
            (project.profile_id.clone(), &project.working_dir)
        };
        if self.coordinator.cli == Some(BotCli::Custom) {
            return Ok(None);
        }
        let local_configuration = (
            &self.project_id,
            &self.coordinator,
            &self.instructions,
            directory,
        );
        let configuration = if profile == LOCAL_PROFILE {
            serde_json::to_vec(&local_configuration)?
        } else {
            serde_json::to_vec(&(profile, local_configuration))?
        };
        Ok(Some(hex::encode(Sha256::digest(configuration))))
    }

    fn coordinator_only_turn(&self, turn: &str, status: BotRunStatus) -> bool {
        self.turns
            .last()
            .is_some_and(|last| last.id == turn && last.status == status && !last.has_steering())
            && !self
                .turns
                .iter()
                .any(|item| item.id != turn && item.status.is_running())
            && !self
                .runs
                .iter()
                .any(|run| run.status.is_running() || run.turn_id.as_deref() == Some(turn))
            && !self.tasks.iter().any(|task| {
                task.turn_id == turn
                    || task.status.is_active()
                    || task.status == TaskStatus::WaitingUser
            })
            && self.pending_delegations.is_empty()
    }

    pub(super) fn interrupt_native_coordinator(&mut self) -> Option<String> {
        if matches!(
            self.native_coordinator,
            Some(NativeCoordinator::InFlight { .. })
        ) {
            return self
                .native_coordinator
                .take()
                .map(|state| state.turn().to_owned());
        }
        None
    }
}

impl BotStore {
    pub(crate) fn native_coordinator_workspace(&self, room: &str) -> Result<PathBuf> {
        Ok(self
            .persistence
            .as_ref()
            .context("Bot 工作台尚未打开")?
            .directory
            .join("bot-coordinator-workspaces")
            .join(hex::encode(Sha256::digest(room.as_bytes()))))
    }

    // Called before appending a new turn, while holding the same store lock.
    pub(crate) fn begin_native_coordinator(
        &mut self,
        room: &str,
        turn: &str,
        ordinary: bool,
    ) -> Result<Option<NativeCoordinatorStart>> {
        let room = self
            .conversations
            .iter_mut()
            .find(|r| r.id == room)
            .context("找不到该会话。")?;
        let previous = room.native_coordinator.take();
        if !ordinary
            || Self::room_is_running(room)
            || room
                .tasks
                .iter()
                .any(|task| task.status.is_active() || task.status == TaskStatus::WaitingUser)
            || !room.pending_delegations.is_empty()
        {
            return Ok(None);
        }
        let Some(configuration) = room.native_coordinator_configuration(&self.projects)? else {
            return Ok(None);
        };
        let thread = match previous {
            Some(NativeCoordinator::Ready {
                turn,
                configuration: old,
                thread,
            }) if old == configuration
                && room.coordinator_only_turn(&turn, BotRunStatus::Succeeded) =>
            {
                Some(thread)
            }
            _ => None,
        };
        room.native_coordinator = Some(NativeCoordinator::InFlight {
            turn: turn.to_owned(),
            configuration,
        });
        Ok(Some(NativeCoordinatorStart { previous: thread }))
    }

    pub(crate) fn complete_coordinator_reply(
        &mut self,
        room: &str,
        turn: &str,
        status: BotRunStatus,
        detail: String,
        reply: String,
        usage: CoordinatorUsage,
        thread: Option<NativeCoordinatorThread>,
    ) -> Result<()> {
        let room = self
            .conversations
            .iter_mut()
            .find(|r| r.id == room)
            .context("找不到该会话。")?;
        let entry = room.turn_mut(turn).context("对话轮次已不存在。")?;
        ensure!(entry.status.is_running(), "此轮对话已结束。");
        entry.status = status;
        entry.finished_at = Some(crate::config::sync_time());
        entry.detail = detail;
        entry.reply = reply;
        room.last_coordinator_usage = Some(usage);
        if room
            .native_coordinator
            .as_ref()
            .is_some_and(|state| state.turn() == turn)
        {
            let state = room.native_coordinator.take();
            if let (Some(NativeCoordinator::InFlight { configuration, .. }), Some(thread)) =
                (state, thread)
                && status == BotRunStatus::Succeeded
                && room.coordinator_only_turn(turn, status)
            {
                room.native_coordinator = Some(NativeCoordinator::Ready {
                    turn: turn.to_owned(),
                    configuration,
                    thread,
                });
            }
        }
        Ok(())
    }

    pub(super) fn reconcile_native_coordinators(&mut self) -> Result<bool> {
        let mut changed = false;
        for room in &mut self.conversations {
            let Some(state) = &room.native_coordinator else {
                continue;
            };
            if !room.coordinator_only_turn(state.turn(), state.status())
                || room
                    .native_coordinator_configuration(&self.projects)?
                    .as_deref()
                    != Some(state.configuration())
            {
                room.native_coordinator = None;
                changed = true;
            }
        }
        Ok(changed)
    }
}
