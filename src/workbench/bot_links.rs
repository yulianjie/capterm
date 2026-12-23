//! Resolve Markdown file destinations in the environment that produced them.

use std::{path::PathBuf, sync::Arc};

use super::{Phase, Session, Workbench};
use crate::{
    bot::{BotConversation, BotRun, DEFAULT_PROJECT_ID, LOCAL_PROFILE},
    local::LocalShell,
};
use gpui_kit::component::input::Position;
use gpui_kit::{Context, Window};
use percent_encoding::percent_decode_str;
use reqwest::Url;
use std::time::Duration;

#[derive(Clone)]
pub(super) struct LinkOrigin {
    pub profile: String,
    pub directory: String,
}

impl Workbench {
    pub(super) fn bot_link_error(&mut self, error: impl Into<String>, cx: &mut Context<Self>) {
        if self.bot_mode {
            self.bot_problem = Some(error.into());
            cx.notify();
        } else {
            self.announce(error, cx);
        }
    }

    pub(super) fn bot_run_link_origin(&self, run: &BotRun) -> Option<LinkOrigin> {
        let bot = self
            .bot_store
            .bots
            .iter()
            .find(|bot| bot.id == run.bot_id)?;
        let profile = if crate::bot::on_device(&bot.profile_id) {
            None
        } else {
            let mut profile = self.bot_profile(&bot.profile_id)?.clone();
            self.settings.resolve_jump_references(&mut profile);
            Some(profile)
        };
        let routed = run
            .retry_cli
            .as_ref()
            .map(|route| route.worker(bot))
            .transpose()
            .ok()?;
        if !run
            .matches_binding(routed.as_ref().unwrap_or(bot), profile.as_ref())
            .ok()?
        {
            return None;
        }
        Some(LinkOrigin {
            profile: bot.profile_id.clone(),
            directory: run.task_directory().to_owned(),
        })
    }

    pub(super) fn bot_room_link_origin(&self, room: &BotConversation) -> Option<LinkOrigin> {
        let (profile, directory) = if room.project_id == DEFAULT_PROJECT_ID {
            (room.coordinator.profile_id(), room.working_dir.clone())
        } else {
            let project = self.bot_store.project(&room.project_id)?;
            (project.profile_id.clone(), project.working_dir.clone())
        };
        Some(LinkOrigin { profile, directory })
    }

    pub(super) fn open_bot_file_link(
        &mut self,
        origin: Option<LinkOrigin>,
        destination: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(origin) = origin else {
            self.bot_link_error("无法确认文件所属的运行环境。", cx);
            return;
        };
        let unix = origin.profile != LOCAL_PROFILE;
        let Some(file) = resolve(destination, &origin.directory, unix) else {
            self.bot_link_error("无法识别文件链接，或缺少文件所在目录。", cx);
            return;
        };
        self.preview_bot_file(origin.profile, file, window, cx);
    }

