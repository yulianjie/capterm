//! Background loads are restricted to the document tree. Interactive links
//! have their own resolver and are never opened by this module.
use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use super::super::FileSource;
use crate::workbench::markdown;
use tokio::io::AsyncReadExt;

const MAX_IMAGE: usize = 8 * 1024 * 1024;
const MAX_TOTAL: usize = 32 * 1024 * 1024;

fn relative_image(url: &str) -> Option<String> {
    let raw = url.split(['?', '#']).next()?;
    let name = percent_encoding::percent_decode_str(raw)
        .decode_utf8()
        .ok()?;
    if name.starts_with(['/', '~'])
        || name.contains([':', '\\'])
        || name.chars().any(char::is_control)
    {
        return None;
    }
    let mut parts = Vec::new();
    for part in name.split('/') {
        match part {
            "." => continue,
            "" | ".." => return None,
            _ if part.ends_with(['.', ' ']) => return None,
            _ => parts.push(part),
        }
    }
    let ext = parts.last()?.rsplit_once('.')?.1.to_ascii_lowercase();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp").then(|| parts.join("/"))
}

fn in_remote_directory(root: &str, path: &str) -> bool {
    root.starts_with('/')
        && path
            .strip_prefix(root.trim_end_matches('/'))
            .and_then(|rest| rest.strip_prefix('/'))
            .is_some_and(|rest| rest.split('/').all(|part| !matches!(part, "" | "." | "..")))
}

async fn read_file(
    source: &FileSource,
    directory: &str,
    name: &str,
    limit: usize,
) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    match source {
        FileSource::Local => {
            let root = tokio::fs::canonicalize(Path::new(directory)).await.ok()?;
            let path = tokio::fs::canonicalize(root.join(name)).await.ok()?;
            if !path.starts_with(&root) {
                return None;
            }
            let metadata = tokio::fs::metadata(&path).await.ok()?;
            if !metadata.is_file() || metadata.len() > limit as u64 {
                return None;
            }
            tokio::fs::File::open(path)
                .await
                .ok()?
                .take(limit as u64 + 1)
                .read_to_end(&mut bytes)
                .await
                .ok()?;
        }
        FileSource::Ssh(connection) => {
            let sftp = connection.sftp().await.ok()?;
            let root = sftp.canonicalize(directory).await.ok()?;
            let path = sftp
                .canonicalize(format!("{}/{name}", root.trim_end_matches('/')))
                .await
                .ok()?;
            if !in_remote_directory(&root, &path) {
                return None;
            }
            let metadata = sftp.metadata(&path).await.ok()?;
            if !metadata.file_type().is_file()
                || metadata.size.is_none_or(|size| size > limit as u64)
            {
                return None;
            }
            sftp.open(&path)
                .await
                .ok()?
                .take(limit as u64 + 1)
                .read_to_end(&mut bytes)
                .await
                .ok()?;
        }
    }
    (bytes.len() <= limit).then_some(bytes)
}

