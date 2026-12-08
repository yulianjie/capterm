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

pub(in crate::workbench::bot_ui) fn coordinator_avatar(
    image: Option<&Arc<Image>>,
    size: f32,
    p: Palette,
) -> Div {
    let default = move || crate::workbench::ui::bot_brand_mark(size * 0.62, p).into_any_element();
    let mark = row()
        .size(px(size))
        .flex_shrink_0()
        .justify_center()
        .rounded_full()
        .bg(p.route.opacity(if p.base.l > 0.5 { 0.09 } else { 0.15 }))
        .child(match image.filter(|image| !image.bytes.is_empty()) {
            Some(image) => img(image.clone())
                .size_full()
                .rounded_full()
                .object_fit(ObjectFit::Cover)
                .with_fallback(default)
                .into_any_element(),
            None => default(),
        });
    let badge_size = if size < 24. { 10. } else { 12. };
    div()
        .relative()
        .size(px(size))
        .flex_shrink_0()
        .child(mark)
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum PresenceKind {
    Waiting,
    Working,
    Unavailable,
    Offline,
    Ready,
}

pub(in crate::workbench::bot_ui) struct BotPresence {
    kind: PresenceKind,
    pub(in crate::workbench::bot_ui) text: String,
}

impl BotPresence {
    fn new(kind: PresenceKind, text: String) -> Self {
        Self { kind, text }
    }

    fn color(&self, p: Palette) -> Hsla {
        match self.kind {
            PresenceKind::Waiting => p.warn,
            PresenceKind::Working => p.accent,
            PresenceKind::Unavailable => p.danger,
            PresenceKind::Offline => p.dim,
            PresenceKind::Ready => p.green,
        }
    }

    pub(in crate::workbench::bot_ui) fn text_color(&self, p: Palette) -> Hsla {
        match self.kind {
            PresenceKind::Waiting | PresenceKind::Unavailable => self.color(p),
            _ => p.dim,
        }
    }
}

pub(in crate::workbench::bot_ui) fn presence_avatar(
    bot: &BotDefinition,
    size: f32,
    state: &BotPresence,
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
        PresenceKind::Waiting | PresenceKind::Unavailable => 13.,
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
            PresenceKind::Waiting if p.base.l > 0.5 => rgb(0xBE7900).into(),
            _ => state.color(p),
        })
        .when(kind == PresenceKind::Offline, |e| {
            e.border_1().border_color(p.dim)
        })
        .when(kind == PresenceKind::Waiting, |e| {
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
        coordinator_avatar(self.bot_store.coordinator_avatar.as_ref(), size, p)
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

    pub(in crate::workbench::bot_ui) fn bot_presence(&self, bot: &BotDefinition) -> BotPresence {
        use PresenceKind::{Offline, Ready, Unavailable, Waiting, Working};
        let rooms = &self.bot_store.conversations;
        let tasks = || {
            rooms
                .iter()
                .flat_map(|r| &r.tasks)
                .filter(|t| t.bot_id == bot.id)
        };
        if let Some((_, task)) = rooms
            .iter()
            .flat_map(|room| {
                room.tasks
                    .iter()
                    .filter(|task| task.bot_id == bot.id && task.status == TaskStatus::WaitingUser)
                    .map(move |task| (room, task))
            })
            .max_by_key(|(room, task)| waiting_since(room, task))
        {
            return BotPresence::new(
                Waiting,
                format!("等待你 · {}", preview(question_topic(task), 48)),
            );
        }
        if let Some(task) = tasks()
            .filter(|t| t.status == TaskStatus::Running)
            .max_by_key(|t| t.created_at)
        {
            return BotPresence::new(Working, format!("工作中 · #{} {}", task.seq, task.title));
        }
        let latest = rooms
            .iter()
            .flat_map(|r| &r.runs)
            .filter(|run| run.bot_id == bot.id)
            .max_by_key(|run| run.started_at);
        if let Some(run) = latest {
            if run.status == BotRunStatus::Running {
                return BotPresence::new(Working, "工作中".into());
            }
            if run.status == BotRunStatus::Failed {
                if let Some(reason) = run.cli_issue() {
                    let age = elapsed_label(
                        run.finished_at.unwrap_or(run.started_at),
                        crate::config::sync_time(),
                    );
                    let suffix = if age == "刚刚" { "" } else { "前" };
                    return BotPresence::new(Unavailable, format!("{reason} · {age}{suffix}"));
                }
            }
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

    pub(in crate::workbench::bot_ui) fn bot_display_status(
        &self,
        bot: &BotDefinition,
        p: Palette,
    ) -> (String, Hsla) {
        let presence = self.bot_presence(bot);
        let color = presence.color(p);
        (presence.text, color)
    }

    pub(in crate::workbench::bot_ui) fn bot_assistant_avatar(
        &self,
        bot: &BotDefinition,
        size: f32,
        p: Palette,
        cx: &App,
    ) -> Div {
        presence_avatar(bot, size, &self.bot_presence(bot), p.panel, p, cx)
    }
}
