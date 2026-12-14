use crate::bot::{
    BotProject, LOCAL_PROFILE,
    workspace::{self, WorkspaceMode},
};

use super::super::bot_discovery::{Catalog, FolderListing};
use super::*;

#[derive(Clone)]
struct BotHostOption {
    id: String,
    label: String,
    suggested_directory: String,
    online: bool,
}

struct BotForm {
    editing: Option<BotDefinition>,
    hosts: RefCell<Vec<BotHostOption>>,
    host: Cell<usize>,
    cli: Cell<BotCli>,
    bypass_permissions: Cell<bool>,
    workspace_read_only: Cell<bool>,
    name: Entity<InputState>,
    role: Entity<InputState>,
    color: RefCell<String>,
    avatar: Rc<Lookup<Arc<Image>>>,
    description: Entity<TextareaState>,
    default_model: Entity<InputState>,
    directory: RefCell<Option<String>>,
    workspace_mode: Cell<WorkspaceMode>,
    project_subdirectory: Entity<InputState>,
    executable: Entity<InputState>,
    error: RefCell<Option<String>>,
}

impl BotForm {
    fn host(&self) -> BotHostOption {
        self.hosts.borrow()[self.host.get()].clone()
    }

    fn configured_directory(&self) -> String {
        self.directory
            .borrow()
            .clone()
            .unwrap_or_else(|| self.host().suggested_directory)
    }

    fn model_directory(&self, project: Option<&BotProject>, cx: &App) -> Option<String> {
        let host = self.host();
        let mode = self.workspace_mode.get();
        let root = match (mode, project) {
            (WorkspaceMode::Fixed, _) | (_, None) => None,
            (_, Some(project)) => Some(workspace::project_root(project, &host.id).ok()?),
        };
        workspace::working_directory(
            &host.id,
            mode,
            root,
            &self.configured_directory(),
            self.project_subdirectory.read(cx).value().trim(),
        )
        .ok()
    }

    fn include_distributions(&self, names: &[String]) {
        let mut hosts = self.hosts.borrow_mut();
        for name in names {
            let id = format!("wsl:{name}");
            if !hosts.iter().any(|h| h.id == id) {
                hosts.push(BotHostOption {
                    id,
                    label: format!("WSL · {name}"),
                    suggested_directory: "~".into(),
                    online: true,
                });
            }
        }
    }
}

struct Lookup<T> {
    ticket: Cell<usize>,
    closed: Cell<bool>,
    pending: Cell<bool>,
    value: RefCell<Option<T>>,
    error: RefCell<Option<String>>,
}

impl<T> Default for Lookup<T> {
    fn default() -> Self {
        Self {
            ticket: Cell::new(0),
            closed: Cell::new(false),
            pending: Cell::new(false),
            value: RefCell::new(None),
            error: RefCell::new(None),
        }
    }
}

impl<T> Lookup<T> {
    fn start(&self) -> usize {
        let ticket = self.ticket.get().wrapping_add(1);
        self.ticket.set(ticket);
        self.pending.set(true);
        self.error.replace(None);
        ticket
    }

    fn is_current(&self, ticket: usize) -> bool {
        !self.closed.get() && self.ticket.get() == ticket
    }

    fn apply(&self, result: anyhow::Result<T>, window: &mut Window) {
        self.pending.set(false);
        match result {
            Ok(value) => {
                self.value.replace(Some(value));
            }
            Err(error) => {
                self.error.replace(Some(format!("{error:#}")));
            }
        }
        window.refresh();
    }

    fn close(&self, window: &mut Window, cx: &mut App) {
        self.closed.set(true);
        window.close_dialog(cx);
    }
}

struct DirectoryPicker {
    profile: String,
    path: Entity<InputState>,
    folders: Lookup<FolderListing>,
    page_offsets: RefCell<Vec<usize>>,
    scroll: ScrollHandle,
}

#[derive(Clone)]
struct ModelTarget {
    profile: String,
    cli: Option<BotCli>,
    executable: String,
    cwd: String,
}

struct ModelPicker {
    target: ModelTarget,
    search: Entity<InputState>,
    catalog: Lookup<Catalog>,
    page: Rc<Cell<usize>>,
    _search_change: Subscription,
}

impl Workbench {
    pub(in crate::workbench) fn open_bot_form(
        &mut self,
        id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_bot_form_impl(id, None, window, cx);
    }

    pub(super) fn open_bot_form_from_room(
        &mut self,
        on_created: impl Fn(String) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_bot_form_impl(None, Some(Rc::new(on_created)), window, cx);
    }

