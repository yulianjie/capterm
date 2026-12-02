use gpui_kit::{App, Context, EntityInputHandler, Focusable, Window};

use super::{Phase, Session, Tab, Workbench};
use crate::local::LocalShell;

const COMPLETION_LIMIT: usize = 4;
const UNIX_COMMANDS: &[&str] = &[
    "cd",
    "ls",
    "pwd",
    "cat",
    "less",
    "grep",
    "find",
    "head",
    "tail",
    "mkdir",
    "cp",
    "mv",
    "chmod",
    "du",
    "df",
    "ps",
    "top",
    "ip",
    "ping",
    "curl",
    "ssh",
    "git",
    "git status",
    "git log",
    "git diff",
    "docker",
    "docker ps",
    "systemctl",
    "journalctl",
    "python3",
];
const POWERSHELL_COMMANDS: &[&str] = &[
    "cd",
    "ls",
    "pwd",
    "Get-ChildItem",
    "Get-Content",
    "Get-Command",
    "Get-Location",
    "Get-Process",
    "Get-Service",
    "Get-Help",
    "Set-Location",
    "Select-String",
    "Where-Object",
    "Write-Output",
    "Test-Path",
    "Copy-Item",
    "Move-Item",
    "New-Item",
    "git",
    "git status",
];
const CMD_COMMANDS: &[&str] = &[
    "cd",
    "dir",
    "echo",
    "type",
    "findstr",
    "mkdir",
    "copy",
    "move",
    "where",
    "path",
    "set",
    "ipconfig",
    "ping",
    "tracert",
    "tasklist",
    "git",
    "git status",
];

impl Tab {
    pub(super) fn sender_expanded(&self, cx: &App) -> bool {
        self.sender_override
            .unwrap_or_else(|| !self.terminal.read(cx).raw())
    }

    pub(super) fn sender_completions(&self, snippets: &[String], cx: &App) -> Vec<String> {
        let terminal = self.terminal.read(cx);
        if self.phase != Phase::Connected
            || self.completion_dismissed
            || self
                .paste_mode
                .unwrap_or_else(|| terminal.agent_name().is_some())
        {
            return Vec::new();
        }
        let draft = self.draft.read(cx);
        let selection = draft.selected_range();
        let value = draft.value();
        if !selection.is_empty() || selection.end != value.len() || value.contains(['\r', '\n']) {
            return Vec::new();
        }
        let (commands, ignore_case) = match self.session {
            Session::Local(LocalShell::PowerShell) => (POWERSHELL_COMMANDS, true),
            Session::Local(LocalShell::CommandPrompt) => (CMD_COMMANDS, true),
            Session::Telnet(_) => (&[][..], false),
            Session::Ssh(_) | Session::Local(LocalShell::Wsl | LocalShell::Default) => {
                (UNIX_COMMANDS, false)
            }
        };
        let history = self.command_history.borrow();
        let candidates = history
            .iter()
            .chain(snippets)
            .map(String::as_str)
            .chain(commands.iter().copied());
        matching_commands(value.trim_start(), candidates, ignore_case)
    }
}

impl Workbench {
    pub(super) fn accept_sender_completion(
        &mut self,
        wanted: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let Some(command) = tab
            .sender_completions(&self.settings.snippets, cx)
            .into_iter()
            .find(|command| wanted.is_none_or(|wanted| command == wanted))
        else {
            return false;
        };
        let draft = tab.draft.clone();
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
        let Some(tab) = self.active_tab() else {
            return false;
        };
        if tab
            .sender_completions(&self.settings.snippets, cx)
            .is_empty()
            || tab.draft.update(cx, |draft, cx| {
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

fn matching_commands<'a>(
    prefix: &str,
    candidates: impl Iterator<Item = &'a str>,
    ignore_case: bool,
) -> Vec<String> {
    if prefix.is_empty() {
        return Vec::new();
    }
    let equal = |a: &str, b: &str| a == b || (ignore_case && a.eq_ignore_ascii_case(b));
    let mut matches: Vec<String> = Vec::new();
    for command in candidates {
        if command.len() > prefix.len()
            && command
                .get(..prefix.len())
                .is_some_and(|start| equal(start, prefix))
            && !command.chars().any(char::is_control)
            && !matches.iter().any(|existing| equal(existing, command))
        {
            matches.push(command.to_owned());
        }
        if matches.len() == COMPLETION_LIMIT {
            break;
        }
    }
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completions_keep_order_and_skip_duplicates_and_multiline_commands() {
        let candidates = [
            "git log",
            "git",
            "git\nstatus",
            "git log",
            "git status",
            "git diff",
        ];
        assert_eq!(
            matching_commands("git", candidates.into_iter(), false),
            ["git log", "git status", "git diff"]
        );
        assert_eq!(
            matching_commands("get-c", POWERSHELL_COMMANDS.iter().copied(), true),
            ["Get-ChildItem", "Get-Content", "Get-Command"]
        );
        assert_eq!(
            matching_commands("搜", ["搜 文件", "搜索", "命令"].into_iter(), false),
            ["搜 文件", "搜索"]
        );
    }
}
