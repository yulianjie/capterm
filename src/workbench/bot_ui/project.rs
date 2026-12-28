use crate::bot::{BotProject, LOCAL_PROFILE, wsl};
use crate::config::{Protocol, display_path};

use super::*;

struct ProjectForm {
    name: Entity<InputState>,
    directory: Entity<InputState>,
    profile: RefCell<String>,
    error: RefCell<Option<String>>,
}

struct WorkspaceRootForm {
    project: String,
    profile: RefCell<String>,
    original: RefCell<Option<String>>,
    directory: Entity<InputState>,
    error: RefCell<Option<String>>,
}

impl WorkspaceRootForm {
    fn save(&self, owner: &WeakEntity<Workbench>, remove: bool, window: &mut Window, cx: &mut App) {
        let profile = self.profile.borrow().clone();
        let original = self.original.borrow().clone();
        let path = self.directory.read(cx).value().trim().to_owned();
        let result = owner.update(cx, |view, cx| {
            view.change_bot_store(
                |store| {
                    let project = store.project(&self.project).context("项目已不存在。")?;
                    if project.profile_id == profile {
                        anyhow::ensure!(
                            !remove
                                && path.trim_end_matches('/')
                                    == project.working_dir.trim_end_matches('/'),
                            "项目自身环境使用项目根目录，无需配置工作目录映射。"
                        );
                        return Ok(());
                    }
                    let current = project.workspace_roots.get(&profile);
                    anyhow::ensure!(
                        current == original.as_ref(),
                        "此工作目录映射已变更，请重新选择执行环境。"
                    );
                    store.set_project_workspace_root(
                        &self.project,
                        &profile,
                        (!remove).then_some(path.as_str()),
                    )
                },
                cx,
            )
        });
        match result {
            Ok(Ok(())) => window.close_dialog(cx),
            Ok(Err(error)) => {
                self.error.replace(Some(format!("{error:#}")));
                window.refresh();
            }
            Err(_) => window.close_dialog(cx),
        }
    }
}

impl Workbench {
    pub(super) fn show_bot_project_archives(
        &mut self,
        project: &str,
        archived: bool,
        cx: &mut Context<Self>,
    ) {
        if archived {
            self.bot_ui
                .shell
                .archived_projects
                .insert(project.to_owned());
        } else {
            self.bot_ui.shell.archived_projects.remove(project);
        }
        let key = format!("project:{project}");
        if self.settings.bot_layout.collapsed_groups.insert(key, false) != Some(false) {
            self.schedule_bot_layout_save(cx);
        } else {
            cx.notify();
        }
    }

    pub(in crate::workbench) fn active_bot_project(&self) -> Option<&BotProject> {
        self.bot_store.project(&self.bot_store.active_project_id)
    }

    pub(in crate::workbench) fn bot_project_location(&self, profile: &str) -> String {
        if profile == LOCAL_PROFILE {
            "本机".into()
        } else if let Some(name) = wsl::distribution(profile) {
            format!("WSL · {name}")
        } else if let Some(host) = self.bot_profile(profile) {
            format!("SSH · {}", host.name)
        } else {
            "SSH · 连接已移除".into()
        }
    }

    pub(super) fn bot_coordinator_location(
        &self,
        choice: &CoordinatorChoice,
        project: Option<&BotProject>,
    ) -> String {
        match project {
            Some(project) => self.bot_project_location(&project.profile_id),
            None => self.bot_project_location(&choice.profile_id()),
        }
    }

    pub(super) fn bot_coordinator_label(
        &self,
        choice: &CoordinatorChoice,
        project: Option<&BotProject>,
    ) -> String {
        let Some(project) = project else {
            return choice.label();
        };
        format!(
            "{} · {}",
            self.bot_project_location(&project.profile_id),
            choice.cli.map_or("自动", BotCli::label)
        )
    }

    pub(super) fn bot_project_scope(&self, project: Option<&BotProject>, p: Palette) -> Div {
        row()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .gap(px(8.))
            .px(px(9.))
            .py(px(6.))
            .border_1()
            .border_color(p.line)
            .rounded(px(6.))
            .bg(p.panel)
            .child(icon(IconName::Folder, 15., p.muted))
            .child(
                col()
                    .min_w_0()
                    .child(heading(
                        project.map_or("默认项目", |p| p.name.as_str()).to_owned(),
                    ))
                    .children(project.map(|project| {
                        muted(
                            format!(
                                "{} · {}",
                                self.bot_project_location(&project.profile_id),
                                display_path(&project.working_dir)
                            ),
                            p,
                        )
                        .line_clamp(2)
                    })),
            )
    }

