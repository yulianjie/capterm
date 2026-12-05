use gpui_kit::{App, Context, EntityInputHandler, Focusable, Window};

use super::{Phase, Session, Tab, Workbench};
use crate::local::LocalShell;
use crate::terminal::completion::{Shell, sender_suggestions};

pub(super) fn completion_shell(session: &Session) -> Shell {
    match session {
        Session::Local(LocalShell::PowerShell) => Shell::PowerShell,
        Session::Local(LocalShell::CommandPrompt) => Shell::Cmd,
        Session::Telnet(_) | Session::Vnc(_) => Shell::Other,
        Session::Ssh(_) | Session::Local(LocalShell::Wsl | LocalShell::Default) => Shell::Unix,
    }
}

impl Tab {
    pub(super) fn sender_expanded(&self, cx: &App) -> bool {
        self.terminal().is_some_and(|terminal| {
            self.sender_override
                .unwrap_or_else(|| !terminal.read(cx).raw())
        })
    }

    pub(super) fn sender_completions(&self, snippets: &[String], cx: &App) -> Vec<String> {
        let Some(shell) = self.shell() else {
            return Vec::new();
        };
        let terminal = shell.terminal.read(cx);
        if self.phase != Phase::Connected
            || self.completion_dismissed
            || self
                .paste_mode
                .unwrap_or_else(|| terminal.agent_name().is_some())
        {
            return Vec::new();
        }
        let draft = shell.draft.read(cx);
        let selection = draft.selected_range();
        let value = draft.value();
        if !selection.is_empty() || selection.end != value.len() || value.contains(['\r', '\n']) {
            return Vec::new();
        }
        sender_suggestions(
            completion_shell(&self.session),
            &value,
            &self.command_history.borrow(),
            snippets,
        )
    }
}

impl Workbench {
    pub(super) fn accept_sender_completion(
        &mut self,
        wanted: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self
            .active_tab()
            .filter(|_| self.settings.terminal_auto_completion)
        else {
            return false;
        };
        let Some(command) = tab
            .sender_completions(&self.settings.snippets, cx)
            .into_iter()
            .find(|command| wanted.is_none_or(|wanted| command == wanted))
        else {
            return false;
        };
        let Some(draft) = tab.draft().cloned() else {
            return false;
        };
        let accepted = draft.update(cx, |draft, cx| {
            if draft.marked_text_range(window, cx).is_some() {
                return false;
            }
            let value = draft.value();
            let indent = value.len() - value.trim_start().len();
            draft.insert(&command[value.len() - indent..], window, cx);
            draft.focus_handle(cx).focus(window, cx);
            true
        });
        if accepted {
            cx.notify();
        }
        accepted
    }

    pub(super) fn dismiss_sender_completions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self
            .active_tab()
            .filter(|_| self.settings.terminal_auto_completion)
        else {
            return false;
        };
        let Some(draft) = tab.draft() else {
            return false;
        };
        if tab
            .sender_completions(&self.settings.snippets, cx)
            .is_empty()
            || draft.update(cx, |draft, cx| {
                draft.marked_text_range(window, cx).is_some()
            })
        {
            return false;
        }
        if let Some(tab) = self.active.and_then(|id| self.tab_mut(id)) {
            tab.completion_dismissed = true;
        }
        cx.notify();
        true
    }
}