    fn open_bot_form_impl(
        &mut self,
        id: Option<&str>,
        on_created: Option<Rc<dyn Fn(String)>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let definition = id.and_then(|id| self.bot_store.bots.iter().find(|bot| bot.id == id));
        let mut hosts = vec![BotHostOption {
            id: LOCAL_PROFILE.to_owned(),
            label: "本机".to_owned(),
            suggested_directory: self.bot_directory(LOCAL_PROFILE, cx),
            online: true,
        }];
        hosts.extend(self.wsl_names.iter().map(|name| BotHostOption {
            id: format!("wsl:{name}"),
            label: format!("WSL · {name}"),
            suggested_directory: "~".into(),
            online: true,
        }));
        hosts.extend(self.bot_hosts().iter().map(|host| BotHostOption {
            id: host.id.clone(),
            label: format!("{} · {}", host.name, target(host)),
            suggested_directory: self.bot_directory(&host.id, cx),
            online: self.bot_online(&host.id),
        }));
        if let Some(bot) =
            definition.filter(|bot| !hosts.iter().any(|host| host.id == bot.profile_id))
        {
            hosts.push(BotHostOption {
                id: bot.profile_id.clone(),
                label: crate::bot::wsl::distribution(&bot.profile_id).map_or_else(
                    || "原 SSH 主机不可用".to_owned(),
                    |d| format!("WSL · {d}（未检测到）"),
                ),
                suggested_directory: bot.working_dir.clone(),
                online: false,
            });
        }
        let default_host = self
            .active_tab()
            .and_then(|tab| tab.ssh_profile())
            .and_then(|profile| {
                hosts
                    .iter()
                    .position(|host| host.id == profile.id && host.online)
            })
            .unwrap_or(0);
        let project = self.active_bot_project().cloned();
        let host = definition
            .and_then(|bot| hosts.iter().position(|host| host.id == bot.profile_id))
            .or_else(|| {
                let project = project.as_ref()?;
                hosts.iter().position(|host| host.id == project.profile_id)
            })
            .unwrap_or(default_host);
        let form = Rc::new(BotForm {
            editing: definition.cloned(),
            hosts: RefCell::new(hosts),
            host: Cell::new(host),
            cli: Cell::new(definition.map_or(BotCli::Codex, |bot| bot.cli)),
            bypass_permissions: Cell::new(definition.is_some_and(|bot| bot.bypass_permissions)),
            workspace_read_only: Cell::new(definition.is_some_and(|bot| bot.workspace_read_only)),
            name: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("例如 部署助手")
                    .default_value(definition.map_or("", |bot| &bot.name).to_owned())
            }),
            role: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("例如 发布验证")
                    .default_value(definition.map_or("", |bot| &bot.role).to_owned())
            }),
            color: RefCell::new(definition.map(|bot| bot.color.clone()).unwrap_or_default()),
            avatar: Rc::new(Lookup {
                value: RefCell::new(definition.and_then(|bot| bot.avatar.clone())),
                ..Lookup::default()
            }),
            description: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 4)
                    .placeholder("这个助手负责什么？")
                    .default_value(definition.map_or("", |bot| &bot.description).to_owned())
            }),
            default_model: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("留空沿用 CLI 默认模型")
                    .default_value(definition.map_or("", |bot| &bot.default_model).to_owned())
            }),
            directory: RefCell::new(definition.map(|bot| bot.working_dir.clone())),
            workspace_mode: Cell::new(
                definition.map_or(WorkspaceMode::Project, |bot| bot.workspace_mode),
            ),
            project_subdirectory: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("operators/cummin")
                    .default_value(
                        definition.map_or_else(String::new, |bot| bot.project_subdirectory.clone()),
                    )
            }),
            executable: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("程序或脚本路径")
                    .default_value(definition.map_or("", |bot| &bot.executable).to_owned())
            }),
            error: RefCell::new(None),
        });
        let p = Palette::new(self.settings.light);
        let view = cx.weak_entity();
        let changes = [
            &form.name,
            &form.role,
            &form.default_model,
            &form.executable,
            &form.project_subdirectory,
        ]
        .map(|field| {
            let form = form.clone();
            cx.subscribe_in(field, window, move |_, _, event, window, _| {
                if matches!(event, InputEvent::Change) {
                    form.error.take();
                    window.refresh();
                }
            })
        });
        let description_change = cx.subscribe_in(&form.description, window, {
            let form = form.clone();
            move |_, _, event, window, _| {
                if matches!(event, InputEvent::Change) && form.error.take().is_some() {
                    window.refresh();
                }
            }
        });
        window.open_dialog(cx, move |dialog, window, cx| {
            let _keep = (&changes, &description_change);
            let editing = form.editing.is_some();
            let cli = form.cli.get();
            let mono = Theme::global(cx).mono_font_family.clone();
            let host_menu = form.clone();
            let host_view = view.clone();
            let cli_menu = form.clone();
            let permission_form = form.clone();
            let bypass = form.bypass_permissions.get();
            let read_only = form.workspace_read_only.get();
            let read_only_unsupported = read_only && !cli.supports_workspace_read_only();
            let model_form = form.clone();
            let model_view = view.clone();
            let mode = form.workspace_mode.get();
            let model_cwd = form.model_directory(project.as_ref(), cx);
            let fixed_directory_missing =
                mode == WorkspaceMode::Fixed && form.directory.borrow().is_none();
            let wide = window.viewport_size().width >= px(760.);
            let fields = col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .gap(px(15.))
                .p(px(20.))
                .max_h((window.viewport_size().height - px(145.)).max(px(170.)))
                .overflow_y_scrollbar()
                .id("bot-form-fields")
                .child(
                    assistant_form_section("助手头像", p).child(avatar_form_field(
                        &form.avatar,
                        &view,
                        bot_avatar(
                            &form.name.read(cx).value(),
                            avatar_color(&form.color.borrow()),
                            form.avatar.value.borrow().as_ref(),
                            40.,
                            p,
                        ),
                        "选择助手头像图片",
                        p,
                    )),
                )
                .child(
                    assistant_form_section("执行位置", p).child(form_field(
                        "运行环境",
                        p,
                        button("bot-form-host", form.host().label.clone(), p)
                            .w_full()
                            .min_w_0()
                            .dropdown_caret(true)
                            .icon(icon(
                                if crate::bot::on_device(&form.host().id) {
                                    IconName::Laptop
                                } else {
                                    IconName::Server
                                },
                                13.,
                                p.accent,
                            ))
                            .dropdown_menu(move |mut menu, _, cx| {
                                if let Some(view) = host_view.upgrade() {
                                    host_menu.include_distributions(&view.read(cx).wsl_names);
                                }
                                for (index, host) in host_menu.hosts.borrow().iter().enumerate() {
                                    let form = host_menu.clone();
                                    let label = if crate::bot::on_device(&host.id) {
                                        host.label.clone()
                                    } else {
                                        format!(
                                            "{} · {}",
                                            host.label,
                                            if host.online {
                                                "已连接"
                                            } else {
                                                "未连接"
                                            }
                                        )
                                    };
                                    menu = menu.item(
                                        PopupMenuItem::new(label)
                                            .checked(form.host.get() == index)
                                            .on_click(move |_, window, _| {
                                                if form.host.replace(index) != index {
                                                    form.directory.replace(None);
                                                    form.error.replace(None);
                                                    window.refresh();
                                                }
                                            }),
                                    );
                                }
                                menu
                            }),
                    )),
                )
                .child(
                    bot_workspace_fields(&form, &view, project.as_ref(), p, cx),
                )
                .child(
                    assistant_form_section("CLI 与模型", p)
                        .child(form_field(
                            "CLI",
                            p,
                            button("bot-form-cli", cli.label(), p)
                                .w_full()
                                .dropdown_caret(true)
                                .icon(icon(IconName::SquareTerminal, 13., p.accent))
                                .dropdown_menu(move |mut menu, _, _| {
                                    for option in [
                                        BotCli::Codex,
                                        BotCli::Claude,
                                        BotCli::OpenCode,
                                        BotCli::Pi,
                                        BotCli::Dsh,
                                        BotCli::Custom,
                                    ] {
                                        let form = cli_menu.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(option.label())
                                                .checked(cli == option)
                                                .on_click(move |_, window, _| {
                                                    if form.cli.replace(option) != option {
                                                        form.bypass_permissions.set(false);
                                                    }
                                                    form.error.replace(None);
                                                    window.refresh();
                                                }),
                                        );
                                    }
                                    menu
                                }),
                        ))
                        .child(form_field(
                                "执行权限",
                                p,
                                button(
                                    "bot-form-permissions",
                                    if read_only_unsupported {
                                        "Codex 文件只读沙箱 · 不可用"
                                    } else if read_only {
                                        "Codex 文件只读沙箱"
                                    } else if bypass {
                                        "Bypass"
                                    } else {
                                        "CLI 默认"
                                    },
                                    p,
                                )
                                .w_full()
                                .dropdown_caret(true)
                                .dropdown_menu(move |mut menu, _, _| {
                                    for (allow_bypass, force_read_only, label) in [
                                        (false, false, "CLI 默认"),
                                        (false, true, "Codex 文件只读沙箱"),
                                        (true, false, "Bypass"),
                                    ] {
                                        let form = permission_form.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(label)
                                                .checked(allow_bypass == bypass && force_read_only == read_only)
                                                .disabled(force_read_only && !cli.supports_workspace_read_only())
                                                .on_click(
                                                move |_, window, _| {
                                                    form.bypass_permissions.set(allow_bypass);
                                                    form.workspace_read_only.set(force_read_only);
                                                    form.error.replace(None);
                                                    window.refresh();
                                                },
                                            ),
                                        );
                                    }
                                    menu
                                }),
                        ))
                        .when(read_only && !read_only_unsupported, |el| {
                            el.child(muted(
                                "Codex 文件只读沙箱禁止模型写入项目文件或提升权限。第三方工具与远端服务各自执行权限设置。此模式通过工作台继续任务。",
                                p,
                            ))
                        })
                        .when(!cli.supports_workspace_read_only(), |el| {
                            el.child(muted("当前 CLI 不支持文件只读沙箱。", p))
                        })
                        .when(bypass, |el| {
                                el.child(muted(match cli {
                                    BotCli::OpenCode => "自动批准可批准的操作，保留 CLI 的拒绝规则。",
                                    BotCli::Pi => "Pi 扩展可读取 CAPTERM_BOT_BYPASS_PERMISSIONS=1。Pi 核心没有 Bypass 开关。",
                                    BotCli::Custom => "启动器通过 CAPTERM_BOT_BYPASS_PERMISSIONS=1 读取此设置。",
                                    _ => "任务按所选 CLI 的 Bypass 权限运行。",
                                }, p))
                        })
                        .child(form_field(
                            if cli == BotCli::Custom {
                                "CLI 可执行文件"
                            } else {
                                "CLI 可执行文件（可选）"
                            },
                            p,
                            input(&form.executable, "CLI 可执行文件", p).font_family(mono.clone()),
                        ))
                        .when(cli == BotCli::Custom, |el| {
                            el.child(muted("指定模型可通过 CAPTERM_BOT_MODEL 读取。", p))
                        })
                        .child(form_field(
                            "默认模型（可选）",
                            p,
                            row()
                                .gap(px(6.))
                                .child(
                                    input(&form.default_model, "默认模型", p)
                                        .font_family(mono)
                                        .flex_1(),
                                )
                                .child(
                                    button("bot-form-discover-models", "选择模型…", p)
                                        .h(px(28.))
                                        .disabled(fixed_directory_missing || model_cwd.is_none())
                                        .on_click(move |_, window, cx| {
                                            let Some(cwd) = model_cwd.clone() else {
                                                return;
                                            };
                                            let target = ModelTarget {
                                                profile: model_form.host().id.clone(),
                                                cli: Some(model_form.cli.get()),
                                                executable: model_form
                                                    .executable
                                                    .read(cx)
                                                    .value()
                                                    .to_string(),
                                                cwd,
                                            };
                                            let field = model_form.default_model.clone();
                                            let _ = model_view.update(cx, |view, cx| {
                                                view.open_bot_model_picker(
                                                    target, field, window, cx,
                                                )
                                            });
                                        }),
                                ),
                        ))
                        .when(cli == BotCli::Dsh, |el| {
                            el.child(muted("DeepSeek Harness 使用 provider/model 格式。", p))
                        }),
                )
                .child(
                    assistant_form_section("名称、角色与简介", p)
                        .child(form_field("助手名称", p, input(&form.name, "助手名称", p)))
                        .child(form_field("角色", p, input(&form.role, "角色", p)))
                        .child(form_field(
                            "默认头像颜色",
                            p,
                            button("bot-identity-color", "身份色", p)
                                .dropdown_caret(true)
                                .dropdown_menu({
                                    let form = form.clone();
                                    move |mut menu, _, _| {
                                        for (key, label) in std::iter::once(("", "按名称分配"))
                                            .chain(
                                                navigation::COLORS.into_iter().zip([
                                                    "靛", "紫", "青绿", "沙", "珊瑚", "石板",
                                                ]),
                                            )
                                        {
                                            let form = form.clone();
                                            let selected = form.color.borrow().as_str() == key;
                                            menu = menu.item(
                                                PopupMenuItem::new(label)
                                                    .checked(selected)
                                                    .on_click(move |_, w, _| {
                                                        form.color.replace(key.into());
                                                        w.refresh();
                                                    }),
                                            );
                                        }
                                        menu
                                    }
                                }),
                        ))
                        .child(form_field(
                            "助手介绍（可选）",
                            p,
                            Textarea::new(&form.description)
                                .aria_label("助手介绍")
                                .w_full()
                                .bg(p.input)
                                .border_color(p.line)
                                .rounded(px(6.)),
                        ))
                        .when(!editing, |el| {
                            el.child(muted("留空后会尝试根据工作目录里的 agent.md 生成介绍。", p))
                        }),
                );
            let message = form.error.borrow().clone().or_else(|| {
                if form.avatar.pending.get() {
                    Some("正在读取头像图片…".to_owned())
                } else if fixed_directory_missing {
                    Some("请先浏览并确认工作目录。".to_owned())
                } else if read_only_unsupported {
                    Some("请选择支持只读沙箱的 CLI，或调整执行权限。".to_owned())
                } else {
                    None
                }
            });
            let submit_form = form.clone();
            let submit_view = view.clone();
            let on_created = on_created.clone();
            let submit = primary(
                "bot-form-create",
                if editing { "保存" } else { "创建助手" },
                p,
            )
            .disabled(fixed_directory_missing || read_only_unsupported || form.avatar.pending.get())
            .on_click(move |_, window, cx| {
                let working_dir = submit_form.configured_directory();
                let name = submit_form.name.read(cx).value().trim().to_owned();
                if name.is_empty() {
                    submit_form.error.replace(Some("请输入助手名称。".into()));
                    submit_form.name.focus_handle(cx).focus(window, cx);
                    window.refresh();
                    return;
                }
                let original = submit_form.editing.as_ref();
                let definition = BotDefinition {
                    id: original.map(|bot| bot.id.clone()).unwrap_or_default(),
                    name,
                    role: submit_form.role.read(cx).value().trim().to_owned(),
                    color: submit_form.color.borrow().clone(),
                    avatar: submit_form.avatar.value.borrow().clone(),
                    hidden: original.is_some_and(|bot| bot.hidden),
                    profile_id: submit_form.host().id.clone(),
                    working_dir,
                    workspace_mode: submit_form.workspace_mode.get(),
                    project_subdirectory: submit_form.project_subdirectory.read(cx).value().to_string(),
                    workspace_read_only: submit_form.workspace_read_only.get(),
                    cli: submit_form.cli.get(),
                    bypass_permissions: submit_form.bypass_permissions.get(),
                    description: submit_form.description.read(cx).value().trim().to_owned(),
                    executable: submit_form.executable.read(cx).value().to_string(),
                    default_model: submit_form.default_model.read(cx).value().trim().to_owned(),
                };
                let _ = submit_view.update(cx, |view, cx| {
                    match view.save_bot_definition(original, definition, window, cx) {
                        Ok(id) => {
                            window.close_dialog(cx);
                            if let Some(on_created) = &on_created {
                                on_created(id);
                            } else {
                                view.focus_bot_composer(window, cx);
                            }
                        }
                        Err(error) => {
                            submit_form.error.replace(Some(format!("{error:#}")));
                            window.refresh();
                        }
                    }
                });
            });
            let close_form = form.clone();
            bot_dialog(
                dialog,
                if editing {
                    "编辑助手"
                } else {
                    "新建助手"
                },
                window,
                p,
            )
            .w(px(if wide { 650. } else { 448. }).min(window.viewport_size().width - px(30.)))
            .on_close(move |_, _, _| close_form.avatar.closed.set(true))
            .child(row().items_start().child(fields).when(wide, |r| {
                r.child(
                    col()
                        .w(px(178.))
                        .flex_shrink_0()
                        .gap(px(10.))
                        .p(px(17.))
                        .border_l_1()
                        .border_color(p.line)
                        .child(heading("预览"))
                        .child(
                            col()
                                .gap(px(8.))
                                .p(px(12.))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(p.line)
                                .bg(p.panel)
                                .child(bot_avatar(
                                    &form.name.read(cx).value(),
                                    avatar_color(&form.color.borrow()),
                                    form.avatar.value.borrow().as_ref(),
                                    40.,
                                    p,
                                ))
                                .child(heading(form.name.read(cx).value().to_string()).truncate())
                                .child(
                                    muted(form.role.read(cx).value().to_string(), p).line_clamp(2),
                                )
                                .child(muted(form.host().label, p).line_clamp(2))
                                .child(muted(form.cli.get().label(), p)),
                        ),
                )
            }))
            .footer(
                dialog_buttons(p)
                    .when_some(message, |row, message| {
                        row.child(
                            muted(message.clone(), p)
                                .id("bot-form-message")
                                .flex_1()
                                .min_w_0()
                                .text_color(p.warn)
                                .line_clamp(2)
                                .tooltip(move |window, cx| {
                                    Tooltip::new(message.clone()).build(window, cx)
                                }),
                        )
                    })
                    .child(cancel_button(p))
                    .child(submit),
            )
        });
    }

    pub(super) fn open_bot_folder_picker(
        &mut self,
        profile: String,
        initial: String,
        on_select: impl Fn(String, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on_select = Rc::new(on_select);
        let picker = Rc::new(DirectoryPicker {
            profile,
            path: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("输入目录路径")
                    .default_value(initial.clone())
            }),
            folders: Lookup::default(),
            page_offsets: RefCell::new(vec![0]),
            scroll: ScrollHandle::new(),
        });
        let dialog_picker = picker.clone();
        let p = Palette::new(self.settings.light);
        let weak = cx.weak_entity();
        window.open_dialog(cx, move |dialog, window, cx| {
            let picker = dialog_picker.clone();
            let close = picker.clone();
            let header = picker.clone();
            let cancel = picker.clone();
            let confirm = picker.clone();
            let on_select = on_select.clone();
            let listing = picker.folders.value.borrow();
            let path = listing
                .as_ref()
                .filter(|listing| {
                    listing.selectable && picker.path.read(cx).value().as_ref() == listing.path
                })
                .map(|listing| listing.path.clone());
            let mono = Theme::global(cx).mono_font_family.clone();
            let helper = folder_navigation(&picker, &weak, listing.as_ref(), p, &mono);
            let height = px(470.).min((window.viewport_size().height - px(80.)).max(px(0.)));
            bot_dialog_with_close(
                dialog,
                "选择工作目录",
                window,
                p,
                move |window, cx| header.folders.close(window, cx),
            )
            .w(px(540.).min(window.viewport_size().width - px(28.)))
            .h(height)
            .on_close(move |_, _, _| close.folders.closed.set(true))
            .child(
                col().gap(px(7.)).p(px(12.)).child(helper).child(
                    col()
                        .relative()
                        .flex_shrink_0()
                        .child(
                            col()
                                .id("bot-folder-list")
                                // The dialog body also scrolls. Give the list its own
                                // bounded viewport below the header and above the footer.
                                .h((height - px(185.)).max(px(0.)))
                                .flex_shrink_0()
                                .gap(px(3.))
                                .overflow_y_scroll()
                                .track_scroll(&picker.scroll)
                                .when(picker.folders.pending.get(), |el| {
                                    el.child(muted("正在读取目录…", p))
                                })
                                .children(
                                    picker
                                        .folders
                                        .error
                                        .borrow()
                                        .as_ref()
                                        .map(|error| muted(error.clone(), p).text_color(p.warn)),
                                )
                                .children(
                                    listing
                                        .as_ref()
                                        .into_iter()
                                        .flat_map(|listing| listing.folders.iter())
                                        .enumerate()
                                        .map(|(index, (label, directory))| {
                                            frame_folder_button(
                                                index, label, directory, &picker, &weak, p,
                                            )
                                        }),
                                )
                                .when(
                                    listing
                                        .as_ref()
                                        .is_some_and(|listing| listing.folders.is_empty())
                                        && !picker.folders.pending.get(),
                                    |el| el.child(muted("此目录没有子目录。", p)),
                                ),
                        )
                        .child(Scrollbar::vertical(&picker.scroll).mode(ScrollbarMode::Always)),
                ),
            )
            .footer(
                dialog_buttons(p)
                    .child(
                        button("bot-folder-cancel", "取消", p)
                            .on_click(move |_, window, cx| cancel.folders.close(window, cx)),
                    )
                    .child(
                        primary("bot-folder-confirm", "选择此目录", p)
                            .disabled(
                                path.is_none()
                                    || picker.folders.pending.get()
                                    || picker.folders.error.borrow().is_some(),
                            )
                            .on_click(move |_, window, cx| {
                                if let Some(path) = path.as_ref().filter(|path| {
                                    confirm.path.read(cx).value().as_ref() == path.as_str()
                                }) {
                                    on_select(path.clone(), window, cx);
                                    confirm.folders.close(window, cx);
                                }
                            }),
                    ),
            )
        });
        self.load_bot_folder(picker, initial, 0, window, cx);
    }

    fn load_bot_folder(
        &mut self,
        picker: Rc<DirectoryPicker>,
        path: String,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ticket = picker.folders.start();
        let profile = picker.profile.clone();
        let expected_path = picker.path.read(cx).value();
        let callback =
            move |result: anyhow::Result<FolderListing>, window: &mut Window, cx: &mut App| {
                if !picker.folders.is_current(ticket) {
                    return;
                }
                if picker.path.read(cx).value() != expected_path {
                    picker.folders.pending.set(false);
                    window.refresh();
                    return;
                }
                if let Ok(listing) = &result {
                    picker.scroll.set_offset(point(px(0.), px(0.)));
                    let path = listing.path.clone();
                    picker
                        .path
                        .update(cx, |input, cx| input.set_value(path, window, cx));
                    let mut offsets = picker.page_offsets.borrow_mut();
                    if offset == 0 {
                        *offsets = vec![0];
                    } else if let Some(index) = offsets.iter().position(|value| *value == offset) {
                        offsets.truncate(index + 1);
                    } else {
                        offsets.push(offset);
                    }
                }
                picker.folders.apply(result, window);
            };
        if offset == 0 {
            self.browse_bot_folders(&profile, &path, window, cx, callback);
        } else {
            self.browse_bot_folders_page(&profile, &path, offset, window, cx, callback);
        }
    }

    pub(super) fn open_composer_model_picker(
        &mut self,
        bot: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = if let Some(id) = bot {
            let Some(bot) = self.bot_store.bots.iter().find(|item| item.id == id) else {
                return;
            };
            let cwd = match self.bot_workspace_directory(bot, self.active_bot_conversation()) {
                Ok(cwd) => cwd,
                Err(error) => {
                    self.show_bot_ui_error(error, cx);
                    return;
                }
            };
            ModelTarget {
                profile: bot.profile_id.clone(),
                cli: Some(bot.cli),
                executable: bot.executable.clone(),
                cwd,
            }
        } else {
            let choice = self.selected_coordinator();
            let project = self.active_bot_project();
            ModelTarget {
                profile: project.map_or_else(|| choice.profile_id(), |p| p.profile_id.clone()),
                cli: choice.cli,
                executable: choice.executable.clone(),
                cwd: project.map_or_else(
                    || {
                        self.active_bot_conversation()
                            .map(|room| room.working_dir.as_str())
                            .filter(|cwd| !cwd.is_empty())
                            .unwrap_or("~")
                            .to_owned()
                    },
                    |p| p.working_dir.clone(),
                ),
            }
        };
        let field = self.bot_ui.model.clone();
        self.open_bot_model_picker(target, field, window, cx);
    }

    fn open_bot_model_picker(
        &mut self,
        target: ModelTarget,
        field: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索模型名称"));
        let page = Rc::new(Cell::new(0));
        let reset_page = page.clone();
        let picker = Rc::new(ModelPicker {
            target,
            search: search.clone(),
            catalog: Lookup::default(),
            page,
            _search_change: window.subscribe(
                &search,
                cx,
                move |_, event: &InputEvent, window, _| {
                    if matches!(event, InputEvent::Change) {
                        reset_page.set(0);
                        window.refresh();
                    }
                },
            ),
        });
        let dialog_picker = picker.clone();
        let p = Palette::new(self.settings.light);
        let weak = cx.weak_entity();
        window.open_dialog(cx, move |dialog, window, cx| {
            let picker = dialog_picker.clone();
            let close = picker.clone();
            let header = picker.clone();
            let cancel = picker.clone();
            let manual = picker.clone();
            let inherit = picker.clone();
            let manual_field = field.clone();
            let inherit_field = field.clone();
            let refresh = picker.clone();
            let refresh_view = weak.clone();
            let available = picker.catalog.value.borrow();
            let query = picker.search.read(cx).value().trim().to_lowercase();
            let filtered = available
                .iter()
                .flat_map(|catalog| catalog.models.iter())
                .filter(|model| query.is_empty() || model.to_lowercase().contains(&query));
            let pages = filtered.clone().count().div_ceil(15).max(1);
            let page = picker.page.get().min(pages - 1);
            let label = available.as_ref().map(|catalog| catalog.source.clone());
            let existing = field.read(cx).value();
            bot_dialog_with_close(dialog, "选择模型", window, p, move |window, cx| {
                header.catalog.close(window, cx)
            })
            .w(px(530.).min(window.viewport_size().width - px(28.)))
            .on_close(move |_, _, _| close.catalog.closed.set(true))
            .child(
                col()
                    .gap(px(7.))
                    .p(px(12.))
                    .child(
                        row()
                            .gap(px(6.))
                            .child(input(&picker.search, "搜索模型", p).flex_1())
                            .child(
                                button("bot-model-catalog-refresh", "刷新", p)
                                    .h(px(28.))
                                    .disabled(picker.catalog.pending.get())
                                    .on_click(move |_, window, cx| {
                                        let picker = refresh.clone();
                                        let _ = refresh_view.update(cx, |view, cx| {
                                            view.load_bot_catalog(picker, true, window, cx)
                                        });
                                    }),
                            ),
                    )
                    .children(label.map(|label| muted(label, p).truncate()))
                    .when(picker.catalog.pending.get(), |el| {
                        el.child(muted("正在读取机器上的模型列表…", p))
                    })
                    .children(
                        picker
                            .catalog
                            .error
                            .borrow()
                            .as_ref()
                            .map(|error| muted(error.clone(), p).text_color(p.warn)),
                    )
                    .when(
                        available
                            .as_ref()
                            .is_some_and(|catalog| catalog.models.is_empty()),
                        |el| el.child(muted("该 CLI 未返回可用模型。可以手动输入模型。", p)),
                    )
                    .child(
                        col()
                            .min_h_0()
                            .gap(px(3.))
                            .max_h((window.viewport_size().height - px(260.)).max(px(105.)))
                            .overflow_y_scrollbar()
                            .id(("bot-model-catalog-list", page))
                            .children(filtered.skip(page * 15).take(15).enumerate().map(
                                |(index, model)| {
                                    let model = model.clone();
                                    let field = field.clone();
                                    let picker = picker.clone();
                                    button(("bot-catalog-model", index), model.clone(), p)
                                        .h(px(28.))
                                        .w_full()
                                        .justify_start()
                                        .when(model.as_str() == existing.as_ref(), |el| {
                                            el.bg(p.tint).text_color(p.accent)
                                        })
                                        .on_click(move |_, window, cx| {
                                            field.update(cx, |input, cx| {
                                                input.set_value(model.clone(), window, cx)
                                            });
                                            picker.catalog.close(window, cx);
                                        })
                                },
                            )),
                    )
                    .when(pages > 1, |el| {
                        el.child(model_page_controls(&picker, page, pages, p))
                    }),
            )
            .child(
                dialog_buttons(p)
                    .child(
                        button("bot-catalog-cancel", "取消", p)
                            .on_click(move |_, window, cx| cancel.catalog.close(window, cx)),
                    )
                    .child(button("bot-catalog-default", "使用默认", p).on_click(
                        move |_, window, cx| {
                            inherit_field.update(cx, |input, cx| input.clean(window, cx));
                            inherit.catalog.close(window, cx);
                        },
                    ))
                    .child(primary("bot-catalog-manual", "手动输入", p).on_click(
                        move |_, window, cx| {
                            manual.catalog.close(window, cx);
                            manual_field.focus_handle(cx).focus(window, cx);
                        },
                    )),
            )
        });
        self.load_bot_catalog(picker, false, window, cx);
    }

    fn load_bot_catalog(
        &mut self,
        picker: Rc<ModelPicker>,
        refresh: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ticket = picker.catalog.start();
        let target = picker.target.clone();
        self.discover_bot_models(
            &target.profile,
            target.cli,
            &target.executable,
            &target.cwd,
            refresh,
            window,
            cx,
            move |result, window, _| {
                if picker.catalog.is_current(ticket) {
                    picker.page.set(0);
                    picker.catalog.apply(result, window);
                }
            },
        );
    }
}

