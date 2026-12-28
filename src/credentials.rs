use std::sync::Mutex;

use anyhow::{Context, Result, anyhow};
use keyring_core::{Entry, Error};
use sha2::{Digest, Sha256};

use crate::config::{ConnectionProfile, Protocol};

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
use keyring_core::api::CredentialStoreApi;

// Some platform stores read or search for the entry before writing it.
static STORE_ACCESS: Mutex<()> = Mutex::new(());

pub fn load(profile: &ConnectionProfile) -> Result<Option<String>> {
    with_entry(profile, |entry| match entry.get_password() {
        Ok(password) => Ok(Some(password)),
        Err(Error::NoEntry) => Ok(None),
        Err(error) => Err(error),
    })
    .with_context(|| format!("无法读取已保存的 {} 密码", profile.protocol.label()))
}

pub fn save(profile: &ConnectionProfile, password: &str) -> Result<()> {
    with_entry(profile, |entry| entry.set_password(password))
        .with_context(|| format!("无法保存 {} 密码", profile.protocol.label()))
}

pub fn remove(profile: &ConnectionProfile) -> Result<()> {
    if !matches!(profile.protocol, Protocol::Ssh | Protocol::Vnc) {
        return Ok(());
    }
    with_entry(profile, |entry| match entry.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(error) => Err(error),
    })
    .with_context(|| format!("无法移除已保存的 {} 密码", profile.protocol.label()))
}

pub fn same_target(first: &ConnectionProfile, second: &ConnectionProfile) -> bool {
    first.protocol == second.protocol && target(first) == target(second)
}

/// Return whether two saved profiles describe the same connection endpoint.
///
/// Profile IDs are deliberately part of [`same_target`] because they identify
/// distinct credential entries.  They must not be part of the endpoint check:
/// importing an SSH alias or saving the same host again can legitimately give
/// the same machine a new profile ID.  This helper is used when migrating Bot
/// references after one of those duplicate profiles is removed.
pub fn same_endpoint(first: &ConnectionProfile, second: &ConnectionProfile) -> bool {
    first.protocol == second.protocol
        && first.host == second.host
        && first.user == second.user
        && first.port == second.port
        && first.auth == second.auth
        && first.identity_files == second.identity_files
        && first.jumps == second.jumps
        && first.ssh == second.ssh
}

fn target(profile: &ConnectionProfile) -> ([&str; 3], u16) {
    ([&profile.id, &profile.host, &profile.user], profile.port)
}

fn entry_key(profile: &ConnectionProfile) -> String {
    let (fields, port) = target(profile);
    let mut hash = Sha256::new();
    for field in fields {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    hash.update(port.to_be_bytes());
    hex::encode(hash.finalize())
}

fn with_entry<T>(
    profile: &ConnectionProfile,
    operation: impl FnOnce(Entry) -> keyring_core::Result<T>,
) -> Result<T> {
    let _guard = STORE_ACCESS
        .lock()
        .map_err(|_| anyhow!("系统凭据存储锁不可用"))?;
    let service = match profile.protocol {
        Protocol::Ssh => "CapTerm SSH",
        Protocol::Vnc => "CapTerm VNC",
        _ => return Err(anyhow!("{} 会话没有密码凭据", profile.protocol.label())),
    };
    let entry = native_entry(service, &entry_key(profile)).map_err(safe_error)?;
    operation(entry).map_err(safe_error)
}

fn safe_error(error: Error) -> anyhow::Error {
    // Some error variants carry raw credential bytes in their Debug representation.
    match error {
        Error::BadEncoding(_) | Error::BadDataFormat(..) => anyhow!("系统凭据的密码格式无效"),
        other => anyhow!("{other}"),
    }
}

#[cfg(windows)]
fn native_entry(service: &str, key: &str) -> keyring_core::Result<Entry> {
    let target = format!("{service}/{key}");
    let options = [("target", target.as_str()), ("persistence", "local")].into();
    windows_native_keyring_store::Store::new()?.build(service, key, Some(&options))
}

#[cfg(target_os = "macos")]
fn native_entry(service: &str, key: &str) -> keyring_core::Result<Entry> {
    apple_native_keyring_store::keychain::Store::new()?.build(service, key, None)
}

#[cfg(target_os = "linux")]
fn native_entry(service: &str, key: &str) -> keyring_core::Result<Entry> {
    let options = [("label", service)].into();
    zbus_secret_service_keyring_store::Store::new()?.build(service, key, Some(&options))
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn native_entry(_: &str, _: &str) -> keyring_core::Result<Entry> {
    Err(Error::NotSupportedByStore(
        "当前平台没有可用的系统凭据存储".into(),
    ))
}
