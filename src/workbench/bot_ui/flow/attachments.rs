use super::*;

pub(super) fn attachment_height(compact: bool) -> Pixels {
    px(if compact { 68. } else { 88. })
}

impl Workbench {
    pub(super) fn bot_image_attachments(
        &self,
        id: &str,
        images: &[ImageAttachment],
        draft: bool,
        compact: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if images.is_empty() {
            return None;
        }
        let width = px(if compact { 88. } else { 112. });
        let height = attachment_height(compact);
        let thumbnails = row()
            .h(height)
            .min_w_0()
            .w_full()
            .flex_shrink_0()
            .gap(px(8.))
            .overflow_x_scrollbar()
            .id(format!("{id}-images"))
            .children(images.iter().enumerate().map(|(index, attachment)| {
                let tile_id = format!("{id}-image-{index}");
                let image = attachment.clone();
                let remove = attachment.clone();
                let number = index + 1;
                div()
                    .relative()
                    .w(width)
                    .h(height)
                    .flex_shrink_0()
                    .child(
                        Button::new(tile_id.clone())
                            .ghost()
                            .size_full()
                            .p_0()
                            .rounded(px(8.))
                            .overflow_hidden()
                            .border_1()
                            .border_color(p.line)
                            .bg(p.hover)
                            .accessibility_label(format!("查看图片 {number}"))
                            .child(bot_attachment_image(
                                attachment,
                                size(width - px(2.), height - px(2.)),
                                p,
                            ))
                            .on_click(cx.listener(move |_, _, window, cx| {
                                open_bot_attachment_image(image.clone(), p, window, cx);
                            })),
                    )
                    .when(draft, |tile| {
                        tile.child(
                            div().absolute().top(px(4.)).right(px(4.)).occlude().child(
                                Button::new(format!("{tile_id}-remove"))
                                    .ghost()
                                    .size(px(22.))
                                    .p_0()
                                    .rounded(px(5.))
                                    .bg(p.raised)
                                    .border_1()
                                    .border_color(p.line)
                                    .accessibility_label(format!("移除图片 {number}"))
                                    .tooltip("移除图片")
                                    .child(icon(IconName::X, 14., p.ink))
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.bot_ui.images.retain(|image| image != &remove);
                                        view.focus_bot_composer(window, cx);
                                        cx.notify();
                                    })),
                            ),
                        )
                    })
            }));
        Some(
            div()
                .min_w_0()
                .w_full()
                .flex_shrink_0()
                .when(draft, |strip| strip.pt(px(8.)).pl(px(10.)).pr(px(34.)))
                .child(thumbnails)
                .into_any_element(),
        )
    }
}

fn bot_attachment_image(
    attachment: &ImageAttachment,
    dimensions: Size<Pixels>,
    p: Palette,
) -> AnyElement {
    match attachment.path() {
        Ok(path) => img(path)
            .w(dimensions.width)
            .h(dimensions.height)
            .flex_shrink_0()
            .object_fit(ObjectFit::Contain)
            .with_fallback(move || missing_attachment_image(p).into_any_element())
            .into_any_element(),
        Err(_) => missing_attachment_image(p).into_any_element(),
    }
}

fn missing_attachment_image(p: Palette) -> Div {
    row()
        .size_full()
        .justify_center()
        .gap(px(5.))
        .child(icon(IconName::ImageOff, 14., p.dim))
        .child(muted("图片不可用", p).text_size(ui_text(11.)))
}

fn open_bot_attachment_image(
    attachment: ImageAttachment,
    p: Palette,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, window, _| {
        let viewport = window.viewport_size();
        let width = (viewport.width * 0.84).min(px(900.));
        let height = (viewport.height * 0.72).min(px(680.));
        bot_dialog(dialog, "图片预览", window, p).w(width).child(
            row()
                .w_full()
                .h(height)
                .justify_center()
                .bg(p.base)
                .child(bot_attachment_image(
                    &attachment,
                    size(width - px(22.), height - px(20.)),
                    p,
                )),
        )
    });
}