    pub(super) fn open_bot_file_in_terminal(
        &mut self,
        profile: String,
        file: FileLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.bot_link_generation = self.bot_link_generation.wrapping_add(1);
        let generation = self.bot_link_generation;
        self.pending_local_link = None;
        if crate::bot::on_device(&profile) {
            let distro = crate::bot::wsl::distribution(&profile);
            let existing = self
                .tabs
                .iter()
                .filter(|tab| {
                    tab.phase == Phase::Connected
                        && match (distro, &tab.session) {
                            (Some(name), Session::Local(LocalShell::Wsl)) => {
                                tab.files.matches_wsl(name)
                            }
                            (None, Session::Local(shell)) => *shell != LocalShell::Wsl,
                            _ => false,
                        }
                })
                .max_by_key(|tab| self.active == Some(tab.id));
            if let Some(tab) = existing {
                self.show_link_file(tab.id, generation, file, window, cx);
                return;
            }
            let shell = if distro.is_some() {
                LocalShell::Wsl
            } else if cfg!(windows) {
                LocalShell::PowerShell
            } else {
                LocalShell::Default
            };
            let id = self.start_local_tab_for(shell, distro.map(str::to_owned), window, cx);
            self.pending_local_link = Some((id, file));
        } else {
            let target = self.target_for_lookup(&profile, window, cx);
            let target = self.runtime.spawn(async move {
                match tokio::time::timeout(Duration::from_secs(90), target).await {
                    Ok(Ok(result)) => result,
                    Ok(Err(_)) => Err("SSH 连接已关闭。".to_owned()),
                    Err(_) => Err("等待文件所在主机连接超时。".to_owned()),
                }
            });
            cx.spawn_in(window, async move |view, cx| {
                let result = target.await;
                let _ = view.update_in(cx, |view, window, cx| {
                    if view.bot_link_generation != generation {
                        return;
                    }
                    match result {
                        Ok(Ok(super::bot_discovery::Target::Ssh(connection))) => {
                            if let Some(id) = view
                                .tabs
                                .iter()
                                .filter(|tab| {
                                    tab.phase == Phase::Connected
                                        && tab.connection.as_ref().is_some_and(|current| {
                                            Arc::ptr_eq(current, &connection)
                                        })
                                })
                                .map(|tab| tab.id)
                                .next()
                            {
                                view.show_link_file(id, generation, file, window, cx);
                            } else {
                                view.bot_link_error("无法找到文件所在的 SSH 终端。", cx);
                            }
                        }
                        Ok(Err(error)) => {
                            view.bot_link_error(format!("无法连接文件所在主机：{error}"), cx)
                        }
                        Ok(Ok(_)) => view.bot_link_error("文件链接的 SSH 运行环境不匹配。", cx),
                        Err(error) => {
                            view.bot_link_error(format!("连接文件所在主机的任务中断：{error}"), cx)
                        }
                    }
                });
            })
            .detach();
        }
    }

