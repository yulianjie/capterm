use super::*;
use crate::workbench::{
    bot_links::{FileLink, LinkOrigin},
    files::link,
};

pub(super) struct FilePreview {
    id: u64,
    profile: String,
    file: FileLink,
    pub(super) zoomed: bool,
    content: Option<Result<link::Content, String>>,
    loading: Option<tokio::task::AbortHandle>,
}

impl Drop for FilePreview {
    fn drop(&mut self) {
        if let Some(loading) = self.loading.take() {
            loading.abort();
        }
    }
}

impl FilePreview {
    fn path(&self) -> String {
        if self.profile == crate::bot::LOCAL_PROFILE {
            std::path::Path::new(&self.file.directory)
                .join(&self.file.name)
                .display()
                .to_string()
        } else {
            format!(
                "{}/{}",
                self.file.directory.trim_end_matches('/'),
                self.file.name
            )
        }
    }
}

impl Workbench {
    pub(in crate::workbench) fn preview_bot_file(
        &mut self,
        profile: String,
        file: FileLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_local_link = None;
        self.bot_link_generation = self.bot_link_generation.wrapping_add(1);
        let id = self.new_id();
        self.bot_ui.shell.nav_overlay = false;
        self.bot_ui.file_preview = Some(FilePreview {
            id,
            profile: profile.clone(),
            file: file.clone(),
            zoomed: self.bot_panel_zoomed(),
            content: None,
            loading: None,
        });
        cx.notify();
        let loading = self.lookup(
            &profile,
            window,
            cx,
            move |target| link::read(target, file),
            move |view, mut result, window, cx| {
                let Some(preview) = view.bot_ui.file_preview.as_mut().filter(|p| p.id == id) else {
                    return;
                };
                preview.loading = None;
                if let Ok(link::Loaded::Markdown(_, batch)) = &mut result
                    && let Some(batch) = batch.take()
                {
                    let task = view.runtime.spawn(batch.load());
                    preview.loading = Some(task.abort_handle());
                    cx.spawn(async move |view, cx| {
                        let Ok(images) = task.await else { return };
                        let _ = view.update(cx, |view, cx| {
                            if let Some(preview) =
                                view.bot_ui.file_preview.as_mut().filter(|p| p.id == id)
                                && let Some(Ok(content)) = &mut preview.content
                            {
                                preview.loading = None;
                                content.set_images(images, cx);
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
                preview.content = Some(
                    result
                        .map(|data| data.install(&preview.file, window, cx))
                        .map_err(|error| format!("{error:#}")),
                );
                cx.notify();
            },
        );
        if let Some(preview) = &mut self.bot_ui.file_preview {
            preview.loading = loading;
        }
    }

    pub(in crate::workbench) fn close_bot_file_preview(&mut self, cx: &mut Context<Self>) -> bool {
        if self.bot_ui.file_preview.take().is_none() {
            return false;
        }
        self.pending_local_link = None;
        self.bot_link_generation = self.bot_link_generation.wrapping_add(1);
        cx.notify();
        true
    }

    pub(super) fn bot_file_preview_panel(
        &self,
        preview: &FilePreview,
        viewport: Size<Pixels>,
        p: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let zoomed = preview.zoomed;
        let header_height = px(48.);
        let info_height = px(76.);
        let path = preview.path();
        let host = if let Some(distro) = crate::bot::wsl::distribution(&preview.profile) {
            format!("WSL · {distro}")
        } else if let Some(host) = self.bot_profile(&preview.profile) {
            format!("SSH · {}", host.name)
        } else if preview.profile == crate::bot::LOCAL_PROFILE {
            "本机".into()
        } else {
            "SSH".into()
        };
        let name = &preview.file.name;
        let title = match preview.file.position {
            Some(pos) => format!("{name}:{}:{}", pos.line + 1, pos.character + 1),
            None => name.clone(),
        };
        let header = row()
            .h(header_height)
            .px(px(10.))
            .gap(px(6.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.line)
            .child(icon(IconName::FileText, 16., p.accent))
            .child(
                div()
                    .id("bot-preview-title")
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_size(ui_text(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title.clone())
                    .tooltip(move |w, c| Tooltip::new(title.clone()).build(w, c)),
            )
            .child(
                icon_tool(
                    "bot-preview-zoom",
                    if zoomed {
                        IconName::Minimize2
                    } else {
                        IconName::Maximize2
                    },
                    if zoomed { "还原" } else { "放大" },
                    p,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    if let Some(preview) = &mut view.bot_ui.file_preview {
                        preview.zoomed = !preview.zoomed;
                        cx.notify();
                    }
                })),
            )
            .child(
                icon_tool("bot-preview-close", IconName::X, "关闭预览 (Esc)", p).on_click(
                    cx.listener(|view, _, _, cx| {
                        view.close_bot_file_preview(cx);
                    }),
                ),
            );
        let info = col()
            .h(info_height)
            .px(px(12.))
            .py(px(9.))
            .gap(px(6.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.line)
            .child(
                row()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(ui_text(12.))
                            .text_color(p.muted)
                            .min_w_0()
                            .truncate()
                            .flex_1()
                            .child(host),
                    )
                    .child(
                        button("bot-preview-terminal", "在终端中打开", p)
                            .icon(IconName::Terminal)
                            .h(px(27.))
                            .text_color(p.accent)
                            .tooltip("切换到对应的终端并定位文件")
                            .on_click(cx.listener(|view, _, window, cx| {
                                if let Some(preview) = &view.bot_ui.file_preview {
                                    view.open_bot_file_in_terminal(
                                        preview.profile.clone(),
                                        preview.file.clone(),
                                        window,
                                        cx,
                                    );
                                }
                            })),
                    ),
            )
            .child(
                row()
                    .gap(px(4.))
                    .child(
                        div()
                            .id("bot-preview-path")
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_size(ui_text(11.5))
                            .text_color(p.dim)
                            .child(path.clone())
                            .tooltip(move |w, c| Tooltip::new(path.clone()).build(w, c)),
                    )
                    .child(
                        icon_tool("bot-preview-copy", IconName::Copy, "复制路径", p).on_click(
                            cx.listener(|view, _, _, cx| {
                                if let Some(preview) = &view.bot_ui.file_preview {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        preview.path(),
                                    ));
                                }
                            }),
                        ),
                    ),
            );
        let body = match &preview.content {
            Some(Ok(content)) => {
                let owner = cx.weak_entity();
                let origin = LinkOrigin {
                    profile: preview.profile.clone(),
                    directory: preview.file.directory.clone(),
                };
                content.render(
                    preview.id,
                    name,
                    size(
                        viewport.width,
                        viewport.height - header_height - info_height,
                    ),
                    p,
                    move |destination, window, cx| {
                        let _ = owner.update(cx, |view, cx| {
                            view.open_bot_file_link(Some(origin.clone()), destination, window, cx);
                        });
                    },
                    cx,
                )
            }
            Some(Err(message)) => col()
                .p(px(16.))
                .gap(px(10.))
                .items_start()
                .child(
                    div()
                        .text_color(p.muted)
                        .text_size(ui_text(13.))
                        .child(message.clone()),
                )
                .child(button("bot-preview-retry", "重试", p).on_click(cx.listener(
                    |view, _, window, cx| {
                        if let Some(preview) = &view.bot_ui.file_preview {
                            view.preview_bot_file(
                                preview.profile.clone(),
                                preview.file.clone(),
                                window,
                                cx,
                            );
                        }
                    },
                )))
                .into_any_element(),
            None => div()
                .p(px(16.))
                .text_color(p.muted)
                .text_size(ui_text(13.))
                .child("正在读取文件…")
                .into_any_element(),
        };
        col()
            .id("bot-file-preview")
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(p.panel)
            .text_color(p.ink)
            .child(header)
            .child(info)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .bg(p.base)
                    .child(body),
            )
            .into_any_element()
    }
}
