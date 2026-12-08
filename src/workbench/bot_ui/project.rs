use crate::bot::{BotProject, LOCAL_PROFILE, wsl};
use crate::config::{Protocol, display_path};

use super::*;

struct ProjectForm {
    name: Entity<InputState>,
    directory: Entity<InputState>,
    profile: RefCell<String>,
    error: RefCell<Option<String>>,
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
        if self.settings.bot_layout.collapsed_groups.remove(&key) == Some(true) {
            self.schedule_bot_layout_save(cx);
        } else {
            cx.notify();
        }
    }

    pub(in crate::workbench) fn active_bot_project(&self) -> Option<&BotProject> {
        self.bot_store.project(&self.bot_store.active_project_id)
    }

    pub(super) fn bot_project_location(&self, profile: &str) -> String {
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
                                    let project = view.bot_store.active_project_id.clone();
                                    view.show_bot_project_archives(&project, false, cx);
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
                    .filter_map(|host| (host.protocol == Protocol::Ssh).then(|| host.id.clone())),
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