fn folder_navigation(
    picker: &Rc<DirectoryPicker>,
    weak: &WeakEntity<Workbench>,
    listing: Option<&FolderListing>,
    p: Palette,
    mono: &SharedString,
) -> Div {
    let direct = picker.clone();
    let direct_view = weak.clone();
    let parent = listing.and_then(|listing| listing.parent.clone());
    let up = picker.clone();
    let up_view = weak.clone();
    let pending = picker.folders.pending.get();
    col()
        .flex_shrink_0()
        .gap(px(5.))
        .child(
            row()
                .gap(px(5.))
                .child(
                    icon_tool("bot-folder-parent", IconName::ArrowUp, "上一级", p)
                        .disabled(parent.is_none() || pending)
                        .on_click(move |_, window, cx| {
                            if let Some(parent) = parent.clone() {
                                request_folder(&up, &up_view, parent, 0, window, cx);
                            }
                        }),
                )
                .child(
                    input(&picker.path, "目录路径", p)
                        .font_family(mono.clone())
                        .flex_1(),
                )
                .child(button("bot-folder-go", "转到", p).h(px(28.)).on_click(
                    move |_, window, cx| {
                        let path = direct.path.read(cx).value().trim().to_owned();
                        request_folder(&direct, &direct_view, path, 0, window, cx);
                    },
                )),
        )
        .children(listing.map(|listing| {
            let prior = picker
                .page_offsets
                .borrow()
                .iter()
                .rev()
                .nth(1)
                .copied()
                .unwrap_or(0);
            let next = listing.offset + listing.folders.len();
            let previous_path = listing.path.clone();
            let next_path = listing.path.clone();
            let prev_picker = picker.clone();
            let next_picker = picker.clone();
            let prev_view = weak.clone();
            let next_view = weak.clone();
            row()
                .gap(px(6.))
                .justify_between()
                .child(
                    muted(
                        if listing.path.is_empty() {
                            "可用磁盘".to_owned()
                        } else {
                            listing.path.clone()
                        },
                        p,
                    )
                    .truncate()
                    .flex_1(),
                )
                .when(listing.offset > 0 || listing.truncated, |row| {
                    row.child(
                        icon_tool(
                            "bot-folder-prev-page",
                            IconName::ChevronLeft,
                            "上一页目录",
                            p,
                        )
                        .disabled(listing.offset == 0 || pending)
                        .on_click(move |_, window, cx| {
                            request_folder(
                                &prev_picker,
                                &prev_view,
                                previous_path.clone(),
                                prior,
                                window,
                                cx,
                            )
                        }),
                    )
                    .child(
                        icon_tool(
                            "bot-folder-next-page",
                            IconName::ChevronRight,
                            "下一页目录",
                            p,
                        )
                        .disabled(!listing.truncated || pending)
                        .on_click(move |_, window, cx| {
                            request_folder(
                                &next_picker,
                                &next_view,
                                next_path.clone(),
                                next,
                                window,
                                cx,
                            )
                        }),
                    )
                })
        }))
}

