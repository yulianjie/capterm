use super::*;

// Keep ScrollHandle and the existing nested anchors. A measured row can leave
// the element tree without changing the scroll range or the gaps between rows.
#[derive(Clone, Copy, Debug)]
struct Measurement {
    top: Pixels,
    height: Pixels,
}

impl Measurement {
    fn outside(self, offset: Pixels, height: Pixels, margin: Pixels) -> bool {
        let top = self.top + offset;
        height > px(0.) && (top > height + margin || top + self.height < -margin)
    }
}

type Positions = HashMap<String, Measurement>;

#[derive(Clone, Copy, PartialEq)]
struct Metrics {
    pane_width: Pixels,
    window_width: f32,
    font_size: f32,
    expand_replies: bool,
    stream_replies: bool,
}

#[derive(Default)]
pub(in crate::workbench::bot_ui) struct TranscriptLayout {
    positions: Rc<RefCell<Positions>>,
    metrics: Cell<Option<Metrics>>,
}

pub(super) struct Viewport {
    previous: Positions,
    next: Rc<RefCell<Positions>>,
    scroll: ScrollHandle,
    redraw: Rc<Cell<bool>>,
}

impl Workbench {
    pub(super) fn transcript_viewport(&self, width: f32) -> Viewport {
        let scroll = self.bot_ui.scroll.clone();
        let layout = &self.bot_ui.transcript_layout;
        let metrics = Metrics {
            pane_width: scroll.bounds().size.width,
            window_width: width,
            font_size: self.settings.ui_font_size(),
            expand_replies: self.settings.bot_expand_replies_by_default,
            stream_replies: self.settings.bot_stream_replies,
        };
        // Only keep positions from the immediately preceding frame. Removed
        // messages, old pages and other rooms cannot accumulate here.
        let mut previous = layout.positions.take();
        if let Some(old) = layout.metrics.replace(Some(metrics))
            && old.pane_width > px(0.)
            && old != metrics
        {
            previous.clear();
        }
        Viewport {
            previous,
            next: layout.positions.clone(),
            scroll,
            redraw: Default::default(),
        }
    }
}

#[derive(Default)]
pub(super) struct Rows {
    items: Vec<Div>,
    keys: Vec<(String, bool)>,
}

impl Rows {
    pub(super) fn push(
        &mut self,
        viewport: &Viewport,
        key: String,
        force: bool,
        render: impl FnOnce(Div) -> Div,
    ) {
        let scroll = &viewport.scroll;
        let spacer = viewport.previous.get(&key).filter(|row| {
            !force && row.outside(scroll.offset().y, scroll.bounds().size.height, px(180.))
        });
        let row = col().flex_shrink_0().min_w_0();
        self.items.push(match spacer {
            Some(measured) => row.h(measured.height),
            None => render(row),
        });
        self.keys.push((key, spacer.is_some()));
    }

    pub(super) fn finish(self, viewport: &Viewport) -> Option<Div> {
        if self.items.is_empty() {
            return None;
        }
        let next = viewport.next.clone();
        let scroll = viewport.scroll.clone();
        let redraw = viewport.redraw.clone();
        Some(
            col()
                .gap(px(14.))
                .flex_shrink_0()
                .min_w_0()
                .children(self.items)
                .on_children_prepainted(move |bounds, window, _| {
                    let viewport = scroll.bounds();
                    let offset = scroll.offset().y;
                    let mut next = next.borrow_mut();
                    for ((key, spacer), bounds) in self.keys.iter().zip(bounds) {
                        let row = Measurement {
                            top: bounds.top() - viewport.top() - offset,
                            height: bounds.size.height,
                        };
                        next.insert(key.clone(), row);
                        // A fold, resize or scroll anchor can move a placeholder
                        // into view between render and prepaint.
                        if *spacer
                            && !row.outside(offset, viewport.size.height, px(0.))
                            && !redraw.replace(true)
                        {
                            let owner = window.current_view();
                            window.on_next_frame(move |_, cx| cx.notify(owner));
                        }
                    }
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Measurement, px};
    #[test]
    fn tall_messages_and_overscan_intersect_the_scrolled_viewport() {
        let outside = |y, h| {
            Measurement {
                top: px(y),
                height: px(h),
            }
            .outside(px(-1000.), px(500.), px(180.))
        };
        assert!(!outside(100., 1800.));
        assert!(!outside(800., 30.));
        assert!(outside(800., 10.));
        assert!(!outside(1670., 20.));
        assert!(outside(1690., 20.));
    }
}
