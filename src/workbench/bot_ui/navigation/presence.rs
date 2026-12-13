use super::*;
use std::{sync::Arc, time::Duration};

pub(in crate::workbench::bot_ui) const COLORS: [&str; 6] =
    ["indigo", "violet", "teal", "sand", "coral", "slate"];
pub(in crate::workbench::bot_ui) fn avatar_color(key: &str) -> Option<u8> {
    COLORS.iter().position(|c| *c == key).map(|i| i as u8)
}

fn initials(name: &str) -> String {
    let Some(first) = name.trim().chars().next() else {
        return "助".into();
    };
    if !first.is_ascii() {
        return first.to_string();
    }
    let mut words = name.split(['-', '_', ' ']).filter(|s| !s.is_empty());
    let word = words.next().unwrap_or("");
    let letters = if let Some(next) = words.next() {
        word.chars()
            .take(1)
            .chain(next.chars().take(1))
            .collect::<String>()
    } else {
        word.chars().take(2).collect()
    };
    letters.to_uppercase()
}
pub(in crate::workbench::bot_ui) fn bot_avatar(
    name: &str,
    color: Option<u8>,
    image: Option<&Arc<Image>>,
    sz: f32,
    p: Palette,
) -> Div {
    if let Some(image) = image.filter(|image| !image.bytes.is_empty()) {
        let name = name.to_owned();
        return row()
            .size(px(sz))
            .flex_shrink_0()
            .overflow_hidden()
            .rounded(px((sz * 0.22).max(3.)))
            .child(
                img(image.clone())
                    .size_full()
                    .rounded(px((sz * 0.22).max(3.)))
                    .object_fit(ObjectFit::Cover)
                    .with_fallback(move || initials_avatar(&name, color, sz, p).into_any_element()),
            );
    }
    initials_avatar(name, color, sz, p)
}

fn initials_avatar(name: &str, color: Option<u8>, sz: f32, p: Palette) -> Div {
    let idx = color.map(usize::from).unwrap_or_else(|| {
        name.bytes()
            .fold(0_usize, |v, b| v.wrapping_mul(31).wrapping_add(b as usize))
    }) % 6;
    let light = p.base.l > 0.5;
    let fg = if light {
        [0x3846a8, 0x6a3dae, 0x0d6b5d, 0x6f5416, 0x9e4127, 0x405066]
    } else {
        [0xaeb8ff, 0xd6baff, 0x8fe3d1, 0xe9d29c, 0xffb8a0, 0xc2cdda]
    };
    let bg = if light {
        [0x3b49b0, 0x6b3fb0, 0x0f6e60, 0x8a6a1e, 0xa2452a, 0x44546a]
    } else {
        [0x7c8cf0, 0xa982f0, 0x3fb39f, 0xc9a55a, 0xe8866a, 0x8a9bb0]
    };
    let initials = initials(name);
    let fill: Hsla = rgb(bg[idx]).into();
    let opacity = match (light, idx) {
        (true, 3) => 0.15,
        (true, 5) => 0.14,
        (true, _) => 0.13,
        (false, 5) => 0.26,
        (false, _) => 0.24,
    };
    row()
        .size(px(sz))
        .flex_shrink_0()
        .justify_center()
        .overflow_hidden()
        .rounded(px((sz * 0.22).max(3.)))
        .bg(fill.opacity(opacity))
        .text_color(rgb(fg[idx]))
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(
            (sz * if initials.is_ascii() { 0.39 } else { 0.49 }).max(7.)
        ))
        .child(initials)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PresenceKind<'a> {
    Waiting(&'a str),
    Working,
    Unavailable,
    Offline,
    Ready,
}

pub(in crate::workbench::bot_ui) struct BotPresence<'a> {
    kind: PresenceKind<'a>,
    pub(in crate::workbench::bot_ui) text: String,
}

impl<'a> BotPresence<'a> {
    fn new(kind: PresenceKind<'a>, text: String) -> Self {
        Self { kind, text }
    }

