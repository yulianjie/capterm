pub(in crate::workbench) mod link;
mod log;
mod preview;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::diff::{Diff, DiffFile, DiffState};
use gpui_kit::component::input::{
    Editor, EditorState, GutterDecoration, GutterDecorationCollection, InputEvent, RopeExt,
};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable, WindowExt};
use gpui_kit::prelude::*;
use similar::TextDiff;

use self::preview::MarkdownPreview;
use super::browser::{byte_size, file_icon, file_time, short_time, small_icon};
use super::*;
use crate::file_text::{FOLLOW_BYTES, FOLLOW_LINES, normalize_line_endings as normalize};
use crate::shortcuts::ShortcutAction;
use crate::workbench::ui::{
    Palette, TabDragPreview, button, col, primary, row, tab_close_tool, ui_text,
};

const FULL_EDITOR_BYTES: usize = 256 * 1024;
const LONG_LINE_BYTES: usize = 128 * 1024;
const FOLLOW_INTERVAL: Duration = Duration::from_secs(1);
const MARKDOWN_LANGUAGE: &str = "markdown";

struct FileTabDrag(u64);

pub(in crate::workbench) struct FileEditor {
    pub(in crate::workbench) id: u64,
    terminal: u64,
    local: bool,
    hostname: String,
    entry: RemoteEntry,
    state: Entity<EditorState>,
    original: Arc<FileText>,
    baseline: Rope,
    language: (&'static str, &'static str),
    endings: &'static str,
    large: bool,
    dirty: bool,
    activity: Option<EditorActivity>,
    cursor: (u32, u32),
    conflict: Option<EditorConflict>,
    error: Option<String>,
    diff: Option<Entity<DiffState>>,
    markdown_preview: Option<MarkdownPreview>,
    markdown_split: bool,
    gutter: GutterDecorationCollection,
    follow: Option<LogFollow>,
    _change: Subscription,
    _cursor: Subscription,
}

struct EditorConflict {
    current: Option<FileText>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditorActivity {
    Saving,
    Refreshing,
}

struct LogFollow {
    state: Entity<EditorState>,
    refresh: watch::Sender<()>,
    pending: bool,
    _task: Task<()>,
}

impl FileEditor {
    fn visible_state(&self) -> &Entity<EditorState> {
        self.follow
            .as_ref()
            .map_or(&self.state, |follow| &follow.state)
    }

    fn focus_content(&self, window: &mut Window, cx: &mut App) {
        if let Some(diff) = &self.diff {
            diff.read(cx).focus_handle(cx).focus(window, cx);
        } else if let Some(preview) = &self.markdown_preview {
            preview.focus(window, cx);
        } else {
            self.visible_state()
                .update(cx, |state, cx| state.focus(window, cx));
        }
    }

    fn replace_original(&mut self, mut current: FileText, window: &mut Window, cx: &mut App) {
        self.endings = line_endings(&current.text);
        let large = current.text.len() > FULL_EDITOR_BYTES;
        let text = normalize(&current.text);
        let wrap = wrap_editor_text(&text, large);
        let language = editor_highlighter(self.language.1, large);
        let (baseline, changed) = self.state.update(cx, |state, cx| {
            if large != self.large {
                state.set_highlighter(language, cx);
                state.set_folding(!large, window, cx);
            }
            let changed = state.text() != text.as_ref();
            if changed {
                let scroll = state.scroll_offset();
                let cursor = state.cursor_position();
                let focused = state.focus_handle(cx).is_focused(window);
                state.set_value(text.as_ref(), window, cx);
                if focused {
                    state.set_cursor_position(cursor, window, cx);
                }
                state.set_scroll_offset(scroll, cx);
            }
            state.set_soft_wrap(wrap, window, cx);
            (state.text().clone(), changed)
        });
        if changed && let Some(preview) = &mut self.markdown_preview {
            preview.update(&baseline, cx);
        }
        self.baseline = baseline;
        if current.readonly {
            current.text = String::new();
        }
        self.original = Arc::new(current);
        self.entry.size = self.original.size;
        self.entry.mtime = self.original.mtime;
        self.large = large;
        self.dirty = false;
        self.conflict = None;
        self.dismiss_file_diff(window, cx);
        self.error = None;
        self.gutter.clear(cx);
    }

    fn dismiss_file_diff(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(diff) = self.diff.take()
            && diff.read(cx).focus_handle(cx).is_focused(window)
        {
            self.focus_content(window, cx);
        }
    }
}

impl Workbench {
    pub(super) fn activate_open_editor(
        &mut self,
        terminal: u64,
        path: &str,
        position: Option<Position>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editor) = self
            .file_editors
            .iter()
            .find(|editor| editor.terminal == terminal && editor.entry.path == path)
        else {
            return false;
        };
        let id = editor.id;
        self.activate_file_editor(id, window, cx);
        if let Some(position) = position {
            self.reveal_file_position(id, position, window, cx);
        }
        true
    }

    fn reveal_file_position(
        &mut self,
        id: u64,
        position: Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.bot_mode || self.active_file_editor != Some(id) {
            return;
        }
        let Some(editor) = self.file_editors.iter_mut().find(|editor| editor.id == id) else {
            return;
        };
        if position.line as usize >= editor.state.read(cx).text().lines_len() {
            self.announce(
                format!("文件当前内容中没有第 {} 行。", position.line + 1),
                cx,
            );
            return;
        }
        // Keep the editor's current buffer, including any unsaved edits.
        editor.follow = None;
        editor.diff = None;
        editor.markdown_preview = None;
        editor.markdown_split = false;
        editor.state.update(cx, |state, cx| {
            state.unfold_at(position, cx);
            state.set_cursor_position(position, window, cx);
        });
        cx.notify();
    }