fn frame_folder_button(
    index: usize,
    label: &str,
    directory: &str,
    picker: &Rc<DirectoryPicker>,
    weak: &WeakEntity<Workbench>,
    p: Palette,
) -> Button {
    let picker = picker.clone();
    let weak = weak.clone();
    let directory = directory.to_owned();
    button(("bot-folder-entry", index), label.to_owned(), p)
        .flex_shrink_0()
        .h(px(27.))
        .w_full()
        .justify_start()
        .icon(icon(IconName::Folder, 13., p.accent))
        .disabled(picker.folders.pending.get())
        .tooltip(directory.clone())
        .on_click(move |_, window, cx| {
            request_folder(&picker, &weak, directory.clone(), 0, window, cx)
        })
}

fn request_folder(
    picker: &Rc<DirectoryPicker>,
    weak: &WeakEntity<Workbench>,
    path: String,
    offset: usize,
    window: &mut Window,
    cx: &mut App,
) {
    let picker = picker.clone();
    let _ = weak.update(cx, |view, cx| {
        view.load_bot_folder(picker, path, offset, window, cx)
    });
    window.refresh();
}

fn model_page_controls(picker: &Rc<ModelPicker>, page: usize, pages: usize, p: Palette) -> Div {
    let previous = picker.clone();
    let next = picker.clone();
    row()
        .justify_end()
        .gap(px(5.))
        .child(
            icon_tool(
                "bot-model-prev-page",
                IconName::ChevronLeft,
                "上一页模型",
                p,
            )
            .disabled(page == 0)
            .on_click(move |_, window, _| {
                previous.page.set(page - 1);
                window.refresh();
            }),
        )
        .child(muted(format!("{} / {}", page + 1, pages), p))
        .child(
            icon_tool(
                "bot-model-next-page",
                IconName::ChevronRight,
                "下一页模型",
                p,
            )
            .disabled(page + 1 >= pages)
            .on_click(move |_, window, _| {
                next.page.set(page + 1);
                window.refresh();
            }),
        )
}

