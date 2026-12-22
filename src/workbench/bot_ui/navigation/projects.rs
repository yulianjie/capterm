use super::*;
use crate::bot::{BotProject, DEFAULT_PROJECT_ID};
use crate::config::display_path;
use crate::workbench::ui::TabDragPreview;

struct ProjectDrag(String);

fn matches_room_id(room: &BotConversation, query: &str) -> bool {
    !query.is_empty()
        && (room.id.eq_ignore_ascii_case(query)
            || room
                .native_session_id()
                .is_some_and(|id| id.eq_ignore_ascii_case(query)))
}

impl Workbench {
    fn ordered_bot_projects(&self) -> Vec<(&str, Option<&BotProject>)> {
        let order: HashMap<_, _> = self
            .settings
            .bot_layout
            .project_order
            .iter()
            .map(String::as_str)
            .enumerate()
            .map(|(index, id)| (id, index))
            .collect();
        let mut projects: Vec<_> = std::iter::once((DEFAULT_PROJECT_ID, None))
            .chain(
                self.bot_store
                    .projects
                    .iter()
                    .map(|project| (project.id.as_str(), Some(project))),
            )
            .collect();
        projects.sort_by_key(|(id, _)| order.get(id).copied().unwrap_or(usize::MAX));
        projects
    }

    fn move_bot_project(&mut self, id: &str, target: &str, cx: &mut Context<Self>) {
        let mut order: Vec<_> = self
            .ordered_bot_projects()
            .into_iter()
            .map(|(id, _)| id.to_owned())
            .collect();
        let Some(source) = order.iter().position(|project| project == id) else {
            return;
        };
        let Some(destination) = order.iter().position(|project| project == target) else {
            return;
        };
        if source != destination {
            let project = order.remove(source);
            order.insert(destination, project);
            self.settings.bot_layout.project_order = order;
            self.schedule_bot_layout_save(cx);
        }
    }

    pub(super) fn bot_project_groups(&self, query: &str, p: Palette, cx: &Context<Self>) -> Div {
        let mut rooms_by_project: HashMap<&str, Vec<&BotConversation>> = HashMap::new();
        for room in self.bot_store.conversations.iter().rev() {
            if room.direct_bot_id.is_none() || room.archived || matches_room_id(room, query) {
                rooms_by_project
                    .entry(&room.project_id)
                    .or_default()
                    .push(room);
            }
        }
        let projects = self.ordered_bot_projects();
        let groups = projects
            .iter()
            .enumerate()
            .filter_map(|(index, &(id, project))| {
                let rooms = rooms_by_project.remove(id).unwrap_or_default();
                let neighbors = [
                    index.checked_sub(1).map(|above| projects[above].0),
                    projects.get(index + 1).map(|below| below.0),
                ];
                self.bot_project_group(project, rooms, query, neighbors, p, cx)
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
        project: Option<&BotProject>,
        rooms: Vec<&BotConversation>,
        query: &str,
        neighbors: [Option<&str>; 2],
        p: Palette,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let id = project.map_or(DEFAULT_PROJECT_ID, |project| project.id.as_str());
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
                matches_room_id(room, query)
                    || room.archived == archived
                        && (project_matches || room.title.to_lowercase().contains(query))
            })
            .collect();
        if !project_matches && rooms.is_empty() {
            return None;
        }
        let key = format!("project:{id}");
        let browsing = query.is_empty();
        let folded =
            browsing && self.settings.bot_layout.collapsed_groups.get(&key) != Some(&false);
        if !folded {
            rooms.sort_by_cached_key(|room| (!room.pinned, Reverse(room_latest_activity(room))));
        }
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
            .w_full()
            .min_w_0()
            .h(px(30.))
            .px(px(3.))
            .disabled(!browsing)
            .accessibility_label(if browsing {
                format!("{}项目 {name}", if folded { "展开" } else { "收起" })
            } else {
                format!("项目 {name}")
            })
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
                view.settings
                    .bot_layout
                    .collapsed_groups
                    .insert(key.clone(), !folded);
                view.schedule_bot_layout_save(cx);
            }));
        let can_reorder = browsing && neighbors.iter().any(Option::is_some);
        let drag_name = SharedString::from(name.to_owned());
        let title = div()
            .id(format!("bot-project-drag-{id}"))
            .flex_1()
            .min_w_0()
            .child(title)
            .when(can_reorder, |title| {
                title.on_drag(ProjectDrag(id.to_owned()), move |_, _, _, cx| {
                    cx.new(|_| TabDragPreview(drag_name.clone()))
                })
            });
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
        let header = row()
            .id(format!("bot-project-row-{id}"))
            .gap(px(1.))
            .when(can_reorder, |row| {
                let target = id.to_owned();
                let drop_target = target.clone();
                row.drag_over::<ProjectDrag>(move |style, drag, _, _| {
                    if drag.0 == target {
                        style
                    } else {
                        style.bg(p.tint).rounded(px(5.))
                    }
                })
                .on_drop(cx.listener(move |view, drag: &ProjectDrag, _, cx| {
                    view.move_bot_project(&drag.0, &drop_target, cx);
                }))
            })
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
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_bot_workspace_roots(&mapping_project, None, window, cx);
                    })),
                )
            })
            .child(add_room)
            .child(archives);
        let header = if can_reorder {
            let source = id.to_owned();
            let neighbors = neighbors.map(|id| id.map(str::to_owned));
            let weak = cx.weak_entity();
            header
                .context_menu(move |mut menu, _, _| {
                    for (label, target) in ["上移", "下移"].into_iter().zip(&neighbors) {
                        if let Some(target) = target.clone() {
                            let source = source.clone();
                            menu = menu.item(menu_action(label, &weak, move |view, _, cx| {
                                view.move_bot_project(&source, &target, cx);
                            }));
                        }
                    }
                    menu
                })
                .into_any_element()
        } else {
            header.into_any_element()
        };
        Some(col().flex_shrink_0().child(header).when(!folded, |group| {
            group.child(
                col()
                    .pl(px(14.))
                    .when(archived, |list| {
                        list.child(
                            navigation_text(format!("已归档 {archive_count}"), p.muted, 11.5)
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
        }))
    }
}
