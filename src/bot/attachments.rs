use std::{
    borrow::Cow,
    collections::HashSet,
    fmt::Write as _,
    io::Write as _,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use anyhow::{Context, Result, ensure};
use gpui_kit::{Image, ImageFormat};
use regex::Regex;
use tokio::sync::watch;
use uuid::Uuid;

use crate::ssh::{Connection, TransferChoice, TransferOptions, TransferOutcome, TransferSignal};

use super::{BotCli, wsl};

const REMOTE_CLIPBOARD: &str = "/tmp/capterm";
static IMAGE_REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[图片 (paste-[a-f0-9]{32}\.(?:png|jpg|webp|gif|bmp|tiff|ico|pnm|svg))\]")
        .expect("valid clipboard image pattern")
});

fn directory() -> Result<PathBuf> {
    let settings = crate::config::settings_path()?;
    Ok(settings
        .parent()
        .context("找不到 CapTerm 配置目录")?
        .join("bot-attachments"))
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct ImageAttachment(String);

impl ImageAttachment {
    pub(crate) fn path(&self) -> Result<PathBuf> {
        Ok(directory()?.join(&self.0))
    }
}

pub(crate) fn image_message<'a>(text: &'a str, images: &[ImageAttachment]) -> Cow<'a, str> {
    if images.is_empty() {
        return Cow::Borrowed(text);
    }
    let mut prompt = text.trim().to_owned();
    if !prompt.is_empty() {
        prompt.push('\n');
    }
    for image in images {
        let _ = writeln!(prompt, "[图片 {}]", image.0);
    }
    Cow::Owned(prompt)
}

pub(crate) fn message_images(text: &str) -> Vec<ImageAttachment> {
    references(text, text)
        .into_iter()
        .map(|(_, name)| ImageAttachment(name.to_owned()))
        .collect()
}

pub(crate) fn message_text(text: &str) -> Cow<'_, str> {
    IMAGE_REFERENCE.replace_all(text, "")
}

pub(crate) fn message_label(text: &str) -> Cow<'_, str> {
    let display = message_text(text);
    if matches!(display, Cow::Owned(_)) && display.trim().is_empty() {
        Cow::Borrowed("图片")
    } else {
        display
    }
}

pub(crate) fn save_image(image: &Image) -> Result<ImageAttachment> {
    save_image_in(&directory()?, image)
}

fn save_image_in(dir: &Path, image: &Image) -> Result<ImageAttachment> {
    std::fs::create_dir_all(dir)?;
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    let extension = if image.format == ImageFormat::Bmp {
        let decoded = image::load_from_memory_with_format(&image.bytes, image::ImageFormat::Bmp)?;
        decoded.write_to(&mut staged, image::ImageFormat::Png)?;
        "png"
    } else {
        staged.write_all(&image.bytes)?;
        image.format.extension()
    };
    let name = format!("paste-{}.{extension}", Uuid::new_v4().simple());
    staged.persist_noclobber(dir.join(&name))?;
    Ok(ImageAttachment(name))
}