    fn in_room(room: &'a BotConversation, bot_id: &str) -> Option<Self> {
        use PresenceKind::{Unavailable, Waiting, Working};
        let tasks = room.tasks.iter().filter(|task| task.bot_id == bot_id);
        if let Some(task) = tasks
            .clone()
            .filter(|task| task.status == TaskStatus::WaitingUser)
            .max_by_key(|task| waiting_since(room, task))
        {
            return Some(Self::new(
                Waiting(&task.id),
                format!("等待你 · {}", preview(question_topic(task), 48)),
            ));
        }
        if let Some(task) = tasks
            .filter(|task| task.status == TaskStatus::Running)
            .max_by_key(|task| task.created_at)
        {
            return Some(Self::new(
                Working,
                format!("工作中 · #{} {}", task.seq, task.title),
            ));
        }
        let run = room
            .runs
            .iter()
            .filter(|run| run.bot_id == bot_id)
            .max_by_key(|run| run.started_at)?;
        if run.status.is_running() {
            return Some(Self::new(Working, "工作中".into()));
        }
        let reason = run.cli_issue()?;
        let age = elapsed_label(
            run.finished_at.unwrap_or(run.started_at),
            crate::config::sync_time(),
        );
        let suffix = if age == "刚刚" { "" } else { "前" };
        Some(Self::new(Unavailable, format!("{reason} · {age}{suffix}")))
    }

    pub(in crate::workbench::bot_ui) fn waiting_task(&self) -> Option<&'a str> {
        match self.kind {
            PresenceKind::Waiting(id) => Some(id),
            _ => None,
        }
    }

    pub(in crate::workbench::bot_ui) fn task_status(&self) -> Option<TaskStatus> {
        match self.kind {
            PresenceKind::Waiting(_) => Some(TaskStatus::WaitingUser),
            PresenceKind::Working => Some(TaskStatus::Running),
            _ => None,
        }
    }

    pub(in crate::workbench::bot_ui) fn color(&self, p: Palette) -> Hsla {
        match self.kind {
            PresenceKind::Waiting(_) => p.warn,
            PresenceKind::Working => p.accent,
            PresenceKind::Unavailable => p.danger,
            PresenceKind::Offline => p.dim,
            PresenceKind::Ready => p.green,
        }
    }

    pub(in crate::workbench::bot_ui) fn text_color(&self, p: Palette) -> Hsla {
        match self.kind {
            PresenceKind::Waiting(_) | PresenceKind::Unavailable => self.color(p),
            _ => p.dim,
        }
    }
}