    pub(in crate::workbench) fn activate_file_editor(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.file_editors.iter().find(|editor| editor.id == id) else {
            return;
        };
        self.release_active_vnc_input(cx);
        self.file_editor_to_activate = None;
        self.active_file_editor = Some(id);
        self.active = self.tab(editor.terminal).map(|tab| tab.id);
        self.set_monitored_tab(self.active);
        if !self.bot_mode {
            editor.focus_content(window, cx);
        }
        cx.notify();
    }

    pub(super) fn install_file_editor(
        &mut self,
        terminal: u64,
        pending: &PendingEditor,
        entry: RemoteEntry,
        mut original: FileText,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = pending.id;
        let position = pending.mode.position();
        let local = self.tab(terminal).is_some_and(Tab::is_local);
        let hostname = if local {
            "本地".into()
        } else {
            self.tab(terminal)
                .map_or_else(String::new, |tab| tab.name().to_owned())
        };
        let language = editor_language(&entry.name);
        let endings = line_endings(&original.text);
        let large = original.text.len() > FULL_EDITOR_BYTES;
        let normalized = normalize(&original.text);
        let wrap = wrap_editor_text(&normalized, large);
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language(editor_highlighter(language.1, large))
                .soft_wrap(wrap)
                .folding(!large)
                .line_number(true)
                .gutter_decorations_width(px(4.))
                .default_value(normalized.as_ref());
            if language.1 == log::LANGUAGE {
                log::install(&mut state, cx);
            }
            state
        });
        if original.readonly {
            original.text = String::new();
        }
        let baseline = state.read(cx).text().clone();
        let gutter = state.update(cx, |state, cx| {
            state.create_gutter_decorations_collection(Vec::new(), cx)
        });
        let change = cx.subscribe(&state, move |this, state, event, cx| {
            if !matches!(event, InputEvent::Change) {
                return;
            }
            let Some(editor) = this.file_editors.iter_mut().find(|editor| editor.id == id) else {
                return;
            };
            let value = state.read(cx).text();
            editor.dirty = value != &editor.baseline;
            let warn = Palette::new(this.settings.light).warn;
            let decorations = if editor.dirty
                && !editor.large
                && value.len() <= FULL_EDITOR_BYTES
                && editor.baseline.len() <= FULL_EDITOR_BYTES
            {
                changed_lines(&editor.baseline.to_string(), &value.to_string(), warn)
            } else {
                Vec::new()
            };
            if let Some(preview) = &mut editor.markdown_preview {
                let value = value.clone();
                preview.update(&value, cx);
            }
            editor.gutter.set(decorations, cx);
            this.refresh_markdown_images(id, cx);
            cx.notify();
        });
        let cursor = cx.observe(&state, move |this, state, cx| {
            let position = state.read(cx).cursor_position();
            let Some(editor) = this.file_editors.iter_mut().find(|editor| editor.id == id) else {
                return;
            };
            let cursor = (position.line, position.character);
            if editor.cursor != cursor {
                editor.cursor = cursor;
                cx.notify();
            }
        });
        let markdown_preview = (language.1 == MARKDOWN_LANGUAGE
            && position.is_none()
            && self.settings.markdown_auto_preview)
            .then(|| MarkdownPreview::new(&state, cx));
        let editor = FileEditor {
            id,
            terminal,
            local,
            hostname,
            entry,
            state,
            original: Arc::new(original),
            baseline,
            language,
            endings,
            large,
            dirty: false,
            activity: None,
            cursor: (0, 0),
            conflict: None,
            error: None,
            diff: None,
            markdown_preview,
            markdown_split: false,
            gutter,
            follow: None,
            _change: change,
            _cursor: cursor,
        };
        // A later click can finish loading before an earlier one.
        let index = self.file_editors.partition_point(|editor| editor.id < id);
        self.file_editors.insert(index, editor);
        self.refresh_markdown_images(id, cx);
        if self.active == Some(terminal) && self.file_editor_to_activate == Some(id) {
            self.activate_file_editor(id, window, cx);
            if let Some(position) = position {
                self.reveal_file_position(id, position, window, cx);
            }
        }
    }

    pub(in crate::workbench) fn reload_markdown_images(&mut self, cx: &mut Context<Self>) {
        let mut ids = Vec::new();
        for editor in &mut self.file_editors {
            if let Some(preview) = &mut editor.markdown_preview {
                preview.reset_images(cx);
                ids.push(editor.id);
            }
        }
        for id in ids {
            self.refresh_markdown_images(id, cx);
        }
    }

    fn refresh_markdown_images(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(editor) = self.file_editors.iter().find(|editor| editor.id == id) else {
            return;
        };
        let Some(preview) = &editor.markdown_preview else {
            return;
        };
        let generation = preview.image_generation;
        if preview.image_loading.is_some() || preview.image_paths.is_empty() {
            return;
        }
        let Some(source) = self.editor_source(editor) else {
            return;
        };
        let Some(directory) = file_parent(&editor.entry.path, editor.local) else {
            return;
        };
        let paths = preview.image_paths.clone();
        let identity = preview.image_identity.clone();
        let task = self.runtime.spawn(preview::load_images(
            source,
            directory,
            self.settings.markdown_remote_images,
            paths,
        ));
        self.file_editors
            .iter_mut()
            .find(|editor| editor.id == id)
            .unwrap()
            .markdown_preview
            .as_mut()
            .unwrap()
            .image_loading = Some(task.abort_handle());
        cx.spawn(async move |view, cx| {
            let Ok(images) = task.await else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                let Some(preview) = view
                    .file_editors
                    .iter_mut()
                    .find(|editor| editor.id == id)
                    .and_then(|editor| editor.markdown_preview.as_mut())
                else {
                    return;
                };
                if preview.image_generation == generation
                    && Arc::ptr_eq(&preview.image_identity, &identity)
                {
                    preview.images = Arc::new(images);
                    preview.invalidate_images(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_editor_markdown_link(&mut self, id: u64, destination: &str, cx: &mut Context<Self>) {
        let Some(editor) = self.file_editors.iter().find(|editor| editor.id == id) else {
            return;
        };
        let terminal = editor.terminal;
        let local = editor.local;
        let Some(directory) = file_parent(&editor.entry.path, local) else {
            self.announce("无法确定 Markdown 文件所在目录。", cx);
            return;
        };
        let Some(file) = crate::workbench::bot_links::resolve(destination, &directory, !local)
        else {
            self.announce("无法识别文件链接。", cx);
            return;
        };
        self.bot_link_generation = self.bot_link_generation.wrapping_add(1);
        // Editor paths for WSL are already mapped to Windows paths by the file browser.
        self.list_link_file(terminal, file.directory.clone(), file, cx);
    }

    pub(in crate::workbench) fn close_file_editor(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.file_editors.iter().find(|editor| editor.id == id) else {
            return;
        };
        if editor.activity.is_some() {
            return;
        }
        if !editor.dirty {
            self.remove_file_editor(id, window, cx);
            return;
        }
        let name = editor.entry.name.clone();
        let view = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            alert
                .confirm()
                .title("放弃未保存的修改？")
                .description(format!("{name} 仍有未保存的修改。"))
                .ok_text("放弃修改并关闭")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("继续编辑")
                .on_ok(move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| this.remove_file_editor(id, window, cx));
                    true
                })
        });
    }

    fn remove_file_editor(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.file_editors.retain(|editor| editor.id != id);
        if self.active_file_editor == Some(id) {
            self.active_file_editor = None;
            if let Some(terminal) = self.active {
                self.select_tab(terminal, window, cx);
            }
        }
        cx.notify();
    }

    fn active_editor(&self) -> Option<&FileEditor> {
        self.file_editors
            .iter()
            .find(|editor| Some(editor.id) == self.active_file_editor)
    }

    fn editor_source(&self, editor: &FileEditor) -> Option<FileSource> {
        if editor.local {
            Some(FileSource::Local)
        } else {
            self.tab(editor.terminal).and_then(FileSource::for_tab)
        }
    }

    pub(super) fn is_file_dirty(&self, terminal: u64, path: &str) -> bool {
        self.file_editors
            .iter()
            .any(|editor| editor.terminal == terminal && editor.entry.path == path && editor.dirty)
    }

    pub(in crate::workbench) fn save_active_file_editor(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.active_file_editor {
            self.save_file_editor(id, false, cx);
        }
    }

    fn save_file_editor(&mut self, id: u64, force: bool, cx: &mut Context<Self>) {
        let Some(editor) = self.file_editors.iter().find(|editor| editor.id == id) else {
            return;
        };
        if editor.original.readonly
            || editor.activity.is_some()
            || editor.follow.is_some()
            || !editor.dirty
            || (editor.conflict.is_some() && !force)
        {
            return;
        }
        let terminal = editor.terminal;
        let source = self.editor_source(editor);
        let editor = self
            .file_editors
            .iter_mut()
            .find(|editor| editor.id == id)
            .unwrap();
        let Some(source) = source else {
            editor.error = Some("SSH 会话已断开，请恢复连接后重试。".into());
            cx.notify();
            return;
        };
        editor.activity = Some(EditorActivity::Saving);
        editor.error = None;
        let edited = editor.state.read(cx).text().clone();
        let original = editor.original.clone();
        let path = editor.entry.path.clone();
        let events = self.events.clone();
        self.runtime.spawn(async move {
            let result = source
                .save_text(&path, &original, &edited.to_string(), force)
                .await
                .map_err(report_error);
            let _ = events
                .send(Event::File(terminal, FileEvent::Saved(id, edited, result)))
                .await;
        });
        cx.notify();
    }

    pub(super) fn finish_editor_save(
        &mut self,
        id: u64,
        edited: Rope,
        result: Result<SaveTextResult, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.file_editors.iter_mut().find(|editor| editor.id == id) else {
            return;
        };
        editor.activity = None;
        match result {
            Ok(SaveTextResult::Saved(original)) => {
                editor.entry.size = original.size;
                editor.entry.mtime = original.mtime;
                editor.endings = line_endings(&original.text);
                editor.original = Arc::new(original);
                editor.baseline = edited;
                editor.dirty = editor.state.read(cx).text() != &editor.baseline;
                editor.conflict = None;
                editor.dismiss_file_diff(window, cx);
                let path = editor.entry.path.clone();
                let terminal = editor.terminal;
                let parent = file_parent(&path, editor.local);
                if let Some((current, parent)) = self.file_directory(terminal).zip(parent) {
                    self.refresh_file_directory(terminal, current, parent, cx);
                }
            }
            Ok(SaveTextResult::Conflict(current)) => {
                editor.conflict = Some(EditorConflict { current });
                editor.dismiss_file_diff(window, cx);
            }
            Err(error) => {
                let target = if editor.local { "本地" } else { "远端" };
                editor.error = Some(format!("保存到{target}失败 · {error}"));
            }
        }
        cx.notify();
    }

    fn reload_file_editor(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.file_editors.iter_mut().find(|editor| editor.id == id) else {
            return;
        };
        let Some(current) = editor.conflict.take().and_then(|conflict| conflict.current) else {
            return;
        };
        editor.replace_original(current, window, cx);
        editor.focus_content(window, cx);
        self.refresh_markdown_images(id, cx);
        cx.notify();
    }

    fn refresh_file_editor(
        &mut self,
        id: u64,
        discard_edits: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.file_editors.iter().position(|editor| editor.id == id) else {
            return;
        };
        let editor = &self.file_editors[index];
        if editor.activity.is_some() {
            return;
        }
        if let Some(follow) = &editor.follow {
            let _ = follow.refresh.send(());
            return;
        }
        if editor.dirty && !discard_edits {
            let name = editor.entry.name.clone();
            let view = cx.weak_entity();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let view = view.clone();
                alert
                    .confirm()
                    .title("刷新文件？")
                    .description(format!("刷新 {name} 将丢弃未保存的修改。"))
                    .ok_text("放弃修改并刷新")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("继续编辑")
                    .on_ok(move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.refresh_file_editor(id, true, window, cx)
                        });
                        true
                    })
            });
            return;
        }
        let source = self.editor_source(editor);
        let editor = &mut self.file_editors[index];
        let Some(source) = source else {
            editor.error = Some("SSH 会话已断开，请恢复连接后重试。".into());
            cx.notify();
            return;
        };
        let path = editor.entry.path.clone();
        let encoding = editor.original.encoding;
        let limit = self.settings.file_edit_limit_mb;
        let expected = editor.state.read(cx).text().clone();
        editor.activity = Some(EditorActivity::Refreshing);
        editor.error = None;
        let read = self
            .runtime
            .spawn(async move { source.open_text(&path, encoding, limit).await });
        cx.spawn_in(window, async move |view, cx| {
            let result = read
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result.map_err(report_error));
            let _ = view.update_in(cx, |this, window, cx| {
                let Some(editor) = this.file_editors.iter_mut().find(|editor| editor.id == id)
                else {
                    return;
                };
                editor.activity = None;
                match result {
                    Ok(Some(current)) if editor.state.read(cx).text() == &expected => {
                        editor.replace_original(current, window, cx);
                        if let Some(preview) = &mut editor.markdown_preview {
                            preview.reset_images(cx);
                            this.refresh_markdown_images(id, cx);
                        }
                    }
                    Ok(Some(_)) => {
                        editor.error = Some("刷新期间有新的修改，已保留编辑内容。".into())
                    }
                    Ok(None) => {
                        editor.error = Some("刷新失败 · 文件已删除或无法作为文本读取。".into())
                    }
                    Err(error) => editor.error = Some(format!("刷新失败 · {error}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn toggle_log_follow(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.file_editors.iter_mut().find(|editor| editor.id == id) else {
            return;
        };
        if editor.follow.take().is_some() {
            editor.error = None;
            editor.state.update(cx, |state, cx| state.focus(window, cx));
            cx.notify();
            return;
        }
        if editor.activity.is_some() || editor.dirty || editor.conflict.is_some() {
            return;
        }
        editor.markdown_preview = None;
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language(log::LANGUAGE)
                .soft_wrap(true)
                .folding(false)
                .line_number(false)
                .scroll_beyond_last_line(Some(0));
            log::install(&mut state, cx);
            state
        });
        let (refresh, mut signal) = watch::channel(());
        let task = cx.spawn_in(window, async move |view, cx| {
            loop {
                let Ok(Some(request)) = view.update_in(cx, |this, _, _| {
                    let editor = this.file_editors.iter().find(|editor| editor.id == id)?;
                    Some(this.editor_source(editor).map(|source| {
                        let path = editor.entry.path.clone();
                        let encoding = editor.original.encoding;
                        this.runtime
                            .spawn(async move { source.read_tail(&path, encoding).await })
                    }))
                }) else {
                    break;
                };
                let result = match request {
                    Some(read) => read
                        .await
                        .map_err(|error| error.to_string())
                        .and_then(|result| result.map_err(report_error)),
                    None => Err("SSH 会话已断开".into()),
                };
                if view
                    .update_in(cx, |this, window, cx| {
                        this.finish_follow_read(id, result, window, cx)
                    })
                    .is_err()
                {
                    break;
                }
                tokio::select! {
                    _ = cx.background_executor().timer(FOLLOW_INTERVAL) => {}
                    refreshed = signal.changed() => {
                        if refreshed.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        editor.follow = Some(LogFollow {
            state,
            refresh,
            pending: true,
            _task: task,
        });
        editor.error = None;
        editor
            .visible_state()
            .update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    fn finish_follow_read(
        &mut self,
        id: u64,
        result: Result<Option<String>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.file_editors.iter_mut().find(|editor| editor.id == id) else {
            return;
        };
        let Some(follow) = &mut editor.follow else {
            return;
        };
        let error = match result {
            Ok(Some(text)) => {
                if follow.state.read(cx).text() != text.as_str() {
                    follow.state.update(cx, |state, cx| {
                        state.set_value(text, window, cx);
                        state.set_scroll_offset(point(px(0.), px(f32::MIN)), cx);
                    });
                }
                None
            }
            Ok(None) => Some("跟随暂时无法读取文件，将自动重试。".into()),
            Err(error) => Some(format!("跟随暂时无法读取文件 · {error}")),
        };
        if follow.pending || editor.error != error {
            follow.pending = false;
            editor.error = error;
            cx.notify();
        }
    }

    fn toggle_markdown_preview(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.file_editors.iter_mut().find(|editor| editor.id == id) else {
            return;
        };
        if editor.language.1 != MARKDOWN_LANGUAGE
            || editor.follow.is_some()
            || editor.diff.is_some()
        {
            return;
        }
        if editor.markdown_preview.take().is_none() {
            editor.markdown_preview = Some(MarkdownPreview::new(&editor.state, cx));
        }
        editor.markdown_split = false;
        editor.focus_content(window, cx);
        self.refresh_markdown_images(id, cx);
        cx.notify();
    }

    fn toggle_markdown_split(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.file_editors.iter_mut().find(|editor| editor.id == id) else {
            return;
        };
        if editor.language.1 != MARKDOWN_LANGUAGE
            || editor.follow.is_some()
            || editor.diff.is_some()
        {
            return;
        }
        if editor.markdown_preview.is_none() {
            editor.markdown_preview = Some(MarkdownPreview::new(&editor.state, cx));
            editor.markdown_split = true;
        } else {
            editor.markdown_split = !editor.markdown_split;
        }
        editor.focus_content(window, cx);
        self.refresh_markdown_images(id, cx);
        cx.notify();
    }

    fn toggle_file_diff(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.file_editors.iter_mut().find(|editor| editor.id == id) else {
            return;
        };
        if editor.diff.take().is_some() {
            editor.focus_content(window, cx);
            cx.notify();
            return;
        }
        let Some(current) = editor
            .conflict
            .as_ref()
            .and_then(|conflict| conflict.current.as_ref())
        else {
            return;
        };
        let current = normalize(&current.text);
        let local = editor.state.read(cx).value();
        let diff = TextDiff::configure()
            .timeout(Duration::from_millis(200))
            .diff_lines(current.as_ref(), local.as_ref());
        let patch = diff
            .unified_diff()
            .header(if editor.local { "a/disk" } else { "a/remote" }, "b/editor")
            .to_string();
        let files = DiffFile::parse(&patch).unwrap_or_default();
        editor.markdown_preview = None;
        editor.diff = Some(cx.new(|cx| DiffState::new(files, cx)));
        editor.focus_content(window, cx);
        cx.notify();
    }

    pub(in crate::workbench) fn file_editor_status(
        &self,
        _: &App,
    ) -> Option<(String, &'static str, &'static str, &'static str, bool)> {
        let editor = self.active_editor()?;
        Some((
            if editor.follow.is_some() {
                "日志跟随".into()
            } else if editor.markdown_preview.is_some() {
                "预览".into()
            } else {
                format!("行 {}，列 {}", editor.cursor.0 + 1, editor.cursor.1 + 1)
            },
            if editor.follow.is_some() {
                log::LABEL
            } else {
                editor.language.0
            },
            editor.original.encoding.label(),
            editor.endings,
            editor.dirty,
        ))
    }

    pub(in crate::workbench) fn render_file_editor_tabs(
        &self,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        self.file_editors
            .iter()
            .map(|editor| {
                let id = editor.id;
                let active = self.active_file_editor == Some(id);
                let label = editor.entry.path.clone();
                let draggable = self.file_editors.len() > 1;
                let drag_name = SharedString::from(editor.entry.name.clone());
                row()
                    .id(("editor-tab", id))
                    .relative()
                    .h(px(34.))
                    .max_w(px(192.))
                    .min_w(px(110.))
                    .flex_shrink_0()
                    .pl(px(10.))
                    .pr(px(4.))
                    .gap(px(5.))
                    .border_r_1()
                    .border_color(palette.line)
                    .bg(if active { palette.base } else { palette.app })
                    .text_color(if active { palette.ink } else { palette.muted })
                    .hover(|style| style.bg(palette.hover))
                    .cursor_pointer()
                    .when(draggable, |tab| {
                        tab.cursor_grab()
                            .on_drag(FileTabDrag(id), move |_, _, _, cx| {
                                cx.new(|_| TabDragPreview(drag_name.clone()))
                            })
                            .drag_over::<FileTabDrag>(move |style, drag, _, _| {
                                if drag.0 == id {
                                    style
                                } else {
                                    style.bg(palette.tint).border_color(palette.accent)
                                }
                            })
                            .on_drop(cx.listener(move |this, drag: &FileTabDrag, _, cx| {
                                this.move_tab(drag.0, id, cx);
                            }))
                    })
                    .tab_stop(true)
                    .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.activate_file_editor(id, window, cx);
                    }))
                    .when(active, |tab| {
                        tab.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .w_full()
                                .h(px(2.))
                                .bg(palette.accent),
                        )
                    })
                    .child(small_icon(file_icon(&editor.entry), palette.muted))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_size(ui_text(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(editor.entry.name.clone()),
                    )
                    .child(
                        tab_close_tool(
                            ("editor-close", id),
                            if editor.dirty {
                                IconName::Circle
                            } else {
                                IconName::X
                            },
                            if editor.dirty {
                                "未保存，关闭编辑器"
                            } else {
                                "关闭编辑器"
                            },
                            palette,
                        )
                        .disabled(editor.activity.is_some())
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_file_editor(id, window, cx);
                            },
                        )),
                    )
                    .into_any_element()
            })
            .collect()
    }

    pub(in crate::workbench) fn render_file_editor(
        &self,
        palette: Palette,
        mono: SharedString,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.active_editor()?;
        let connected = self
            .tab(editor.terminal)
            .is_some_and(|tab| tab.connection.is_some());
        let toolbar = self.file_editor_toolbar(editor, &mono, connected, palette, cx);
        Some(self.file_editor_panel(editor, toolbar, mono, connected, palette, cx))
    }

    fn file_editor_toolbar(
        &self,
        editor: &FileEditor,
        mono: &SharedString,
        connected: bool,
        palette: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id = editor.id;
        let terminal = editor.terminal;
        let local = editor.local;
        let entry = &editor.entry;
        let download = entry.clone();
        let readonly = editor.original.readonly;
        let following = editor.follow.is_some();
        let refreshing = editor.activity == Some(EditorActivity::Refreshing);
        let refresh = button(
            ("editor-refresh", id),
            if refreshing { "刷新中…" } else { "刷新" },
            palette,
        )
        .h(px(24.))
        .flex_shrink_0()
        .text_size(ui_text(12.))
        .font_weight(FontWeight::MEDIUM)
        .icon(small_icon(IconName::RefreshCw, palette.muted))
        .disabled(!(local || connected) || editor.activity.is_some())
        .on_click(
            cx.listener(move |this, _, window, cx| this.refresh_file_editor(id, false, window, cx)),
        );
        let follow = button(
            ("editor-follow", id),
            if following {
                "停止跟随"
            } else {
                "跟随末尾"
            },
            palette,
        )
        .h(px(24.))
        .flex_shrink_0()
        .text_size(ui_text(12.))
        .font_weight(FontWeight::MEDIUM)
        .icon(small_icon(IconName::ScrollText, palette.muted))
        .disabled(
            !following
                && (!(local || connected)
                    || editor.activity.is_some()
                    || editor.dirty
                    || editor.conflict.is_some()),
        )
        .on_click(cx.listener(move |this, _, window, cx| this.toggle_log_follow(id, window, cx)));
        let download_button = button(("editor-download", id), "下载", palette)
            .h(px(24.))
            .flex_shrink_0()
            .text_size(ui_text(12.))
            .font_weight(FontWeight::MEDIUM)
            .icon(small_icon(IconName::Download, palette.muted))
            .disabled(!connected)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.download_to_default(terminal, download.clone(), cx)
            }));
        let save = primary(
            ("editor-save", id),
            if editor.activity == Some(EditorActivity::Saving) {
                "保存中…"
            } else {
                "保存"
            },
            palette,
        )
        .h(px(24.))
        .flex_shrink_0()
        .text_size(ui_text(12.))
        .icon(small_icon(IconName::Save, palette.primary_text))
        .child(Kbd::new(
            self.settings.shortcuts.keystroke(ShortcutAction::SaveFile),
        ))
        .disabled(
            !(local || connected)
                || readonly
                || following
                || editor.activity.is_some()
                || !editor.dirty
                || editor.conflict.is_some(),
        )
        .on_click(cx.listener(move |this, _, _, cx| this.save_file_editor(id, false, cx)));
        let preview =
            (editor.language.1 == MARKDOWN_LANGUAGE).then(|| {
                let previewing = editor.markdown_preview.is_some();
                button(
                    ("editor-markdown-preview", id),
                    if previewing {
                        "返回源码"
                    } else {
                        "Markdown 预览"
                    },
                    palette,
                )
                .h(px(24.))
                .flex_shrink_0()
                .font_weight(FontWeight::MEDIUM)
                .icon(small_icon(
                    if previewing {
                        IconName::FileCode
                    } else {
                        IconName::Eye
                    },
                    palette.muted,
                ))
                .disabled(following || editor.diff.is_some())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.toggle_markdown_preview(id, window, cx)
                }))
                .into_any_element()
            });
        let split = (editor.language.1 == MARKDOWN_LANGUAGE).then(|| {
            button(
                ("editor-markdown-split", id),
                if editor.markdown_split {
                    "仅预览"
                } else {
                    "并排预览"
                },
                palette,
            )
            .h(px(24.))
            .flex_shrink_0()
            .disabled(following || editor.diff.is_some())
            .on_click(
                cx.listener(move |this, _, window, cx| this.toggle_markdown_split(id, window, cx)),
            )
            .into_any_element()
        });
        row()
            .h(px(34.))
            .flex_shrink_0()
            .px(px(10.))
            .gap(px(8.))
            .border_b_1()
            .border_color(palette.line)
            .child(small_icon(file_icon(entry), palette.muted))
            .child(
                row()
                    .flex_1()
                    .gap(px(6.))
                    .overflow_hidden()
                    .child(
                        div()
                            .truncate()
                            .font_family(mono.clone())
                            .text_size(ui_text(12.))
                            .child(entry.path.clone()),
                    )
                    .child(
                        row()
                            .gap(px(4.))
                            .px(px(4.))
                            .h(px(18.))
                            .rounded(px(3.))
                            .border_1()
                            .border_color(palette.line)
                            .font_family(mono.clone())
                            .text_size(ui_text(12.))
                            .text_color(palette.muted)
                            .child(small_icon(
                                if local {
                                    IconName::Laptop
                                } else {
                                    IconName::Server
                                },
                                palette.muted,
                            ))
                            .child(
                                div()
                                    .max_w(px(100.))
                                    .truncate()
                                    .child(editor.hostname.clone()),
                            ),
                    ),
            )
            .child(div().w(px(8.)))
            .child(
                row()
                    .gap(px(10.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .font_family(mono.clone())
                    .text_color(palette.muted)
                    .text_size(ui_text(11.))
                    .child(if following {
                        log::LABEL
                    } else if editor.large && editor.language.1 != log::LANGUAGE {
                        "大文件 · 纯文本"
                    } else {
                        editor.language.0
                    })
                    .child(editor.original.encoding.label())
                    .child(editor.endings)
                    .child("空格：2"),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(palette.line))
            .children(preview)
            .children(split)
            .child(refresh)
            .child(follow)
            .when(!local, |toolbar| toolbar.child(download_button))
            .child(save)
            .into_any_element()
    }

    fn file_editor_panel(
        &self,
        editor: &FileEditor,
        toolbar: AnyElement,
        mono: SharedString,
        connected: bool,
        palette: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id = editor.id;
        let terminal = editor.terminal;
        let local = editor.local;
        let readonly = editor.original.readonly;
        let refreshing = editor.activity == Some(EditorActivity::Refreshing);
        let following = editor.follow.is_some();
        let panel = col()
            .flex_1()
            .size_full()
            .min_h_0()
            .bg(palette.base)
            .child(toolbar)
            .when(!local && !connected, |panel| {
                panel.child(
                    row()
                        .min_h(px(32.))
                        .px(px(10.))
                        .gap(px(8.))
                        .flex_shrink_0()
                        .bg(palette.warn.opacity(0.12))
                        .child(small_icon(IconName::TriangleAlert, palette.warn))
                        .child("SSH 会话已断开，编辑内容保留在此标签。"),
                )
            });
        let panel = if let Some(follow) = &editor.follow {
            panel.child(
                row()
                    .min_h(px(32.))
                    .px(px(10.))
                    .gap(px(8.))
                    .flex_shrink_0()
                    .text_size(ui_text(12.))
                    .bg(palette.tint)
                    .child(small_icon(IconName::ScrollText, palette.accent))
                    .child(if follow.pending {
                        "正在读取文件末尾…".to_owned()
                    } else {
                        format!(
                            "日志跟随 · 最多显示最近 {FOLLOW_LINES} 行（{} KiB）",
                            FOLLOW_BYTES / 1024
                        )
                    }),
            )
        } else if let Some(conflict) = &editor.conflict {
            let target = if local {
                "本地文件"
            } else {
                "远端文件"
            };
            let changed = conflict.current.as_ref().map_or_else(
                || {
                    if local {
                        "原文件已删除或无法作为文本读取。".into()
                    } else {
                        "继续保存会覆盖文件中的修改。".into()
                    }
                },
                |current| {
                    let time = file_time(current.mtime)
                        .map(|time| short_time(&time))
                        .unwrap_or_default();
                    match (editor.original.size, current.size) {
                        (Some(before), Some(after)) => format!(
                            "{time} 文件大小从 {} 变为 {}，继续保存会覆盖文件中的修改。",
                            byte_size(before),
                            byte_size(after)
                        ),
                        _ => format!("{time} 继续保存会覆盖文件中的修改。"),
                    }
                },
            );
            let compare = button(
                ("editor-compare", id),
                if editor.diff.is_some() {
                    "返回编辑"
                } else {
                    "比较差异"
                },
                palette,
            )
            .h(px(24.))
            .text_size(ui_text(12.))
            .font_weight(FontWeight::MEDIUM)
            .disabled(conflict.current.is_none())
            .on_click(
                cx.listener(move |this, _, window, cx| this.toggle_file_diff(id, window, cx)),
            );
            let reload = button(("editor-reload", id), "重新加载", palette)
                .h(px(24.))
                .text_size(ui_text(12.))
                .font_weight(FontWeight::MEDIUM)
                .disabled(conflict.current.is_none() || editor.activity.is_some())
                .on_click(
                    cx.listener(move |this, _, window, cx| this.reload_file_editor(id, window, cx)),
                );
            let overwrite = button(("editor-overwrite", id), "仍然保存", palette)
                .h(px(24.))
                .text_size(ui_text(12.))
                .font_weight(FontWeight::MEDIUM)
                .disabled(
                    editor.activity.is_some()
                        || (local && conflict.current.as_ref().is_none_or(|file| file.readonly)),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.save_file_editor(id, true, cx)));
            panel.child(
                row()
                    .min_h(px(39.))
                    .px(px(10.))
                    .gap(px(8.))
                    .flex_shrink_0()
                    .bg(palette.warn.opacity(0.12))
                    .border_b_1()
                    .border_color(palette.warn.opacity(0.5))
                    .child(small_icon(IconName::TriangleAlert, palette.warn))
                    .child(
                        row()
                            .flex_1()
                            .gap(px(6.))
                            .text_size(ui_text(12.))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("{target}已更新。")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .text_color(palette.muted)
                                    .child(changed),
                            ),
                    )
                    .child(compare)
                    .child(reload)
                    .child(overwrite),
            )
        } else if readonly {
            let entry = editor.entry.clone();
            panel.child(
                row()
                    .min_h(px(37.))
                    .px(px(10.))
                    .gap(px(8.))
                    .flex_shrink_0()
                    .bg(palette.tint)
                    .child(small_icon(IconName::Info, palette.accent))
                    .child(div().flex_1().text_size(ui_text(12.)).child(
                        if editor.original.truncated {
                            "只读预览，显示文件的前 1 MB。"
                        } else {
                            "此文件为只读。"
                        },
                    ))
                    .child(
                        button(
                            ("editor-open-local", id),
                            if local {
                                "使用系统程序打开"
                            } else {
                                "下载后用本机程序打开"
                            },
                            palette,
                        )
                        .h(px(24.))
                        .text_size(ui_text(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .disabled(!local && !connected)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if local {
                                this.open_system_entry(&entry, cx);
                            } else {
                                this.download_and_open(terminal, entry.clone(), cx);
                            }
                        })),
                    ),
            )
        } else {
            panel
        };
        let panel = panel.children(editor.error.as_ref().map(|error| {
            row()
                .min_h(px(30.))
                .px(px(10.))
                .gap(px(8.))
                .bg(palette.danger.opacity(0.10))
                .text_color(palette.danger)
                .text_size(ui_text(12.))
                .child(small_icon(IconName::TriangleAlert, palette.danger))
                .child(error.clone())
        }));
        let source = || {
            Editor::new(editor.visible_state())
                .h(relative(1.))
                .w_full()
                .bordered(false)
                .appearance(false)
                .font_family(mono.clone())
                .text_size(px(13.))
                .line_height(px(20.))
                .readonly(readonly || refreshing || following)
                .aria_label(if following {
                    format!("日志跟随：{}", editor.entry.name)
                } else {
                    format!("编辑器：{}", editor.entry.name)
                })
        };
        let content = if let Some(diff) = &editor.diff {
            Diff::new(diff)
                .line_number(true)
                .size_full()
                .into_any_element()
        } else if let Some(preview) = &editor.markdown_preview {
            let owner = cx.weak_entity();
            let rendered = preview.render(
                id,
                &editor.entry.name,
                palette,
                move |destination, _, cx| {
                    let _ = owner.update(cx, |view, cx| {
                        view.open_editor_markdown_link(id, destination, cx);
                    });
                },
            );
            if editor.markdown_split {
                row()
                    .size_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_hidden()
                            .child(source()),
                    )
                    .child(div().w(px(1.)).h_full().bg(palette.line))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_hidden()
                            .child(rendered),
                    )
                    .into_any_element()
            } else {
                rendered.into_any_element()
            }
        } else {
            source().into_any_element()
        };
        panel
            .child(div().flex_1().min_h_0().overflow_hidden().child(content))
            .into_any_element()
    }
}

