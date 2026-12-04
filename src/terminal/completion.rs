use std::collections::VecDeque;

const LIMIT: usize = 6;
const HISTORY_LIMIT: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shell {
    Unix,
    PowerShell,
    Cmd,
    Other,
}

#[derive(Clone, Copy)]
pub(super) enum Source {
    Command,
    History,
    Snippet,
}

impl Source {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Command => "命令",
            Self::History => "历史",
            Self::Snippet => "片段",
        }
    }
}

pub(super) struct Candidate {
    pub(super) text: String,
    pub(super) insert: String,
    pub(super) source: Source,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ShellInput {
    pub(super) prompt: u64,
    pub(super) before: String,
    pub(super) after: String,
}

pub(super) struct Completion {
    pub(super) shell: Option<Shell>,
    snippets: Vec<String>,
    history: VecDeque<String>,
    expected: Option<ShellInput>,
    pub(super) selected: Option<usize>,
    history_only: bool,
    dismissed: bool,
}

impl Completion {
    pub(super) fn new() -> Self {
        Self {
            shell: None,
            snippets: Vec::new(),
            history: VecDeque::new(),
            expected: None,
            selected: None,
            history_only: false,
            dismissed: false,
        }
    }

    pub(super) fn configure(&mut self, shell: Option<Shell>, snippets: &[String]) {
        if self.shell != shell || self.snippets != snippets {
            self.clear();
            self.shell = shell;
            self.snippets = snippets.to_vec();
        }
    }

    pub(super) fn clear(&mut self) {
        self.expected = None;
        self.selected = None;
        self.history_only = false;
        self.dismissed = false;
    }

    pub(super) fn dismiss(&mut self) {
        self.selected = None;
        self.dismissed = true;
    }

    pub(super) fn submitted(&mut self, input: &ShellInput) {
        if self.expected.as_ref() != Some(input) {
            return;
        }
        let line = format!("{}{}", input.before, input.after);
        let line = line.trim();
        if !line.is_empty() && !line.chars().any(char::is_control) {
            self.history.retain(|old| old != line);
            self.history.push_front(line.to_owned());
            self.history.truncate(HISTORY_LIMIT);
        }
    }

    pub(super) fn edit(&mut self, input: Option<ShellInput>, bytes: &[u8]) {
        let Some(mut line) = self.start_edit(input) else {
            return;
        };
        match bytes {
            [0x08 | 0x7f] if !line.before.is_empty() => {
                line.before.pop();
            }
            _ => match std::str::from_utf8(bytes) {
                Ok(text) if !text.chars().any(char::is_control) => line.before.push_str(text),
                _ => return,
            },
        }
        if line.before.len() <= 1024 {
            self.expected = Some(line);
        }
    }

    pub(super) fn move_cursor(&mut self, input: Option<ShellInput>, left: bool) {
        let Some(mut line) = self.start_edit(input) else {
            return;
        };
        if left {
            if let Some(ch) = line.before.pop() {
                line.after.insert(0, ch);
            }
        } else if let Some(ch) = line.after.chars().next() {
            line.before.push(ch);
            line.after.drain(..ch.len_utf8());
        }
        self.expected = Some(line);
    }

    fn start_edit(&mut self, input: Option<ShellInput>) -> Option<ShellInput> {
        let expected = self.expected.take();
        self.clear();
        input.map(|input| {
            expected
                .filter(|old| old.prompt == input.prompt)
                .unwrap_or(input)
        })
    }

    pub(super) fn open_history(&mut self, input: &ShellInput) -> bool {
        // A key can arrive while an earlier edit is still waiting for the shell to echo it.
        if self
            .expected
            .as_ref()
            .is_some_and(|expected| expected != input)
            || suggestions(
                self.shell.unwrap_or(Shell::Other),
                input,
                &self.history,
                &[],
                true,
            )
            .is_empty()
        {
            return false;
        }
        self.clear();
        self.expected = Some(input.clone());
        self.history_only = true;
        true
    }