    pub(super) fn show_link_file(
        &mut self,
        id: u64,
        generation: u64,
        file: FileLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if generation != self.bot_link_generation || !self.bot_mode {
            return;
        }
        self.set_bot_mode(false, window, cx);
        self.select_tab(id, window, cx);
        self.focus_mode = false;
        self.left_visible = true;
        self.open_link_file(id, file, cx);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileLink {
    pub directory: String,
    pub name: String,
    /// Zero-based editor position. Link destinations use one-based coordinates.
    pub position: Option<Position>,
}

pub(super) fn resolve(destination: &str, root: &str, unix: bool) -> Option<FileLink> {
    let (destination, fragment) = destination.split_once('#').unwrap_or((destination, ""));
    if destination.is_empty()
        || destination.starts_with("//")
        || destination.chars().any(char::is_control)
    {
        return None;
    }
    // Strip locations before decoding so a literal %3A12 remains part of a filename.
    let (destination, suffix) = line_suffix(destination);
    let position = fragment_position(fragment).or(suffix);
    let url;
    let file_url = destination
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("file://"));
    let raw = if file_url {
        url = Url::parse(destination).ok()?;
        if url
            .host_str()
            .is_some_and(|host| !host.eq_ignore_ascii_case("localhost"))
        {
            return None;
        }
        url.path()
    } else {
        destination
    };
    let decoded = percent_decode_str(raw).decode_utf8().ok()?;
    let drive = |s: &str| {
        matches!(
            s.as_bytes(),
            [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
        )
    };
    let mut raw = decoded.as_ref();
    if raw.is_empty()
        || raw.chars().any(char::is_control)
        || raw.starts_with("//")
        || raw.starts_with(r"\\")
    {
        return None;
    }
    if let Some(path) = raw.strip_prefix('/')
        && drive(path)
    {
        raw = path;
    }
    // A Windows drive is not an URI scheme, but is never a relative SSH/WSL path.
    if drive(raw) {
        if unix || !cfg!(windows) {
            return None;
        }
    } else if !file_url && Url::parse(destination).is_ok() {
        return None;
    }

    if unix {
        if raw.contains('\\') {
            return None;
        }
        let rooted = |s: &str| s.starts_with('/') || s == "~" || s.starts_with("~/");
        let joined = if rooted(raw) {
            raw.to_owned()
        } else if rooted(root) {
            format!("{}/{raw}", root.trim_end_matches('/'))
        } else {
            return None;
        };
        let relative_to_home = joined.starts_with('~');
        let mut parts = Vec::new();
        for part in joined.strip_prefix("~/").unwrap_or(&joined).split('/') {
            match part {
                "" | "." => {}
                ".." if relative_to_home && parts.is_empty() => return None,
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        let name = parts.pop()?.to_owned();
        let mut directory = if relative_to_home {
            "~".to_owned()
        } else {
            String::new()
        };
        for part in parts {
            directory.push('/');
            directory.push_str(part);
        }
        if directory.is_empty() {
            directory.push('/');
        }
        Some(FileLink {
            directory,
            name,
            position,
        })
    } else {
        let expand = |s: &str| {
            if s == "~" || s.starts_with("~/") || (cfg!(windows) && s.starts_with("~\\")) {
                Some(dirs::home_dir()?.join(s.get(2..).unwrap_or_default()))
            } else {
                Some(PathBuf::from(crate::config::display_path(s)))
            }
        };
        let path = expand(raw)?;
        let path = if path.is_absolute() {
            path
        } else {
            let root = expand(root)?;
            if !root.is_absolute() {
                return None;
            }
            root.join(path)
        };
        if !path.is_absolute() {
            return None;
        }
        let path = std::path::absolute(path).ok()?;
        Some(FileLink {
            directory: path.parent()?.to_str()?.to_owned(),
            name: path.file_name()?.to_str()?.to_owned(),
            position,
        })
    }
}

fn position(line: &str, column: Option<&str>) -> Option<Position> {
    let index = |s: &str| s.parse::<u32>().ok()?.checked_sub(1);
    Some(Position::new(index(line)?, index(column.unwrap_or("1"))?))
}

fn line_suffix(path: &str) -> (&str, Option<Position>) {
    fn split(s: &str) -> Option<(&str, &str)> {
        let (prefix, tail) = s.rsplit_once(':')?;
        (!prefix.is_empty() && !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()))
            .then_some((prefix, tail))
    }
    let Some((prefix, last)) = split(path) else {
        return (path, None);
    };
    if let Some((path, line)) = split(prefix) {
        (path, position(line, Some(last)))
    } else {
        (prefix, position(last, None))
    }
}

fn fragment_position(fragment: &str) -> Option<Position> {
    // GitHub ranges point to the first line. Also accept #L12C4.
    let start = fragment.strip_prefix('L')?.split('-').next()?;
    let (line, column) = start
        .split_once('C')
        .map_or((start, None), |(l, c)| (l, Some(c)));
    position(line, column)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carries_one_based_locations_into_the_editor_without_decoding_literal_colons() {
        for (link, expected) in [
            ("a:12:4", Some(Position::new(11, 3))),
            ("src/main.rs:9", Some(Position::new(8, 0))),
            ("file:///repo/x#L23-L30", Some(Position::new(22, 0))),
            ("a.md#L3C2", Some(Position::new(2, 1))),
            ("a.md#section", None),
            ("a%3A42", None),
            ("a.rs:0", None),
            ("a.rs:999999999999", None),
        ] {
            assert_eq!(
                resolve(link, "/repo", true).unwrap().position,
                expected,
                "{link}"
            );
        }
    }

    #[test]
    fn resolves_unix_files_against_origin_and_rejects_other_schemes() {
        let file = resolve("../src/a%20b.rs:12:4", "/repo/project", true).unwrap();
        assert_eq!(file.name, "a b.rs");
        assert_eq!(file.directory, "/repo/src");
        assert_eq!(
            resolve("file:///repo/a%20b.rs#L20", "/ignored", true)
                .unwrap()
                .name,
            "a b.rs"
        );
        for url in [
            "file:///repo/report%3A12",
            "/repo/report%3A12",
            "report%3A12",
        ] {
            assert_eq!(resolve(url, "/repo", true).unwrap().name, "report:12");
        }
        assert_eq!(
            resolve("file.txt", "~/work", true).unwrap().directory,
            "~/work"
        );
        for destination in [
            "https://example.org/x",
            "javascript:alert(1)",
            "C:/work/main.rs",
            r"\\server\share\file",
            "file:///C:/work/main.rs",
            "file://other/repo/x",
            "#section",
            "//host/path",
        ] {
            assert!(
                resolve(destination, "/repo", true).is_none(),
                "{destination}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn resolves_windows_files_and_line_suffixes() {
        assert_eq!(
            resolve("src/a%20b.rs:9", r"C:\project", false)
                .unwrap()
                .directory,
            r"C:\project\src"
        );
        assert_eq!(
            resolve("file:///C:/project/a.rs#L3", r"C:\ignored", false)
                .unwrap()
                .name,
            "a.rs"
        );
        assert!(resolve("src/a.rs", "", false).is_none());
    }
}