fn wrap_editor_text(text: &str, large: bool) -> bool {
    // Unwrapped GPUI layout shapes the longest physical line up front.
    !large || text.lines().any(|line| line.len() > LONG_LINE_BYTES)
}

fn changed_lines(original: &str, edited: &str, color: Hsla) -> Vec<GutterDecoration> {
    let prefix = original
        .split_inclusive('\n')
        .zip(edited.split_inclusive('\n'))
        .take_while(|(a, b)| a == b)
        .map(|(_, line)| line.len())
        .sum::<usize>();
    let suffix = original[prefix..]
        .split_inclusive('\n')
        .rev()
        .zip(edited[prefix..].split_inclusive('\n').rev())
        .take_while(|(a, b)| a == b)
        .map(|(_, line)| line.len())
        .sum::<usize>();
    let end = edited.len().saturating_sub(suffix);
    let mut offset = prefix.min(end);
    edited[offset..end]
        .split_inclusive('\n')
        .map(|line| {
            let range = offset..offset + line.len();
            offset = range.end;
            GutterDecoration::new(range).with_color(color)
        })
        .collect()
}

fn line_endings(text: &str) -> &'static str {
    if text.contains("\r\n") {
        "CRLF"
    } else if text.contains('\r') && !text.contains('\n') {
        "CR"
    } else {
        "LF"
    }
}

