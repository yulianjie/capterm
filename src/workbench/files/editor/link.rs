//! Read-only file views for Bot replies. No terminal or editable tab is needed.
use super::*;
use crate::workbench::{bot_discovery::Target, markdown};
use anyhow::{Context as _, Result, ensure};
use gpui_kit::component::Theme;

pub(in crate::workbench) enum Loaded {
    Image(Arc<Image>),
    Markdown(String, Option<ReportImages>),
    Source(String, bool),
}

// Read dependent images separately so a large SSH transfer cannot block the report.
pub(in crate::workbench) struct ReportImages {
    source: FileSource,
    directory: String,
    paths: Vec<String>,
}

impl ReportImages {
    pub(in crate::workbench) async fn load(self) -> HashMap<String, Arc<Image>> {
        // Bot previews never fetch remote URLs embedded in a report.
        preview::load_images(self.source, self.directory, false, self.paths).await
    }
}

pub(in crate::workbench) async fn read(target: Target, file: FileLink) -> Result<Loaded> {
    let (source, directory) = match target {
        Target::Local => (FileSource::Local, file.directory),
        Target::Ssh(connection) => (
            FileSource::Ssh(connection),
            ssh_link_directory(&file.directory),
        ),
        Target::Wsl(distro) => {
            let paths = crate::local::wsl_paths(Some(&distro)).await?;
            let directory =
                wsl_link_directory(&paths, &file.directory).context("无法转换 WSL 文件路径")?;
            ensure!(!file.name.contains(':'), "无法转换 WSL 文件名");
            (FileSource::Local, directory)
        }
    };
    let name = &file.name;
    if name.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "webp"
        )
    }) {
        return preview::load_link_image(&source, &directory, name)
            .await
            .map(Loaded::Image)
            .context("无法读取图片。请检查文件路径、格式和大小（上限 8 MiB）。");
    }
    let path = match &source {
        FileSource::Local => Path::new(&directory)
            .join(name)
            .to_string_lossy()
            .into_owned(),
        FileSource::Ssh(_) => remote_path(&directory, name),
    };
    let data = source
        .open_text(&path, TextEncoding::Utf8, 1)
        .await?
        .context("无法预览此文件。可在终端的文件面板中查看。")?;
    let text = normalize(&data.text);
    if file.position.is_none() && editor_language(name).1 == MARKDOWN_LANGUAGE && !data.truncated {
        let text = markdown::normalize_math_delimiters(&text);
        let paths = preview::image_paths(&text);
        let images = (!paths.is_empty()).then_some(ReportImages {
            source,
            directory,
            paths,
        });
        Ok(Loaded::Markdown(text, images))
    } else {
        Ok(Loaded::Source(text.into_owned(), data.truncated))
    }
}

pub(in crate::workbench) struct Content(View, Option<String>);

enum View {
    Markdown(MarkdownPreview),
    Image(Arc<Image>),
    Source(Entity<EditorState>),
}

impl Loaded {
    pub(in crate::workbench) fn install(
        self,
        file: &FileLink,
        window: &mut Window,
        cx: &mut App,
    ) -> Content {
        match self {
            Self::Image(image) => Content(View::Image(image), None),
            Self::Markdown(text, _) => Content(
                View::Markdown(MarkdownPreview::from_text(&text, false, cx)),
                None,
            ),
            Self::Source(text, truncated) => {
                let large = text.len() > FULL_EDITOR_BYTES;
                let language = editor_highlighter(editor_language(&file.name).1, large);
                let state = cx.new(|cx| {
                    let mut state = EditorState::new(window, cx)
                        .language(language)
                        .soft_wrap(wrap_editor_text(&text, large))
                        .folding(false)
                        .line_number(true)
                        .default_value(text.as_str());
                    if language == log::LANGUAGE {
                        log::install(&mut state, cx);
                    }
                    state
                });
                let mut note = truncated.then(|| "仅显示文件的前 1 MiB。".to_owned());
                if let Some(position) = file.position {
                    state.update(cx, |state, cx| {
                        let row = position.line as usize;
                        if row < state.text().lines_len() {
                            let start = state.text().position_to_offset(&position);
                            let end = state.text().line_end_offset(row);
                            // Reveal the destination without taking focus from the composer.
                            state.set_selected_range_with_direction(start..end, true, cx);
                        } else {
                            note = Some(format!(
                                "第 {} 行超出{}范围。",
                                row + 1,
                                if truncated {
                                    "预览（前 1 MiB）"
                                } else {
                                    "文件"
                                }
                            ));
                        }
                    });
                }
                Content(View::Source(state), note)
            }
        }
    }
}

