use std::{
    fs::File,
    io::{Cursor, Read},
    path::Path,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui_kit::{Image, ImageFormat as DisplayFormat};
use image::{
    DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits,
    codecs::png::PngEncoder, imageops::FilterType,
};
use serde::{Deserialize, Deserializer, Serializer};

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_DECODER_BYTES: u64 = 128 * 1024 * 1024;
const THUMBNAIL_SIZE: u32 = 64;
const MAX_THUMBNAIL_BYTES: usize = 24 * 1024;

pub(crate) fn read_local(path: &Path) -> Result<Arc<Image>> {
    let metadata = path.metadata().context("无法读取头像图片")?;
    ensure!(metadata.is_file(), "请选择本地图片文件。");
    ensure!(metadata.len() <= MAX_FILE_BYTES, "头像图片不能超过 8 MiB。");
    let mut bytes = Vec::new();
    File::open(path)
        .context("无法打开头像图片")?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("无法读取头像图片")?;
    ensure!(
        bytes.len() as u64 <= MAX_FILE_BYTES,
        "头像图片不能超过 8 MiB。"
    );
    let mut reader = ImageReader::new(Cursor::new(&bytes)).with_guessed_format()?;
    ensure!(
        matches!(
            reader.format(),
            Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)
        ),
        "请选择 PNG、JPG 或 WebP 图片。"
    );
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(MAX_DECODER_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().context("无法读取头像图片尺寸")?;
    ensure!(
        decoder.total_bytes() <= MAX_DECODER_BYTES,
        "头像图片尺寸过大。"
    );
    let orientation = decoder.orientation().context("无法读取头像图片方向")?;
    let mut image = DynamicImage::from_decoder(decoder).context("无法解码头像图片")?;
    image.apply_orientation(orientation);
    let side = image.width().min(image.height());
    ensure!(side > 0, "头像图片为空。");
    let square = image
        .crop_imm(
            (image.width() - side) / 2,
            (image.height() - side) / 2,
            side,
            side,
        )
        .resize_exact(THUMBNAIL_SIZE, THUMBNAIL_SIZE, FilterType::Triangle)
        .into_rgba8();
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(
            square.as_raw(),
            THUMBNAIL_SIZE,
            THUMBNAIL_SIZE,
            image::ExtendedColorType::Rgba8,
        )
        .context("无法保存头像缩略图")?;
    ensure!(png.len() <= MAX_THUMBNAIL_BYTES, "头像缩略图过大。");
    Ok(Arc::new(Image::from_bytes(DisplayFormat::Png, png)))
}

pub(super) fn serialize<S: Serializer>(image: &Image, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&STANDARD.encode(&image.bytes))
}

pub(super) fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Arc<Image>, D::Error> {
    let encoded = String::deserialize(deserializer)?;
    // Leave a damaged avatar empty so the rest of the task history can still load.
    Ok(Arc::new(
        decode_thumbnail(encoded).unwrap_or_else(Image::empty),
    ))
}

pub(super) mod optional {
    use super::*;

    pub(in crate::bot) fn serialize<S: Serializer>(
        image: &Option<Arc<Image>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match image {
            Some(image) => super::serialize(image, serializer),
            None => serializer.serialize_none(),
        }
    }

    pub(in crate::bot) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Arc<Image>>, D::Error> {
        Ok(Option::<String>::deserialize(deserializer)?
            .and_then(decode_thumbnail)
            .map(Arc::new))
    }
}

fn decode_thumbnail(encoded: String) -> Option<Image> {
    (encoded.len() <= MAX_THUMBNAIL_BYTES.div_ceil(3) * 4)
        .then(|| STANDARD.decode(encoded).ok())
        .flatten()
        .filter(|bytes| bytes.len() <= MAX_THUMBNAIL_BYTES && thumbnail_dimensions(bytes))
        .map(|bytes| Image::from_bytes(DisplayFormat::Png, bytes))
}

fn thumbnail_dimensions(bytes: &[u8]) -> bool {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let mut limits = Limits::default();
    limits.max_image_width = Some(THUMBNAIL_SIZE);
    limits.max_image_height = Some(THUMBNAIL_SIZE);
    limits.max_alloc = Some(1024 * 1024);
    reader.limits(limits);
    reader
        .into_decoder()
        .is_ok_and(|decoder| decoder.dimensions() == (THUMBNAIL_SIZE, THUMBNAIL_SIZE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::board::TaskAvatar;
    use crate::bot::{BotCli, BotDefinition, BotStore, CoordinatorChoice};

    #[test]
    fn imports_a_cropped_avatar_and_round_trips_without_the_original_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let selected = directory.path().join("test avatar.png");
        let image = image::RgbaImage::from_fn(120, 80, |x, _| {
            if (20..100).contains(&x) {
                image::Rgba([32, 208, 90, 255])
            } else {
                image::Rgba([211, 0, 37, 255])
            }
        });
        image.save(&selected)?;
        let avatar = TaskAvatar::Image(read_local(&selected)?);
        let stored = serde_json::to_string(&avatar)?;
        assert!(!stored.contains("test avatar.png"));
        directory.close()?;
        let TaskAvatar::Image(restored) = serde_json::from_str(&stored)? else {
            anyhow::bail!("persisted avatar should be an image");
        };
        let thumbnail =
            image::load_from_memory_with_format(&restored.bytes, ImageFormat::Png)?.into_rgba8();
        assert_eq!(thumbnail.dimensions(), (64, 64));
        assert!(
            thumbnail
                .pixels()
                .all(|pixel| *pixel == image::Rgba([32, 208, 90, 255]))
        );
        assert_eq!(
            serde_json::from_str::<TaskAvatar>(r#""document""#)?,
            TaskAvatar::Document
        );
        let mut bot: BotDefinition = serde_json::from_value(serde_json::json!({
            "id": "fixture", "name": "Assistant", "profile_id": "local:", "working_dir": "~"
        }))?;
        assert!(bot.avatar.is_none());
        let scope = bot.binding_scope(None)?;
        bot.avatar = Some(restored);
        let saved: BotDefinition = serde_json::from_str(&serde_json::to_string(&bot)?)?;
        assert_eq!(saved.avatar, bot.avatar);
        assert_eq!(saved.binding_scope(None)?, scope);
        let mut store = BotStore {
            coordinator_avatar: saved.avatar.clone(),
            ..BotStore::default()
        };
        let room = store.create_conversation("First")?;
        let choice = CoordinatorChoice {
            cli: Some(BotCli::Claude),
            ..CoordinatorChoice::default()
        };
        store.choose_coordinator(Some(&room), choice)?;
        store.create_conversation("Second")?;
        let restored: BotStore = serde_json::from_str(&serde_json::to_string(&store)?)?;
        assert_eq!(restored.coordinator_avatar, saved.avatar);
        assert!(
            serde_json::from_str::<BotStore>("{}")?
                .coordinator_avatar
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn invalid_avatar_files_fail_and_damaged_stored_avatars_fall_back() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let selected = directory.path().join("invalid.jpg");
        std::fs::write(&selected, b"not an image")?;
        assert!(read_local(&selected).is_err());
        File::create(&selected)?.set_len(MAX_FILE_BYTES + 1)?;
        assert!(read_local(&selected).is_err());
        let damaged = serde_json::from_str::<TaskAvatar>(r#"{"image":"invalid"}"#)?;
        assert!(matches!(damaged, TaskAvatar::Image(image) if image.bytes.is_empty()));
        Ok(())
    }
}