pub(in crate::workbench::bot_ui) fn presence_avatar(
    bot: &BotDefinition,
    size: f32,
    state: &BotPresence<'_>,
    surface: Hsla,
    p: Palette,
    cx: &App,
) -> Div {
    let avatar = div()
        .size(px(size))
        .relative()
        .flex_shrink_0()
        .child(bot_avatar(
            &bot.name,
            avatar_color(&bot.color),
            bot.avatar.as_ref(),
            size,
            p,
        ));
    if state.kind == PresenceKind::Working {
        let frame = div()
            .absolute()
            .top(px(-3.))
            .left(px(-3.))
            .size(px(size + 6.))
            .rounded(px(9.))
            .border_1();
        if cx.reduce_motion() {
            return avatar.child(frame.border_color(p.accent));
        }
        let draw_arc = move |phase: f32| {
            canvas(
                |_, _, _| (),
                move |bounds, (), w, _| {
                    let mut path = PathBuilder::stroke(px(1.5));
                    let radius = (size + 3.5) / 2.;
                    for step in 0..=16 {
                        let angle = std::f32::consts::TAU * (phase + step as f32 / 48.);
                        let (sin, cos) = angle.sin_cos();
                        let shape = |value: f32| value.signum() * value.abs().powf(0.55);
                        let at = bounds.center()
                            + point(px(radius * shape(cos)), px(radius * shape(sin)));
                        if step == 0 {
                            path.move_to(at);
                        } else {
                            path.line_to(at);
                        }
                    }
                    if let Ok(path) = path.build() {
                        w.paint_path(path, p.accent);
                    }
                },
            )
            .absolute()
            .top(px(-3.))
            .left(px(-3.))
            .size(px(size + 6.))
        };
        return avatar
            .child(frame.border_color(p.accent.opacity(0.35)))
            .child(
                draw_arc(0.).with_animation(
                    format!("bot-presence-{}", bot.id),
                    Animation::new(Duration::from_millis(1600))
                        .repeat()
                        .with_max_fps(24.),
                    move |_, phase| draw_arc(phase),
                ),
            );
    }
    let badge_size = match state.kind {
        PresenceKind::Waiting(_) | PresenceKind::Unavailable => 13.,
        _ if size >= 32. => 11.,
        _ => 9.,
    };
    let kind = state.kind;
    let badge = row()
        .size(px(badge_size))
        .justify_center()
        .rounded_full()
        .bg(match kind {
            PresenceKind::Offline => surface,
            PresenceKind::Waiting(_) if p.base.l > 0.5 => rgb(0xBE7900).into(),
            _ => state.color(p),
        })
        .when(kind == PresenceKind::Offline, |e| {
            e.border_1().border_color(p.dim)
        })
        .when(state.waiting_task().is_some(), |e| {
            e.text_size(px(10.))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(if p.base.l > 0.5 { 0xFFFFFF } else { 0x1D1400 }))
                .child("!")
        })
        .when(kind == PresenceKind::Unavailable, |e| {
            e.child(icon(IconName::X, 8., rgb(0xFFFFFF).into()))
        });
    avatar.child(
        row()
            .absolute()
            .right(px(-4.))
            .bottom(px(-4.))
            .p(px(2.))
            .rounded_full()
            .bg(surface)
            .child(badge),
    )
}

impl Workbench {
    pub(in crate::workbench::bot_ui) fn coordinator_avatar(&self, size: f32, p: Palette) -> Div {
        let badge_size = if size < 24. { 10. } else { 12. };
        row()
            .relative()
            .size(px(size))
            .flex_shrink_0()
            .justify_center()
            .rounded_full()
            .bg(p.route.opacity(if p.base.l > 0.5 { 0.09 } else { 0.15 }))
            .child(icon(IconName::BotMessageSquare, size * 0.62, p.route))
            .child(
                row()
                    .absolute()
                    .right(px(-3.))
                    .bottom(px(-3.))
                    .size(px(badge_size))
                    .justify_center()
                    .rounded_full()
                    .bg(p.panel)
                    .border_1()
                    .border_color(p.line)
                    .child(icon(IconName::Star, badge_size - 3., p.muted)),
            )
    }

    pub(in crate::workbench::bot_ui) fn saved_assistant_avatar(
        &self,
        bot_id: &str,
        name: &str,
        size: f32,
        p: Palette,
    ) -> Div {
        let bot = self.bot_store.bots.iter().find(|bot| bot.id == bot_id);
        bot_avatar(
            name,
            bot.and_then(|bot| avatar_color(&bot.color)),
            bot.and_then(|bot| bot.avatar.as_ref()),
            size,
            p,
        )
    }

    pub(in crate::workbench::bot_ui) fn bot_host_label(&self, bot: &BotDefinition) -> String {
        if let Some(distribution) = crate::bot::wsl::distribution(&bot.profile_id) {
            return format!("WSL · {distribution}");
        }
        self.bot_profile(&bot.profile_id)
            .map(|host| host.name.as_str())
            .unwrap_or(if crate::bot::on_device(&bot.profile_id) {
                "本机"
            } else {
                "SSH"
            })
            .to_owned()
    }

    pub(in crate::workbench::bot_ui) fn bot_presence<'a>(
        &self,
        bot: &BotDefinition,
        room: Option<&'a BotConversation>,
    ) -> BotPresence<'a> {
        use PresenceKind::{Offline, Ready, Unavailable};
        if let Some(presence) = room.and_then(|room| BotPresence::in_room(room, &bot.id)) {
            return presence;
        }
        let host = self.bot_host_label(bot);
        if !self.bot_online(&bot.profile_id) {
            return BotPresence::new(
                if crate::bot::on_device(&bot.profile_id) {
                    Unavailable
                } else {
                    Offline
                },
                if crate::bot::on_device(&bot.profile_id) {
                    format!("不可用 · {host}")
                } else {
                    format!("未连接 · {host}")
                },
            );
        }
        BotPresence::new(Ready, format!("待命 · {host}"))
    }
}