fn bot_workspace_fields(
    form: &Rc<BotForm>,
    view: &WeakEntity<Workbench>,
    project: Option<&BotProject>,
    p: Palette,
    cx: &App,
) -> Div {
    let mode = form.workspace_mode.get();
    let mode_form = form.clone();
    let path = form.directory.borrow().clone();
    let preview = form.model_directory(project, cx);
    assistant_form_section("工作目录", p)
        .child(form_field(
            "目录模式",
            p,
            button("bot-form-workspace-mode", workspace_mode_label(mode), p)
                .w_full()
                .dropdown_caret(true)
                .dropdown_menu(move |mut menu, _, _| {
                    for choice in [
                        WorkspaceMode::Project,
                        WorkspaceMode::ProjectSubdirectory,
                        WorkspaceMode::Fixed,
                    ] {
                        let form = mode_form.clone();
                        menu = menu.item(
                            PopupMenuItem::new(workspace_mode_label(choice))
                                .checked(choice == form.workspace_mode.get())
                                .on_click(move |_, window, _| {
                                    form.workspace_mode.set(choice);
                                    form.error.replace(None);
                                    window.refresh();
                                }),
                        );
                    }
                    menu
                }),
        ))
        .when(mode == WorkspaceMode::ProjectSubdirectory, |el| {
            el.child(form_field(
                "项目内相对路径",
                p,
                input(&form.project_subdirectory, "项目内相对路径", p),
            ))
        })
        .when(mode == WorkspaceMode::Fixed, |el| {
            let browse_form = form.clone();
            let browse_view = view.clone();
            let displayed_path = path.unwrap_or_else(|| "选择并确认目录".into());
            el.child(form_field(
                "目录路径",
                p,
                row()
                    .gap(px(6.))
                    .child(
                        row()
                            .id("bot-form-directory")
                            .h(px(28.))
                            .flex_1()
                            .min_w_0()
                            .gap(px(5.))
                            .px(px(7.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(p.line)
                            .bg(p.input)
                            .child(icon(IconName::Folder, 13., p.dim))
                            .child(muted(displayed_path.clone(), p).truncate())
                            .tooltip(move |window, cx| {
                                Tooltip::new(displayed_path.clone()).build(window, cx)
                            }),
                    )
                    .child(
                        button("bot-form-browse-directory", "浏览…", p)
                            .h(px(28.))
                            .on_click(move |_, window, cx| {
                                let form = browse_form.clone();
                                let profile = form.host().id;
                                let expected = profile.clone();
                                let initial = form.configured_directory();
                                let _ = browse_view.update(cx, |view, cx| {
                                    view.open_bot_folder_picker(
                                        profile,
                                        initial,
                                        move |path, window, _| {
                                            if form.host().id == expected {
                                                form.directory.replace(Some(path));
                                                form.error.replace(None);
                                                window.refresh();
                                            }
                                        },
                                        window,
                                        cx,
                                    )
                                });
                            }),
                    ),
            ))
        })
        .when_some(project, |el, project| {
            let host = form.host();
            match workspace::project_root(project, &host.id) {
                Ok(root) if mode == WorkspaceMode::Fixed => {
                    if form.directory.borrow().as_deref() == Some(root) {
                        el
                    } else {
                        el.child(muted(
                            format!(
                                "固定目录与项目根目录 {} 分开使用",
                                crate::config::display_path(root)
                            ),
                            p,
                        ))
                    }
                }
                Ok(_) => el.children(preview.map(|path| {
                    muted(
                        format!("当前项目 · {}", crate::config::display_path(&path)),
                        p,
                    )
                    .line_clamp(2)
                })),
                Err(_) => el.child(
                    muted("当前项目尚未为此执行环境配置工作目录映射。", p).text_color(p.warn),
                ),
            }
        })
        .when(project.is_none() && mode != WorkspaceMode::Fixed, |el| {
            el.child(muted(
                "文件夹项目使用项目绑定。默认项目未设置工作目录时沿用助手目录。",
                p,
            ))
        })
}

fn workspace_mode_label(mode: WorkspaceMode) -> &'static str {
    match mode {
        WorkspaceMode::Project => "跟随项目",
        WorkspaceMode::ProjectSubdirectory => "项目子目录",
        WorkspaceMode::Fixed => "固定目录",
    }
}

fn avatar_form_field(
    avatar: &Rc<Lookup<Arc<Image>>>,
    view: &WeakEntity<Workbench>,
    preview: Div,
    prompt: &'static str,
    p: Palette,
) -> Div {
    let choose_avatar = avatar.clone();
    let choose_view = view.clone();
    let reset_avatar = avatar.clone();
    let pending = avatar.pending.get();
    col()
        .gap(px(7.))
        .child(
            row()
                .gap(px(8.))
                .flex_wrap()
                .child(preview)
                .child(
                    button("bot-form-avatar-select", "选择图片…", p)
                        .icon(icon(IconName::FolderOpen, 13., p.muted))
                        .disabled(pending)
                        .on_click(move |_, window, cx| {
                            let avatar = choose_avatar.clone();
                            let _ = choose_view.update(cx, |view, cx| {
                                let ticket = avatar.start();
                                window.refresh();
                                view.choose_bot_avatar_image(
                                    prompt,
                                    window,
                                    cx,
                                    move |_, loaded, window, _| {
                                        if avatar.is_current(ticket) {
                                            match loaded {
                                                Some(result) => avatar.apply(result, window),
                                                None => {
                                                    avatar.pending.set(false);
                                                    window.refresh();
                                                }
                                            }
                                        }
                                    },
                                );
                            });
                        }),
                )
                .when(avatar.value.borrow().is_some(), |row| {
                    row.child(
                        button("bot-form-avatar-reset", "恢复默认头像", p)
                            .disabled(pending)
                            .on_click(move |_, window, _| {
                                reset_avatar.value.replace(None);
                                reset_avatar.error.replace(None);
                                window.refresh();
                            }),
                    )
                }),
        )
        .child(
            muted(
                if pending {
                    "正在读取头像图片…"
                } else {
                    "PNG、JPG 或 WebP，最多 8 MiB。"
                },
                p,
            )
            .text_size(ui_text(11.)),
        )
        .children(
            avatar
                .error
                .borrow()
                .as_ref()
                .map(|error| muted(error.clone(), p).text_color(p.warn)),
        )
}

fn assistant_form_section(label: &'static str, p: Palette) -> Div {
    col()
        .gap(px(7.))
        .flex_shrink_0()
        .child(heading(label).pb(px(5.)).border_b_1().border_color(p.line))
}