impl Content {
    pub(in crate::workbench) fn set_images(
        &mut self,
        images: HashMap<String, Arc<Image>>,
        cx: &mut App,
    ) {
        if let View::Markdown(preview) = &mut self.0 {
            preview.images = Arc::new(images);
            preview.invalidate_images(cx);
        }
    }

    pub(in crate::workbench) fn render(
        &self,
        id: u64,
        name: &str,
        viewport: Size<Pixels>,
        p: Palette,
        open_file: impl Fn(&str, &mut Window, &mut App) + Send + Sync + 'static,
        cx: &App,
    ) -> AnyElement {
        match &self.0 {
            View::Markdown(preview) => preview.render(id, name, p, open_file).into_any_element(),
            View::Image(image) => row()
                .size_full()
                .justify_center()
                .child(
                    img(image.clone())
                        .w((viewport.width - px(24.)).max(px(1.)))
                        .h((viewport.height - px(24.)).max(px(1.)))
                        .flex_shrink_0()
                        .object_fit(ObjectFit::Contain)
                        .with_fallback(move || {
                            div()
                                .text_color(p.muted)
                                .child("图片解码失败。")
                                .into_any_element()
                        }),
                )
                .into_any_element(),
            View::Source(state) => col()
                .size_full()
                .min_h_0()
                .children(self.1.as_ref().map(|note| {
                    div()
                        .px(px(12.))
                        .py(px(6.))
                        .bg(p.tint)
                        .text_color(p.muted)
                        .text_size(ui_text(12.))
                        .child(note.clone())
                }))
                .child(
                    div().flex_1().min_h_0().overflow_hidden().child(
                        Editor::new(state)
                            .size_full()
                            .bordered(false)
                            .appearance(false)
                            .font_family(Theme::global(cx).mono_font_family.clone())
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .readonly(true)
                            .aria_label(format!("只读预览：{name}")),
                    ),
                )
                .into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::bot_links::resolve;
    use std::fs;

    #[tokio::test]
    async fn reads_report_images_and_source_from_the_file_environment() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().to_str().unwrap();
        let read_local = |path| read(Target::Local, resolve(path, root, false).unwrap());
        fs::write(
            dir.path().join("report.md"),
            "# Result\n![Plot](plot.png)\n",
        )?;
        image::RgbaImage::new(4, 3).save(dir.path().join("plot.png"))?;
        let Loaded::Markdown(_, Some(images)) = read_local("report.md").await? else {
            panic!()
        };
        assert!(images.load().await.contains_key("plot.png"));
        assert!(matches!(read_local("plot.png").await?, Loaded::Image(_)));
        assert!(matches!(
            read_local("report.md#L2").await?,
            Loaded::Source(_, false)
        ));
        fs::write(dir.path().join("data.csv"), "x,y\r\n1,2")?;
        assert!(
            matches!(read_local("data.csv").await?, Loaded::Source(text, false) if text == "x,y\n1,2")
        );
        fs::write(dir.path().join("large.log"), vec![b'x'; 1024 * 1024 + 8])?;
        assert!(
            matches!(read_local("large.log").await?, Loaded::Source(text, true) if text.len() == 1024*1024)
        );
        fs::write(dir.path().join("binary"), b"abc\0def")?;
        assert!(read_local("binary").await.is_err());
        assert!(read_local("missing.md").await.is_err());
        Ok(())
    }
}