async fn fetch(client: &reqwest::Client, url: reqwest::Url, limit: usize) -> Option<Vec<u8>> {
    let mut response = client.get(url).send().await.ok()?;
    if !response.status().is_success()
        || response.content_length().is_some_and(|n| n > limit as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > limit - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

pub(in crate::workbench::files::editor) async fn load_images(
    source: FileSource,
    directory: String,
    allow_network: bool,
    paths: Vec<String>,
) -> HashMap<String, Arc<gpui_kit::Image>> {
    let mut images = HashMap::new();
    let mut total = 0;
    let mut client = None;
    // Spend the batch's time and byte budget on the document's own files first.
    let (web, mut files): (Vec<_>, Vec<_>) = paths
        .into_iter()
        .partition(|s| markdown::web_link(s).is_some());
    if allow_network {
        files.extend(web);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    for url in files.into_iter().take(32) {
        let limit = MAX_IMAGE.min(MAX_TOTAL - total);
        if limit == 0 {
            break;
        }
        let read = async {
            if let Some(parsed) = markdown::web_link(&url) {
                if !allow_network {
                    return None;
                }
                if client.is_none() {
                    client = reqwest::Client::builder()
                        .redirect_policy(reqwest::redirect::Policy::none())
                        .timeout(Duration::from_secs(8))
                        .build()
                        .ok();
                }
                fetch(client.as_ref()?, parsed, limit).await
            } else {
                let name = relative_image(&url)?;
                read_file(&source, &directory, &name, limit).await
            }
        };
        let Ok(result) = tokio::time::timeout_at(deadline, read).await else {
            break;
        };
        let Some(bytes) = result else {
            continue;
        };
        total += bytes.len();
        if let Some(image) = preview_image(bytes) {
            images.insert(url, image);
        }
    }
    images
}

pub(in crate::workbench::files::editor) async fn load_link_image(
    source: &FileSource,
    directory: &str,
    name: &str,
) -> Option<Arc<gpui_kit::Image>> {
    preview_image(read_file(source, directory, name, MAX_IMAGE).await?)
}

fn preview_image(bytes: Vec<u8>) -> Option<Arc<gpui_kit::Image>> {
    let format = image::guess_format(&bytes).ok()?;
    let display = match format {
        image::ImageFormat::Png => gpui_kit::ImageFormat::Png,
        image::ImageFormat::Jpeg => gpui_kit::ImageFormat::Jpeg,
        image::ImageFormat::WebP => gpui_kit::ImageFormat::Webp,
        _ => return None,
    };
    let (width, height) = image::ImageReader::with_format(std::io::Cursor::new(&bytes), format)
        .into_dimensions()
        .ok()?;
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || u64::from(width) * u64::from(height) > 16_777_216
    {
        return None;
    }
    Some(Arc::new(gpui_kit::Image::from_bytes(display, bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_images_are_relative_and_stay_in_the_document_tree() {
        assert_eq!(
            relative_image("./img/fig%201.PNG").as_deref(),
            Some("img/fig 1.PNG")
        );
        for url in [
            "/pic.png",
            "~/pic.png",
            "../sibling/pic.png",
            "%2e%2e/pic.png",
            "file:///images/a.png",
            "C:/pic.png",
            r"\\host\share\pic.png",
            "//host/x.png",
            "images/a.txt",
            "data:image/png;base64,AA",
        ] {
            assert!(relative_image(url).is_none(), "{url}");
        }
        assert!(in_remote_directory("/docs", "/docs/img/fig.png"));
        assert!(!in_remote_directory("/docs", "/docs-other/fig.png"));
        assert!(!in_remote_directory("/docs", "/docs/../fig.png"));
        assert!(in_remote_directory("/", "/fig.png"));
    }

    #[tokio::test]
    async fn only_enabled_previews_fetch_http_images() -> anyhow::Result<()> {
        use tokio::{io::AsyncWriteExt, net::TcpListener};
        let server = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/figure.png", server.local_addr()?);
        let images = load_images(FileSource::Local, String::new(), false, vec![url.clone()]).await;
        assert!(images.is_empty());
        assert!(
            tokio::time::timeout(Duration::from_millis(50), server.accept())
                .await
                .is_err()
        );
        let mut data = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(2, 3).write_to(&mut data, image::ImageFormat::Png)?;
        let data = data.into_inner();
        let serving = tokio::spawn(async move {
            let (mut stream, _) = server.accept().await?;
            use tokio::io::{AsyncBufReadExt, BufReader};
            let mut input = BufReader::new(&mut stream);
            let mut line = String::new();
            input.read_line(&mut line).await?;
            assert!(line.starts_with("GET /figure.png "));
            loop {
                line.clear();
                if input.read_line(&mut line).await? == 0 || line == "\r\n" {
                    break;
                }
            }
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len()
                    )
                    .as_bytes(),
                )
                .await?;
            stream.write_all(&data).await
        });
        let images = load_images(FileSource::Local, String::new(), true, vec![url.clone()]).await;
        assert!(images.contains_key(&url));
        serving.await??;
        Ok(())
    }
}
