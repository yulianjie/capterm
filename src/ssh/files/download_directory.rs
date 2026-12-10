use super::*;

struct DownloadEntry {
    remote: String,
    relative: PathBuf,
    metadata: FileAttributes,
}

impl Connection {
    pub(crate) async fn download_directory(
        &self,
        remote: &str,
        local: &Path,
        options: TransferOptions,
        mut signal: watch::Receiver<TransferSignal>,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<TransferOutcome> {
        if !transfer_permit(&mut signal).await {
            return Ok(TransferOutcome::Cancelled);
        }
        let name = local
            .file_name()
            .and_then(|name| name.to_str())
            .context("需要 UTF-8 文件夹名")?;
        ensure!(valid_local_name(name), "本地文件夹名无效");
        let parent = local
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if options.choice != TransferChoice::KeepBoth
            && let Some(conflict) = local_conflict(local).await?
        {
            return Ok(directory_conflict(options.choice, conflict));
        }

        let sftp = self.sftp().await?;
        let Some((entries, total)) = directory_entries(&sftp, remote, &mut signal).await? else {
            return Ok(TransferOutcome::Cancelled);
        };
        progress(0, total);
        let resolved_parent = fs::canonicalize(parent)
            .await
            .with_context(|| format!("打开下载目录 {}", parent.display()))?;
        let staged = tempfile::Builder::new()
            .prefix(".capterm-")
            .tempdir_in(&resolved_parent)?;
        let tree = staged.path().join("download");
        let mut copied = 0;
        for entry in &entries {
            if !transfer_permit(&mut signal).await {
                return Ok(TransferOutcome::Cancelled);
            }
            let target = tree.join(&entry.relative);
            if entry.metadata.file_type().is_dir() {
                fs::create_dir(&target)
                    .await
                    .with_context(|| format!("创建本地文件夹 {}", target.display()))?;
                continue;
            }
            let mut file = File::create_new(&target)
                .await
                .with_context(|| format!("创建本地文件 {}", target.display()))?;
            let metadata = sftp.symlink_metadata(&entry.remote).await?;
            ensure!(
                metadata.file_type().is_file(),
                "远端文件类型已变更：{}",
                entry.remote
            );
            let mut written = 0;
            if !copy_download(
                &sftp,
                &entry.remote,
                &mut file,
                metadata.size.unwrap_or_default(),
                &mut signal,
                |bytes, _| {
                    written = bytes;
                    progress(copied + bytes, total);
                },
            )
            .await
            .with_context(|| format!("下载 {}", entry.remote))?
            {
                return Ok(TransferOutcome::Cancelled);
            }
            copied += written;
            file.sync_all().await?;
            if options.preserve_metadata {
                preserve_local_download_metadata(&file.into_std().await, &metadata)?;
            }
        }
        progress(copied, copied);

        let Some(_guard) = commit_lock(&self.edit_lock, &mut signal).await else {
            return Ok(TransferOutcome::Cancelled);
        };
        let mut filename = name.to_owned();
        let mut suffix = 1;
        loop {
            // Publish the completed tree in one operation, without replacing a directory
            // or file another transfer created while this one was running.
            let destination = resolved_parent.join(&filename);
            match rename_directory_noclobber(&tree, &destination) {
                Ok(()) => {
                    return Ok(TransferOutcome::Complete(
                        local
                            .with_file_name(filename)
                            .to_string_lossy()
                            .into_owned(),
                    ));
                }
                Err(error) => {
                    let Some(conflict) = local_conflict(&destination).await? else {
                        return Err(error).context("保存下载的文件夹");
                    };
                    if options.choice != TransferChoice::KeepBoth {
                        return Ok(directory_conflict(options.choice, conflict));
                    }
                    filename = format!("{name} ({suffix})");
                    suffix += 1;
                }
            }
        }
    }
}

fn directory_conflict(choice: TransferChoice, conflict: TransferConflict) -> TransferOutcome {
    if choice == TransferChoice::Skip {
        TransferOutcome::Skipped
    } else {
        TransferOutcome::Conflict(conflict)
    }
}

async fn directory_entries(
    sftp: &SftpSession,
    remote: &str,
    signal: &mut watch::Receiver<TransferSignal>,
) -> Result<Option<(Vec<DownloadEntry>, u64)>> {
    let mut directories = vec![(remote.to_owned(), PathBuf::new())];
    let mut entries = Vec::new();
    let mut total = 0u64;
    while let Some((remote, relative)) = directories.pop() {
        if !transfer_permit(signal).await {
            return Ok(None);
        }
        let metadata = sftp.symlink_metadata(&remote).await?;
        ensure!(
            metadata.file_type().is_dir(),
            "远端路径不是普通文件夹：{remote}"
        );
        entries.push(DownloadEntry {
            remote: remote.clone(),
            relative: relative.clone(),
            metadata,
        });
        for item in sftp
            .read_dir(&remote)
            .await
            .with_context(|| format!("读取 {remote}"))?
        {
            let metadata = item.metadata();
            let kind = metadata.file_type();
            // Links and special files may point outside the selected tree or block reads.
            if !kind.is_dir() && !kind.is_file() {
                continue;
            }
            let name = item.file_name();
            let child = item.path();
            ensure!(valid_local_name(&name), "本地系统不支持此名称：{child}");
            let relative = relative.join(name);
            if kind.is_dir() {
                directories.push((child, relative));
            } else {
                total = total.saturating_add(metadata.size.unwrap_or_default());
                entries.push(DownloadEntry {
                    remote: child,
                    relative,
                    metadata,
                });
            }
        }
    }
    Ok(Some((entries, total)))
}

#[cfg(windows)]
fn rename_directory_noclobber(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    use windows::core::PCWSTR;

    let from: Vec<_> = std::path::absolute(from)?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let to: Vec<_> = std::path::absolute(to)?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    // Both paths are NUL-terminated and remain live for the call.
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(|error| std::io::Error::from_raw_os_error((error.code().0 & 0xffff) as i32))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_directory_noclobber(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // Both paths are NUL-terminated and remain live for the call.
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}