#[cfg(test)]
mod tests {
    use super::{BotConversation, BotPresence, TaskStatus};
    use serde_json::json;

    #[test]
    fn switching_rooms_does_not_carry_over_an_assistants_task() {
        let rooms: [BotConversation; 3] = serde_json::from_value(json!([
            {"id":"work","title":"开发","members":["a"],"tasks":[
                {"id":"build","seq":33,"title":"构建","turn_id":"one","request":"build",
                 "bot_id":"a","bot_name":"A","caller":{"kind":"user"},"status":"running","created_at":1}
            ]},
            {"id":"empty","title":"新会话","members":["a"]},
            {"id":"dm","title":"私聊","direct_bot_id":"a","members":["a"],"tasks":[
                {"id":"ask","seq":52,"title":"确认","turn_id":"two","request":"check",
                 "bot_id":"a","bot_name":"A","caller":{"kind":"user"},"status":"waiting_user","created_at":2}
            ]}
        ])).unwrap();
        let presence = |index: usize| BotPresence::in_room(&rooms[index], "a");
        assert_eq!(presence(0).unwrap().text, "工作中 · #33 构建");
        assert!(presence(1).is_none());
        assert_eq!(presence(2).unwrap().waiting_task(), Some("ask"));
        assert!(presence(1).is_none());
        assert_eq!(
            presence(0).unwrap().task_status(),
            Some(TaskStatus::Running)
        );
        assert!(BotPresence::in_room(&rooms[0], "b").is_none());
    }

    #[test]
    fn waiting_badge_and_action_use_the_same_most_recent_question() {
        let room: BotConversation = serde_json::from_value(json!({
            "id":"work","title":"开发","tasks":[
                {"id":"first","turn_id":"one","request":"build","status":"waiting_user","created_at":1,
                 "bot_id":"a","bot_name":"A","caller":{"kind":"user"},
                 "question":{"opened_at":9,"topic":"选择版本","question":"哪个版本？","options":[],"allow_text":true}},
                {"id":"second","turn_id":"two","request":"test","status":"waiting_user","created_at":2,
                 "bot_id":"a","bot_name":"A","caller":{"kind":"user"}},
                {"id":"third","turn_id":"three","request":"check","status":"running","created_at":3,
                 "bot_id":"a","bot_name":"A","caller":{"kind":"user"}}
            ]
        })).unwrap();
        let presence = BotPresence::in_room(&room, "a").unwrap();
        assert_eq!(presence.text, "等待你 · 选择版本");
        assert_eq!(presence.waiting_task(), Some("first"));
        assert_eq!(presence.task_status(), Some(TaskStatus::WaitingUser));
    }

    #[test]
    fn standalone_runs_and_cli_failures_stay_in_their_own_room() {
        let [active, failed, empty]: [BotConversation; 3] = serde_json::from_value(json!([
            {"id":"active","title":"开发","runs":[
                {"id":"run","bot_id":"a","bot_name":"A","prompt":"build","started_at":1,"status":"running"}
            ]},
            {"id":"failed","title":"测试","runs":[
                {"id":"error","bot_id":"a","bot_name":"A","prompt":"test","started_at":2,
                 "status":"failed","detail":"CLI 退出码 127"}
            ]},
            {"id":"empty","title":"新会话"}
        ])).unwrap();
        assert_eq!(BotPresence::in_room(&active, "a").unwrap().text, "工作中");
        let issue = BotPresence::in_room(&failed, "a").unwrap();
        assert!(issue.text.starts_with("CLI 不可用"));
        assert!(issue.task_status().is_none());
        assert!(BotPresence::in_room(&empty, "a").is_none());
    }
}