fn editor_highlighter(language: &'static str, large: bool) -> &'static str {
    if large && language != log::LANGUAGE {
        "text"
    } else {
        language
    }
}

fn editor_language(name: &str) -> (&'static str, &'static str) {
    let name = name.to_ascii_lowercase();
    if name.ends_with(".log")
        || name.rsplit_once(".log.").is_some_and(|(_, rotation)| {
            !rotation.is_empty() && rotation.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        return (log::LABEL, log::LANGUAGE);
    }
    match name.as_str() {
        "dockerfile" => return ("Dockerfile", "dockerfile"),
        ".bashrc" | ".bash_profile" | ".bash_login" | ".bash_logout" | ".profile" | "bashrc"
        | "profile" => return ("Shell", "bash"),
        _ => {}
    }
    match name.rsplit_once('.').map(|(_, ext)| ext) {
        Some("yaml" | "yml") => ("YAML", "yaml"),
        Some("toml") => ("TOML", "toml"),
        Some("json") => ("JSON", "json"),
        Some("rs") => ("Rust", "rust"),
        Some("py") => ("Python", "python"),
        Some("js") => ("JavaScript", "javascript"),
        Some("ts") => ("TypeScript", "typescript"),
        Some("sh" | "bash") => ("Shell", "bash"),
        Some("md" | "markdown" | "mdown" | "mkd") => ("Markdown", MARKDOWN_LANGUAGE),
        Some("xml") => ("XML", "xml"),
        Some("html") => ("HTML", "html"),
        Some("css") => ("CSS", "css"),
        Some("sql") => ("SQL", "sql"),
        Some("go") => ("Go", "go"),
        Some("conf") if name.starts_with("nginx") => ("Nginx", "text"),
        _ => ("纯文本", "text"),
    }
}

#[cfg(test)]
mod tests {
    use super::{MARKDOWN_LANGUAGE, editor_highlighter, editor_language, log};

    #[test]
    fn log_files_keep_highlighting_at_large_sizes() {
        for name in ["service.log", "service.LOG", "service.log.2"] {
            let language = editor_language(name);
            assert_eq!(language, (log::LABEL, log::LANGUAGE));
            assert_eq!(editor_highlighter(language.1, true), log::LANGUAGE);
        }
        assert_eq!(
            editor_highlighter(editor_language("main.rs").1, true),
            "text"
        );
    }

    #[test]
    fn bash_startup_files_use_shell_highlighting() {
        for name in [
            ".bashrc",
            ".bash_profile",
            ".bash_login",
            ".bash_logout",
            ".profile",
            "bashrc",
            "setup.sh",
        ] {
            assert_eq!(editor_language(name), ("Shell", "bash"));
        }
    }

    #[test]
    fn markdown_file_extensions_enable_preview_case_insensitively() {
        for name in ["README.md", "guide.MARKDOWN", "guide.mdown", "guide.mkd"] {
            let language = editor_language(name);
            assert_eq!(language, ("Markdown", MARKDOWN_LANGUAGE));
            assert_eq!(editor_highlighter(language.1, true), "text");
        }
        for name in ["README", "guide.md.bak", "guide.txt"] {
            assert_ne!(editor_language(name).1, MARKDOWN_LANGUAGE);
        }
    }
}