    pub(super) fn open_bot_project_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = Rc::new(ProjectForm {
            name: cx.new(|cx| InputState::new(window, cx).placeholder("例如：shop-api")),
            directory: cx
                .new(|cx| InputState::new(window, cx).placeholder("当前运行环境中的绝对路径")),
            profile: RefCell::new(LOCAL_PROFILE.to_owned()),
            error: RefCell::new(None),
        });
        let weak = cx.weak_entity();
        let p = Palette::new(self.settings.light);
        window.open_dialog(cx, move |dialog, window, cx| {
            let fields = weak.read_with(cx, |view, _| view.bot_project_fields(&form, &weak, p));
            let submit = form.clone();
            let owner = weak.clone();
            bot_dialog(dialog, "添加项目", window, p)
                .child(col().p(px(14.)).children(fields.ok()))
                .footer(dialog_buttons(p).child(cancel_button(p)).child(
                    primary("add-bot-project", "添加项目", p).on_click(move |_, window, cx| {
                        let name = submit.name.read(cx).value();
                        let directory = submit.directory.read(cx).value();
                        let profile = submit.profile.borrow();
                        let _ = owner.update(cx, |view, cx| {
                            let previous = view.bot_store.active_project_id.clone();
                            let result = view.change_bot_store(
                                |store| {
                                    let id = store.create_project(
                                        &name,
                                        &profile,
                                        directory.trim(),
                                        CoordinatorChoice::default(),
                                    )?;
                                    store.select_project(&id)
                                },
                                cx,
                            );
                            match result {
                                Ok(()) => {
                                    window.close_dialog(cx);
                                    view.activate_bot_thread(None, &previous, window, cx);
                                }
                                Err(error) => {
                                    submit.error.replace(Some(format!("{error:#}")));
                                    window.refresh();
                                }
                            }
                        });
                    }),
                ))
        });
    }

    pub(super) fn open_bot_workspace_roots(
        &mut self,
        project_id: &str,
        target: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.bot_store.project(project_id) else {
            return;
        };
        let project_profile = project.profile_id.clone();
        let mut profiles = vec![project_profile.clone(), LOCAL_PROFILE.to_owned()];
        profiles.extend(self.wsl_names.iter().map(|name| format!("wsl:{name}")));
        profiles.extend(self.bot_hosts().into_iter().map(|host| host.id));
        if let Some(target) = target
            && !profiles.iter().any(|profile| profile == target)
        {
            profiles.push(target.to_owned());
        }
        for profile in project.workspace_roots.keys() {
            if !profiles.contains(profile) {
                profiles.push(profile.clone());
            }
        }
        let mut unique = HashSet::new();
        profiles.retain(|id| unique.insert(id.clone()));
        let choices: Vec<_> = profiles
            .into_iter()
            .map(|id| {
                let location = self.bot_project_location(&id);
                if id == project_profile {
                    (format!("{location}（当前项目环境）"), id)
                } else {
                    (location, id)
                }
            })
            .collect();
        let profile = choices
            .iter()
            .find(|(_, id)| Some(id.as_str()) == target)
            .or_else(|| choices.iter().find(|(_, id)| *id == project_profile))
            .or_else(|| {
                choices
                    .iter()
                    .find(|(_, id)| project.workspace_roots.contains_key(id))
            })
            .or_else(|| choices.first())
            .map_or_else(String::new, |(_, id)| id.clone());
        let mapped_path = project.workspace_roots.get(&profile).cloned();
        let path = mapped_path
            .clone()
            .or_else(|| (profile == project_profile).then(|| project.working_dir.clone()));
        let source = format!(
            "{} · {}",
            self.bot_project_location(&project.profile_id),
            display_path(&project.working_dir)
        );
        let project_name = project.name.clone();
        let project_working_dir = project.working_dir.clone();
        let form = Rc::new(WorkspaceRootForm {
            project: project.id.clone(),
            profile: RefCell::new(profile),
            original: RefCell::new(mapped_path),
            directory: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("目标环境中的绝对路径")
                    .default_value(path.as_deref().map(display_path).unwrap_or_default())
            }),
            error: RefCell::new(None),
        });
        let owner = cx.weak_entity();
        let p = Palette::new(self.settings.light);
        window.open_dialog(cx, move |dialog, window, _| {
            let selected = form.profile.borrow().clone();
            let caption = choices
                .iter()
                .find(|(_, id)| *id == selected)
                .map_or("没有其他执行环境", |(label, _)| label.as_str());
            let mapped = form.original.borrow().is_some();
            let current_environment = selected == project_profile;
            let menu = form.clone();
            let menu_owner = owner.clone();
            let menu_choices = choices.clone();
            let browse = form.clone();
            let browse_owner = owner.clone();
            let remove = form.clone();
            let remove_owner = owner.clone();
            let submit = form.clone();
            let submit_owner = owner.clone();
            bot_dialog(dialog, "工作目录映射", window, p)
                .child(
                    col()
                        .p(px(14.))
                        .gap(px(12.))
                        .child(
                            col()
                                .gap(px(4.))
                                .child(heading(project_name.clone()))
                                .child(muted(source.clone(), p)),
                        )
                        .child(form_field(
                            "执行环境",
                            p,
                            button("bot-project-mapping-environment", caption.to_owned(), p)
                                .w_full()
                                .disabled(choices.is_empty())
                                .dropdown_caret(true)
                                .dropdown_menu(move |mut items, _, _| {
                                    for (label, id) in &menu_choices {
                                        let form = menu.clone();
                                        let owner = menu_owner.clone();
                                        let id = id.clone();
                                        let selected = id == *form.profile.borrow();
                                        items = items.item(
                                            PopupMenuItem::new(label.clone())
                                                .checked(selected)
                                                .on_click(move |_, window, cx| {
                                                    let (mapping, directory) = owner
                                                        .read_with(cx, |view, _| {
                                                            view.bot_store
                                                                .project(&form.project)
                                                                .map(|project| {
                                                                    let mapping = project
                                                                        .workspace_roots
                                                                        .get(&id)
                                                                        .cloned();
                                                                    let directory = mapping
                                                                        .clone()
                                                                        .or_else(|| {
                                                                            (id == project
                                                                                .profile_id)
                                                                                .then(|| {
                                                                                    project
                                                                                        .working_dir
                                                                                        .clone()
                                                                                })
                                                                        });
                                                                    (mapping, directory)
                                                                })
                                                        })
                                                        .ok()
                                                        .flatten()
                                                        .unwrap_or_default();
                                                    form.profile.replace(id.clone());
                                                    let value = directory
                                                        .as_deref()
                                                        .map(display_path)
                                                        .unwrap_or_default();
                                                    form.original.replace(mapping);
                                                    form.directory.update(cx, |state, cx| {
                                                        state.set_value(value, window, cx)
                                                    });
                                                    form.error.replace(None);
                                                    window.refresh();
                                                }),
                                        );
                                    }
                                    items
                                }),
                        ))
                        .when(!selected.is_empty(), |fields| {
                            fields
                                .when(!current_environment, |fields| {
                                    fields.child(form_field(
                                        "目标项目根目录",
                                        p,
                                        row()
                                            .gap(px(6.))
                                            .child(
                                                input(&form.directory, "目标项目根目录", p)
                                                    .flex_1()
                                                    .min_w_0(),
                                            )
                                            .child(
                                                button("browse-bot-project-mapping", "浏览…", p)
                                                    .on_click(move |_, window, cx| {
                                                        let form = browse.clone();
                                                        let profile = form.profile.borrow().clone();
                                                        let expected = profile.clone();
                                                        let _ =
                                                            browse_owner.update(cx, |view, cx| {
                                                                let input =
                                                                    form.directory.read(cx).value();
                                                                let initial = if input
                                                                    .trim()
                                                                    .is_empty()
                                                                {
                                                                    view.bot_directory(&profile, cx)
                                                                } else {
                                                                    input.trim().to_owned()
                                                                };
                                                                view.open_bot_folder_picker(
                                                                    profile,
                                                                    initial,
                                                                    move |path, window, cx| {
                                                                        if *form.profile.borrow()
                                                                            == expected
                                                                        {
                                                                            form.directory.update(
                                                                                cx,
                                                                                |state, cx| {
                                                                                    state.set_value(
                                                                                        path,
                                                                                        window, cx,
                                                                                    )
                                                                                },
                                                                            );
                                                                            form.error
                                                                                .replace(None);
                                                                            window.refresh();
                                                                        }
                                                                    },
                                                                    window,
                                                                    cx,
                                                                );
                                                            });
                                                    }),
                                            ),
                                    ))
                                })
                                .when(current_environment, |fields| {
                                    fields.child(muted(
                                        format!(
                                            "当前项目已经在此环境运行，直接使用项目根目录 · {}。",
                                            display_path(&project_working_dir)
                                        ),
                                        p,
                                    ))
                                })
                                .child(muted(
                                    "助手从这里读取项目文件。请确认目标端已有所需项目和证据。",
                                    p,
                                ))
                        })
                        .children(
                            form.error
                                .borrow()
                                .as_ref()
                                .map(|error| muted(error.clone(), p).text_color(p.danger)),
                        ),
                )
                .footer(
                    dialog_buttons(p)
                        .when(mapped, |row| {
                            row.child(
                                button("remove-bot-project-mapping", "清除映射", p).on_click(
                                    move |_, window, cx| {
                                        remove.save(&remove_owner, true, window, cx)
                                    },
                                ),
                            )
                        })
                        .child(cancel_button(p))
                        .child(
                            primary("save-bot-project-mapping", "保存", p)
                                .disabled(selected.is_empty())
                                .on_click(move |_, window, cx| {
                                    submit.save(&submit_owner, false, window, cx)
                                }),
                        ),
                )
        });
    }

    fn bot_project_fields(
        &self,
        form: &Rc<ProjectForm>,
        weak: &WeakEntity<Workbench>,
        p: Palette,
    ) -> Div {
        let profile = form.profile.borrow().clone();
        let choices: Vec<_> = std::iter::once(LOCAL_PROFILE.to_owned())
            .chain(self.wsl_names.iter().map(|name| format!("wsl:{name}")))
            .chain(
                self.settings
                    .profiles
                    .iter()
                    .filter(|host| host.protocol == Protocol::Ssh)
                    .map(|host| host.id.clone()),
            )
            .map(|id| (self.bot_project_location(&id), id))
            .collect();
        let location_form = form.clone();
        let browse_form = form.clone();
        let browse_view = weak.clone();
        let location = self.bot_project_location(&profile);
        col()
            .gap(px(14.))
            .child(form_field(
                "项目名称 · 可留空，使用文件夹名",
                p,
                input(&form.name, "项目名称", p),
            ))
            .child(form_field(
                "运行位置",
                p,
                Button::new("bot-project-location")
                    .ghost()
                    .h(px(32.))
                    .w_full()
                    .px(px(8.))
                    .border_1()
                    .border_color(p.line)
                    .rounded(px(6.))
                    .bg(p.input)
                    .accessibility_label("运行位置")
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_left()
                            .truncate()
                            .child(location),
                    )
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        for (label, id) in &choices {
                            let form = location_form.clone();
                            let id = id.clone();
                            let selected = id == *form.profile.borrow();
                            menu = menu.item(
                                PopupMenuItem::new(label.clone())
                                    .checked(selected)
                                    .on_click(move |_, window, cx| {
                                        if id != *form.profile.borrow() {
                                            form.profile.replace(id.clone());
                                            form.directory
                                                .update(cx, |input, cx| input.clean(window, cx));
                                            form.error.replace(None);
                                            window.refresh();
                                        }
                                    }),
                            );
                        }
                        menu
                    }),
            ))
            .child(form_field(
                "项目文件夹",
                p,
                row()
                    .gap(px(6.))
                    .child(input(&form.directory, "项目文件夹", p).flex_1().min_w_0())
                    .child(button("browse-bot-project", "浏览…", p).on_click(
                        move |_, window, cx| {
                            let field = browse_form.directory.clone();
                            let form = browse_form.clone();
                            let _ = browse_view.update(cx, |view, cx| {
                                let initial = field.read(cx).value();
                                let initial = if initial.trim().is_empty() {
                                    view.bot_directory(&profile, cx)
                                } else {
                                    initial.trim().to_owned()
                                };
                                view.open_bot_folder_picker(
                                    profile.clone(),
                                    initial,
                                    move |path, window, cx| {
                                        field.update(cx, |input, cx| {
                                            input.set_value(path, window, cx)
                                        });
                                        form.error.replace(None);
                                    },
                                    window,
                                    cx,
                                );
                            });
                        },
                    )),
            ))
            .children(
                form.error
                    .borrow()
                    .as_ref()
                    .map(|e| muted(e.clone(), p).text_color(p.danger)),
            )
    }

    pub(super) fn latest_bot_project_thread(&self) -> Option<String> {
        self.bot_store
            .conversations
            .iter()
            .rev()
            .find(|room| {
                room.project_id == self.bot_store.active_project_id
                    && !room.archived
                    && room.direct_bot_id.is_none()
            })
            .map(|room| room.id.clone())
    }
}