fn references<'a>(prompt: &str, source: &'a str) -> Vec<(&'a str, &'a str)> {
    let mut seen = HashSet::new();
    IMAGE_REFERENCE
        .captures_iter(source)
        .map(|capture| {
            let (reference, [name]) = capture.extract();
            (reference, name)
        })
        .filter(|(reference, name)| prompt.contains(reference) && seen.insert(*name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_bitmap_is_saved_as_a_png_and_only_current_images_are_referenced() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut bmp = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 3).write_to(&mut bmp, image::ImageFormat::Bmp)?;
        let photo = Image::from_bytes(ImageFormat::Bmp, bmp.into_inner());
        let attachment = save_image_in(directory.path(), &photo)?;
        let reference = image_message("", std::slice::from_ref(&attachment));
        let reference = reference.trim();
        let old_reference = "[图片 paste-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.png]";
        let prompt = format!("{old_reference}\n{reference}\n{reference}");
        let found = references(&prompt, &reference);
        assert_eq!(found.len(), 1);
        let (matched, name) = found[0];
        assert_eq!(matched, reference);
        assert_eq!(message_images(&prompt).len(), 2);
        assert_eq!(message_label(reference), "图片");
        assert_eq!(
            message_text(&image_message("检查截图", &[attachment])).trim(),
            "检查截图"
        );
        assert!(name.ends_with(".png"));
        let path = directory.path().join(name);
        let png = image::load_from_memory(&std::fs::read(&path)?)?;
        assert_eq!((png.width(), png.height()), (2, 3));
        let prepared = PreparedImages {
            paths: vec![path.display().to_string()],
            ..Default::default()
        };
        assert_eq!(
            prepared.args(BotCli::Codex).next().unwrap(),
            format!("--image={}", path.display())
        );
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct PreparedImages {
    pub(crate) paths: Vec<String>,
    guest: Option<wsl::Scratch>,
}

impl PreparedImages {
    pub(crate) async fn prepare<'a>(
        prompt: &'a str,
        source: &str,
        distribution: Option<&str>,
        connection: Option<&Connection>,
    ) -> Result<(Cow<'a, str>, Self)> {
        let references = references(prompt, source);
        let mut images = Self::default();
        if references.is_empty() {
            return Ok((Cow::Borrowed(prompt), images));
        }
        let directory = directory()?;
        let mut prompt = prompt.to_owned();
        if let Some(connection) = connection {
            connection
                .prepare_clipboard_directory(REMOTE_CLIPBOARD)
                .await?;
        } else if let Some(distro) = distribution {
            images.guest = Some(wsl::Scratch::create(distro).await?);
        }
        prompt.push_str("\n\nAttached images:\n");
        for (reference, name) in references {
            let path = directory.join(name);
            let result = images.stage(&path, name, connection).await;
            let target = match result {
                Ok(target) => target,
                Err(error) => {
                    images.cleanup(connection).await;
                    return Err(error).with_context(|| format!("准备粘贴的图片 {name}"));
                }
            };
            let _ = writeln!(prompt, "{reference}: {target}");
            images.paths.push(target);
        }
        Ok((Cow::Owned(prompt), images))
    }

    async fn stage(
        &self,
        path: &Path,
        name: &str,
        connection: Option<&Connection>,
    ) -> Result<String> {
        ensure!(
            tokio::fs::symlink_metadata(path).await?.is_file(),
            "找不到图片文件"
        );
        if let Some(connection) = connection {
            let (_signal, watch) = watch::channel(TransferSignal::Running);
            let options = TransferOptions {
                choice: TransferChoice::KeepBoth,
                preserve_metadata: false,
            };
            let result = connection
                .upload_file(path, REMOTE_CLIPBOARD, options, watch, |_, _| {})
                .await?;
            let TransferOutcome::Complete(remote) = result else {
                anyhow::bail!("图片上传未完成");
            };
            Ok(remote)
        } else if let Some(guest) = &self.guest {
            let dest = guest.host.join(name);
            tokio::fs::copy(path, &dest).await?;
            guest.guest_path(&dest)
        } else {
            Ok(path.to_str().context("图片路径不是 UTF-8")?.to_owned())
        }
    }

    pub(crate) async fn cleanup(&self, connection: Option<&Connection>) {
        if let Some(connection) = connection {
            for path in &self.paths {
                connection.remove_clipboard_image(path).await;
            }
        }
    }

    pub(crate) fn args(&self, cli: BotCli) -> impl Iterator<Item = String> {
        self.paths.iter().filter_map(move |path| match cli {
            BotCli::Codex => Some(format!("--image={path}")),
            BotCli::OpenCode => Some(format!("--file={path}")),
            BotCli::Pi => Some(format!("@{path}")),
            _ => None,
        })
    }
}
