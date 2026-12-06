use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub(crate) const PAGE_SIZE: usize = 200;
#[cfg(windows)]
const VOLUMES: &str = "capterm://local-volumes";

pub(crate) struct FolderListing {
    pub path: String,
    pub parent: Option<String>,
    pub folders: Vec<(String, String)>,
    pub offset: usize,
    pub truncated: bool,
    pub selectable: bool,
}

pub(crate) fn local_path(value: &str) -> Result<PathBuf> {
    if value.is_empty() || value == "~" {
        return dirs::home_dir().context("无法定位本机用户目录");
    }
    if let Some(suffix) = value.strip_prefix("~/") {
        return Ok(dirs::home_dir()
            .context("无法定位本机用户目录")?
            .join(suffix));
    }
    std::path::absolute(Path::new(value)).context("无法解析本机目录")
}

pub(crate) fn local_page(value: &str, offset: usize) -> Result<FolderListing> {
    #[cfg(windows)]
    if value == VOLUMES {
        // GetLogicalDrives returns a bit mask and does not open removable/network media.
        let mask = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
        anyhow::ensure!(mask != 0, "无法读取本机驱动器");
        let folders = (0..26)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| {
                let path = format!("{}:\\", char::from(b'A' + i));
                (path.clone(), path)
            })
            .collect();
        return Ok(FolderListing {
            path: VOLUMES.into(),
            parent: None,
            folders,
            offset: 0,
            truncated: false,
            selectable: false,
        });
    }
    let path = local_path(value)?;
    let mut folders = Vec::new();
    let mut found = 0;
    let mut truncated = false;
    for entry in std::fs::read_dir(&path).with_context(|| format!("读取目录 {}", path.display()))?
    {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if !(file_type.is_dir() || file_type.is_symlink() && entry.path().is_dir()) {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.chars().any(char::is_control) {
            continue;
        }
        if found >= offset {
            if folders.len() == PAGE_SIZE {
                truncated = true;
                break;
            }
            folders.push((name, entry.path().to_string_lossy().into_owned()));
        }
        found += 1;
    }
    folders.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let parent = path.parent().map(|p| p.to_string_lossy().into_owned());
    #[cfg(windows)]
    let parent = parent.or_else(|| Some(VOLUMES.into()));
    Ok(FolderListing {
        path: path.to_string_lossy().into_owned(),
        parent,
        offset,
        folders,
        truncated,
        selectable: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages_only_directories_including_empty_and_hidden_folders() -> Result<()> {
        let root = tempfile::tempdir()?;
        for i in 0..PAGE_SIZE + 2 {
            std::fs::create_dir(root.path().join(format!(".folder-{i}")))?;
        }
        std::fs::write(root.path().join("file"), b"ignored")?;
        let path = root.path().to_str().unwrap();
        let first = local_page(path, 0)?;
        let second = local_page(path, PAGE_SIZE)?;
        assert!(first.truncated && first.selectable && !second.truncated);
        assert_eq!(first.folders.len(), PAGE_SIZE);
        assert_eq!(second.folders.len(), 2);
        assert_eq!(
            first
                .folders
                .iter()
                .chain(&second.folders)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            PAGE_SIZE + 2
        );
        let child = local_page(&second.folders[0].1, 0)?;
        assert!(child.selectable && child.folders.is_empty());
        assert_eq!(child.parent.as_deref(), Some(path));
        Ok(())
    }
}
