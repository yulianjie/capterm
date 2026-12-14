use super::{MainTurn, TurnEvent, TurnEventKind};

impl MainTurn {
    pub(crate) fn coordinator_checkpoint(&self) -> Option<&TurnEvent> {
        let event = self.events.iter().rev().find(|event| {
            matches!(
                event.kind,
                TurnEventKind::CoordinatorPending
                    | TurnEventKind::CoordinatorPaused
                    | TurnEventKind::CoordinatorUnconfirmed
                    | TurnEventKind::CoordinatorResolved
                    | TurnEventKind::Stop
            )
        })?;
        (!matches!(
            event.kind,
            TurnEventKind::CoordinatorResolved | TurnEventKind::Stop
        ))
        .then_some(event)
    }

    pub(crate) fn begin_coordinator_decision(&mut self) {
        if self
            .coordinator_checkpoint()
            .is_none_or(|event| event.kind != TurnEventKind::CoordinatorPending)
        {
            self.coordinator_event(TurnEventKind::CoordinatorPending, String::new());
        }
    }

    pub(crate) fn pause_coordinator_decision(&mut self, unknown: bool, detail: String) {
        let kind = if unknown {
            TurnEventKind::CoordinatorUnconfirmed
        } else {
            TurnEventKind::CoordinatorPaused
        };
        self.coordinator_event(kind, detail);
    }

    pub(crate) fn complete_coordinator_decision(&mut self, rules_digest: Option<&str>) {
        if let Some(digest) = rules_digest
            && self.project_rules_digest() != Some(digest)
        {
            self.coordinator_event(TurnEventKind::ProjectRules, digest.to_owned());
        }
        if self.coordinator_checkpoint().is_some() {
            self.coordinator_event(TurnEventKind::CoordinatorResolved, String::new());
        }
    }

    pub(crate) fn project_rules_digest(&self) -> Option<&str> {
        self.events
            .iter()
            .rev()
            .find(|event| event.kind == TurnEventKind::ProjectRules)
            .map(|event| event.message.as_str())
    }

    fn coordinator_event(&mut self, kind: TurnEventKind, message: String) {
        self.events.push(TurnEvent {
            proposal_id: None,
            kind,
            at: crate::config::sync_time(),
            message,
            task_id: None,
        });
    }
}

impl TurnEventKind {
    pub(crate) fn visible(self) -> bool {
        !matches!(
            self,
            Self::CoordinatorPending | Self::CoordinatorResolved | Self::ProjectRules
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn coordinator_checkpoint_and_project_rules_survive_serialization() -> anyhow::Result<()> {
        let mut turn: MainTurn = serde_json::from_value(json!({
            "id":"round", "prompt":"review", "status":"running", "started_at":1
        }))?;
        assert!(turn.coordinator_checkpoint().is_none());
        turn.begin_coordinator_decision();
        turn.begin_coordinator_decision();
        assert_eq!(turn.events.len(), 1);
        turn.pause_coordinator_decision(true, "connection dropped".into());
        turn.record_event("worker finished".into(), None);
        let mut persisted: MainTurn = serde_json::from_slice(&serde_json::to_vec(&turn)?)?;
        let pending = persisted.coordinator_checkpoint().unwrap();
        assert_eq!(pending.kind, TurnEventKind::CoordinatorUnconfirmed);
        assert_eq!(pending.message, "connection dropped");
        persisted.begin_coordinator_decision();
        assert_eq!(
            persisted.coordinator_checkpoint().unwrap().kind,
            TurnEventKind::CoordinatorPending
        );
        persisted.complete_coordinator_decision(Some("rules-v2"));
        assert!(persisted.coordinator_checkpoint().is_none());
        assert_eq!(persisted.project_rules_digest(), Some("rules-v2"));
        persisted.complete_coordinator_decision(None);
        assert_eq!(persisted.project_rules_digest(), Some("rules-v2"));
        Ok(())
    }
}
