use super::*;
use crate::bot::{BotProject, DEFAULT_PROJECT_ID};
use crate::config::display_path;

impl Workbench {
    pub(super) fn bot_project_groups(&self, query: &str, p: Palette, cx: &Context<Self>) -> Div {
        let mut rooms_by_project: HashMap<&str, Vec<&BotConversation>> = HashMap::new();
        for room in self.bot_store.conversations.iter().rev() {
            if room.direct_bot_id.is_none() || room.archived {
                rooms_by_project
                    .entry(&room.project_id)
                    .or_default()
                    .push(room);
            }
        }
        let groups = std::iter::once(None)
            .chain(self.bot_store.projects.iter().map(Some))
            .filter_map(|project| {
                let id = project.map_or(DEFAULT_PROJECT_ID, |project| project.id.as_str());
                let rooms = rooms_by_project.remove(id).unwrap_or_default();
                self.bot_project_group(id, project, rooms, query, p, cx)
            });
        col()
            .flex_shrink_0()
            .pb(px(6.))
            .child(
                row()
                    .h(px(28.))
                    .pl(px(4.))
                    .justify_between()
                    .child(navigation_text("项目", p.muted, 12.).font_weight(FontWeight::SEMIBOLD))
                    .child(
                        icon_tool("bot-add-project", IconName::FolderPlus, "添加项目…", p)
                            .size(px(24.))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_bot_project_form(window, cx);
                            })),
                    ),
            )
            .children(groups)
    }

    fn bot_project_group(
        &self,
        id: &str,
        project: Option<&BotProject>,
        rooms: Vec<&BotConversation>,
        query: &str,
        p: Palette,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let name = project.map_or("默认项目", |project| project.name.as_str());
        let location = project.map(|project| {
            format!(
                "{} · {}",
                self.bot_project_location(&project.profile_id),
                display_path(&project.working_dir),
            )
        });
        let project_matches = name.to_lowercase().contains(query)
            || location
                .as_ref()
                .is_some_and(|location| location.to_lowercase().contains(query));
        let archived = self.bot_ui.shell.archived_projects.contains(id);
        let archive_count = rooms.iter().filter(|room| room.archived).count();
        let mut rooms: Vec<_> = rooms
            .into_iter()
            .filter(|room| {
                room.archived == archived
                    && (project_matches || room.title.to_lowercase().contains(query))
            })
            .collect();
        if !project_matches && rooms.is_empty() {
            return None;
        }
        rooms.sort_by_key(|room| (!room.pinned, Reverse(room_latest_activity(room))));

        let key = format!("project:{id}");
        let folded =
            query.is_empty() && self.settings.bot_layout.collapsed_groups.get(&key) == Some(&true);
        let active = id == self.bot_store.active_project_id;
        let new_project = id.to_owned();
        let archive_project = id.to_owned();
        let mapping_project = id.to_owned();
        let label = location.map_or_else(
            || name.to_owned(),
            |location| format!("{name} · {location}"),
        );
        let title = Button::new(format!("bot-project-{id}"))
            .ghost()
            .flex_1()
            .min_w_0()
            .h(px(30.))
            .px(px(3.))
            .accessibility_label(format!(
                "{}项目 {name}",
                if folded { "展开" } else { "收起" }
            ))
            .tooltip(label)
            .child(
                row()
                    .w_full()
                    .gap(px(5.))
                    .child(icon(
                        if folded {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        },
                        12.,
                        p.dim,
                    ))
                    .child(icon(
                        if folded {
                            IconName::Folder
                        } else {
                            IconName::FolderOpen
                        },
                        15.,
                        p.muted,
                    ))
                    .child(
                        navigation_text(name.to_owned(), p.ink, 13.).font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        }),
                    ),
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                if folded {
                    view.settings.bot_layout.collapsed_groups.remove(&key);
                } else {
                    view.settings
                        .bot_layout
                        .collapsed_groups
                        .insert(key.clone(), true);
                }
                view.schedule_bot_layout_save(cx);
            }));
        let add_room = icon_tool(
            format!("bot-new-room-in-{id}"),
            IconName::Plus,
            format!("在 {name} 新建协作会话"),
            p,
        )
        .size(px(24.))
        .flex_shrink_0()
        .on_click(cx.listener(move |view, _, window, cx| {
            view.open_new_bot_thread_in_project(&new_project, window, cx);
        }));
        let archives = icon_tool(
            format!("bot-project-archive-{id}"),
            if archived {
                IconName::ArrowLeft
            } else {
                IconName::Archive
            },
            if archived {
                format!("返回 {name} 的活动会话")
            } else {
                format!("{name} 的已归档会话 · {archive_count}")
            },
            p,
        )
        .size(px(24.))
        .flex_shrink_0()
        .on_click(cx.listener(move |view, _, _, cx| {
            view.show_bot_project_archives(&archive_project, !archived, cx);
        }));
        let empty = if archived {
            "暂无已归档会话"
        } else {
            "暂无协作会话"
        };
        Some(
            col()
                .flex_shrink_0()
                .child(
                    row()
                        .gap(px(1.))
                        .child(title)
                        .when(project.is_some(), |row| {
                            row.child(
                                icon_tool(
                                    format!("bot-project-mapping-{id}"),
                                    IconName::Settings,
                                    "工作目录映射",
                                    p,
                                )
                                .size(px(24.))
                                .flex_shrink_0()
                                .on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        view.open_bot_workspace_roots(
                                            &mapping_project,
                                            None,
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                        })
                        .child(add_room)
                        .child(archives),
                )
                .when(!folded, |group| {
                    group.child(
                        col()
                            .pl(px(14.))
                            .when(archived, |list| {
                                list.child(
                                    navigation_text(
                                        format!("已归档 {archive_count}"),
                                        p.muted,
                                        11.5,
                                    )
                                    .px(px(8.))
                                    .py(px(4.)),
                                )
                            })
                            .when(rooms.is_empty(), |list| {
                                list.child(muted(empty, p).px(px(8.)).py(px(6.)))
                            })
                            .children(
                                rooms
                                    .into_iter()
                                    .map(|room| self.bot_nav_room(room, false, p, cx)),
                            ),
                    )
                }),
        )
    }
}
