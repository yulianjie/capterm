//! Shared size limits, encoding detection and binary checks for local previews.
use crate::file_text::{
    FileText, PREVIEW_BYTES, TEXT_PROBE_BYTES, TextEncoding, decode_text, decode_text_buffer,
    strip_bom,
};
use anyhow::Result;
use std::fs::{File, Metadata};
use std::io::Read;
use std::time::UNIX_EPOCH;

pub(super) fn read_text(
    file: &mut File,
    metadata: &Metadata,
    encoding: TextEncoding,
    edit_limit: u64,
) -> Result<Option<FileText>> {
    let mut data = Vec::with_capacity(metadata.len().min(TEXT_PROBE_BYTES as u64) as usize);
    let prefix = (&mut *file)
        .take(TEXT_PROBE_BYTES as u64)
        .read_to_end(&mut data)?;
    let encoding = if encoding == TextEncoding::Gbk {
        encoding
    } else {
        [
            TextEncoding::Utf8,
            TextEncoding::Utf16Le,
            TextEncoding::Utf16Be,
        ]
        .into_iter()
        .find(|&candidate| strip_bom(&data, candidate).1)
        .unwrap_or(TextEncoding::Utf8)
    };
    let (probe, _) = strip_bom(&data, encoding);
    if decode_local(probe, encoding, prefix == TEXT_PROBE_BYTES).is_none() {
        return Ok(None);
    }

    let oversized = metadata.len() > edit_limit;
    let read_limit = if oversized { PREVIEW_BYTES } else { edit_limit };
    if prefix == TEXT_PROBE_BYTES {
        let budget = metadata.len().saturating_add(1).min(read_limit + 1);
        data.reserve_exact((budget as usize).saturating_sub(prefix));
        file.take(read_limit + 1 - prefix as u64)
            .read_to_end(&mut data)?;
    }
    let truncated = data.len() as u64 > read_limit;
    if truncated {
        data.truncate(PREVIEW_BYTES as usize);
    }
    Ok(decode_text_buffer(data, encoding, truncated)
        .filter(|(text, _)| is_local_text(text))
        .map(|(text, bom)| FileText {
            text,
            readonly: truncated || oversized || metadata.permissions().readonly(),
            truncated,
            encoding,
            size: Some(metadata.len()),
            mtime: modified_seconds(metadata),
            bom,
            edit_limit,
        }))
}

fn decode_local(data: &[u8], encoding: TextEncoding, truncated: bool) -> Option<String> {
    decode_text(data, encoding, truncated).filter(|text| is_local_text(text))
}

pub(super) fn is_local_text(text: &str) -> bool {
    !text.bytes().any(|byte| {
        byte.is_ascii_control() && !matches!(byte, b'\t' | b'\r' | b'\n' | 0x0b | 0x0c | 0x1b)
    })
}

pub(super) fn modified_seconds(metadata: &Metadata) -> Option<u32> {
    metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs()
        .try_into()
        .ok()
}