    pub(super) fn candidates(&self, input: &ShellInput) -> Vec<Candidate> {
        if self.dismissed || self.expected.as_ref() != Some(input) {
            return Vec::new();
        }
        self.shell.map_or_else(Vec::new, |shell| {
            suggestions(
                shell,
                input,
                &self.history,
                &self.snippets,
                self.history_only,
            )
        })
    }
}

pub(crate) fn sender_suggestions(
    shell: Shell,
    prefix: &str,
    history: &VecDeque<String>,
    snippets: &[String],
) -> Vec<String> {
    suggestions(
        shell,
        &ShellInput {
            prompt: 0,
            before: prefix.to_owned(),
            after: String::new(),
        },
        history,
        snippets,
        false,
    )
    .into_iter()
    .take(4)
    .map(|candidate| candidate.text)
    .collect()
}

fn suggestions(
    shell: Shell,
    input: &ShellInput,
    history: &VecDeque<String>,
    snippets: &[String],
    history_only: bool,
) -> Vec<Candidate> {
    let prefix = input.before.trim_start();
    if prefix.is_empty() && !history_only {
        return Vec::new();
    }
    let ignore_case = matches!(shell, Shell::PowerShell | Shell::Cmd);
    let equal = |a: &str, b: &str| a == b || ignore_case && a.eq_ignore_ascii_case(b);
    let commands = if history_only {
        Vec::new()
    } else {
        builtins(shell, prefix)
    };
    let snippets = if history_only { &[] } else { snippets };
    let mut matches: Vec<Candidate> = Vec::new();
    for (text, source) in history
        .iter()
        .map(|text| (text, Source::History))
        .chain(
            snippets
                .iter()
                .filter(|text| !text.contains("{{"))
                .map(|text| (text, Source::Snippet)),
        )
        .chain(commands.iter().map(|text| (text, Source::Command)))
    {
        let Some(rest) = text
            .get(prefix.len()..)
            .filter(|_| equal(&text[..prefix.len()], prefix))
        else {
            continue;
        };
        let Some(end) = rest.len().checked_sub(input.after.len()) else {
            continue;
        };
        let Some(insert) = rest
            .get(..end)
            .filter(|insert| !insert.is_empty() && equal(&rest[end..], &input.after))
        else {
            continue;
        };
        if !text.chars().any(char::is_control) && !matches.iter().any(|old| equal(&old.text, text))
        {
            matches.push(Candidate {
                text: text.clone(),
                insert: insert.to_owned(),
                source,
            });
        }
        if matches.len() == LIMIT {
            break;
        }
    }
    matches
}

fn builtins(shell: Shell, prefix: &str) -> Vec<String> {
    let commands = match shell {
        Shell::Unix => {
            "awk bash cat cd chmod cp curl cut df docker du echo env find git grep head ip journalctl kill less ln ls man mkdir mv ping ps pwd python python3 readlink rm rsync sed sh sort ssh stat sudo systemctl tail tar tee top touch tr uname uniq wc which xargs"
        }
        Shell::PowerShell => {
            "cd Clear-Host Copy-Item Get-ChildItem Get-Command Get-Content Get-Help Get-Item Get-Location Get-Process Get-Service git Invoke-RestMethod Invoke-WebRequest ls Move-Item New-Item pwd Remove-Item Select-Object Select-String Set-Location Sort-Object Test-Path Where-Object Write-Output"
        }
        Shell::Cmd => {
            "cd cls copy del dir echo findstr git ipconfig mkdir move path ping rmdir set taskkill tasklist tracert type where"
        }
        Shell::Other => "",
    };
    let Some((command, args)) = prefix.split_once(char::is_whitespace) else {
        return commands.split_whitespace().map(str::to_owned).collect();
    };
    if args.contains(['\'', '"', '|', ';', '&', '`', '<', '>']) {
        return Vec::new();
    }
    let command = if shell == Shell::Unix {
        command.to_owned()
    } else {
        command.to_ascii_lowercase()
    };
    let args = args.trim_start();
    let token = args
        .rsplit_once(char::is_whitespace)
        .map_or(args, |(_, last)| last);
    let base = &prefix[..prefix.len() - token.len()];
    let words = match (shell, command.as_str(), token.starts_with(['-', '/'])) {
        (Shell::Other, _, _) => "",
        (_, "git", true) => git_options(args.split_whitespace().next().unwrap_or_default()),
        (_, "git", false) if !args.contains(char::is_whitespace) => {
            "add branch checkout clone commit diff fetch init log merge pull push rebase remote reset restore show stash status switch tag worktree"
        }
        (Shell::Unix, "docker", false) if !args.contains(char::is_whitespace) => {
            "build compose exec images inspect logs ps pull push run start stop"
        }
        (Shell::Unix, "systemctl", false) if !args.contains(char::is_whitespace) => {
            "disable enable list-units reload restart start status stop"
        }
        (Shell::Unix, "ls", true) => {
            "-a -al -d -h -l -t --all --color=auto --directory --human-readable --reverse"
        }
        (Shell::Unix, "grep", true) => {
            "-E -F -i -n -r -v --color=auto --ignore-case --line-number --recursive"
        }
        (Shell::Unix, "find", true) => "-iname -maxdepth -mtime -name -print -size -type",
        (Shell::Unix, "curl", true) => {
            "-I -L -O -X --connect-timeout --fail --header --location --output --request --silent --verbose"
        }
        (Shell::Unix, "ip", false) if !args.contains(char::is_whitespace) => {
            "address link neigh route rule"
        }
        (Shell::Unix, "ssh", true) => "-A -F -i -J -L -o -p -R -v",
        (Shell::Unix, "head", true) => "-c -n --bytes --lines",
        (Shell::Unix, "tail", true) => "-c -f -n --bytes --follow --lines --retry",
        (Shell::Unix, "journalctl", true) => "-b -f -n -u --follow --since --unit --until",
        (Shell::PowerShell, "get-childitem", true) => {
            "-Directory -File -Filter -Force -LiteralPath -Name -Path -Recurse"
        }
        (Shell::PowerShell, "get-content", true) => {
            "-Encoding -LiteralPath -Path -Raw -Tail -TotalCount -Wait"
        }
        (Shell::PowerShell, "get-process", true) => "-Id -Name",
        (Shell::PowerShell, "get-service", true) => "-DisplayName -Name",
        (Shell::PowerShell, "select-string", true) => {
            "-CaseSensitive -Context -LiteralPath -Path -Pattern -SimpleMatch"
        }
        (Shell::Cmd, "dir", true) => "/A /B /D /L /O /P /Q /S /T /W /X",
        (Shell::Cmd, "ipconfig", true) => "/all /displaydns /flushdns /release /renew",
        (Shell::Cmd, "findstr", true) => "/B /C: /E /I /L /N /R /S /V /X",
        _ => "",
    };
    words
        .split_whitespace()
        .map(|word| format!("{base}{word}"))
        .collect()
}

fn git_options(command: &str) -> &'static str {
    match command {
        "branch" => "-a -d -r -v --all --delete --list --merged --remote --show-current",
        "checkout" => "-b --detach --force --track",
        "switch" => "-c --detach --force --track",
        "commit" => "-a -m --amend --no-edit --signoff",
        "diff" => "--cached --name-only --name-status --staged --stat --word-diff",
        "log" => "-n --all --decorate --graph --no-merges --oneline --stat",
        "pull" => "--autostash --ff-only --no-rebase --rebase",
        "push" => "-u --dry-run --force-with-lease --set-upstream --tags",
        "status" => "-b -s --branch --porcelain --short --untracked-files",
        _ if command.starts_with('-') => "-C -c --git-dir --help --no-pager --version --work-tree",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(before: &str, after: &str) -> ShellInput {
        ShellInput {
            prompt: 1,
            before: before.into(),
            after: after.into(),
        }
    }

    fn texts(shell: Shell, before: &str, history: &[&str]) -> Vec<String> {
        sender_suggestions(
            shell,
            before,
            &history.iter().map(|s| (*s).into()).collect(),
            &[],
        )
    }

    #[test]
    fn suggests_subcommands_and_options_by_shell_and_argument_position() {
        assert_eq!(
            texts(Shell::Unix, "git st", &[]),
            ["git stash", "git status"]
        );
        assert_eq!(
            texts(Shell::Unix, "git log --on", &[]),
            ["git log --oneline"]
        );
        assert_eq!(
            texts(Shell::Unix, "ls /tmp --hu", &[]),
            ["ls /tmp --human-readable"]
        );
        assert_eq!(texts(Shell::PowerShell, "get-item", &[]), [] as [&str; 0]);
        assert_eq!(
            texts(Shell::PowerShell, "get-childitem -rec", &[]),
            ["get-childitem -Recurse"]
        );
        assert_eq!(texts(Shell::Cmd, "ipconfig /ren", &[]), ["ipconfig /renew"]);
        assert_eq!(texts(Shell::Unix, "grep 'a -i", &[]), [] as [&str; 0]);
    }

    #[test]
    fn history_ranks_first_and_preserves_text_after_cursor() {
        let history = ["git log", "git\nstatus", "git log", "git status"].map(str::to_owned);
        let history = VecDeque::from(history);
        assert_eq!(
            sender_suggestions(Shell::Unix, "git l", &history, &[]),
            ["git log"]
        );
        let matches = suggestions(Shell::Unix, &line("git ", "us"), &history, &[], false);
        assert_eq!(matches[0].text, "git status");
        assert_eq!(matches[0].insert, "stat");
        assert!(matches!(matches[0].source, Source::History));
    }

    #[test]
    fn keeps_unicode_history_and_snippets_but_skips_controls_and_templates() {
        let history = ["搜 文件", "搜\n命令", "搜 文件"].map(str::to_owned);
        let snippets = ["搜索", "搜 {{query}}"].map(str::to_owned);
        assert_eq!(
            sender_suggestions(Shell::Unix, "搜", &history.into(), &snippets),
            ["搜 文件", "搜索"]
        );
    }

    #[test]
    fn waits_for_all_quickly_typed_text_to_be_echoed() {
        let mut state = Completion::new();
        state.configure(Some(Shell::Unix), &[]);
        state.edit(Some(line("", "")), b"g");
        state.edit(Some(line("", "")), b"i");
        assert!(state.candidates(&line("g", "")).is_empty());
        assert_eq!(state.candidates(&line("gi", ""))[0].insert, "t");
        state.submitted(&line("gi", ""));
        state.clear();
        assert!(state.open_history(&line("", "")));
        assert_eq!(state.candidates(&line("", ""))[0].text, "gi");
        state.dismiss();
        assert!(state.candidates(&line("", "")).is_empty());
    }
}
