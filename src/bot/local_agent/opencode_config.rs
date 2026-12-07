use std::{io::ErrorKind, path::Path};

use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};
use tokio::{fs, process::Command};

use super::{ConfigEnvironment, read_limited};

const AGENT: &str = "capterm-coordinator";
const MAX_CONFIG_BYTES: usize = 1024 * 1024;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Version {
    V1,
    V2,
}

impl Version {
    pub(super) fn parse(report: &str) -> Option<Self> {
        report.split_whitespace().find_map(|word| {
            let version = word.trim_start_matches('v');
            match version.split_once('.')?.0 {
                "1" => Some(Self::V1),
                "2" => Some(Self::V2),
                _ => None,
            }
        })
    }
}

pub(super) async fn apply(
    version: Version,
    command: &mut Command,
    workspace: &Path,
    environment: &ConfigEnvironment<'_>,
    prompt: &str,
    model: Option<&str>,
) -> Result<()> {
    let mut configuration = isolated_config(version);
    copy_provider_defaults(version, command, &mut configuration, environment, model).await?;
    let config_dir = workspace.join("opencode-config");
    fs::create_dir_all(&config_dir).await?;
    let config = config_dir.join("opencode.json");
    fs::write(&config, configuration.to_string()).await?;
    let attachment = workspace.join("prompt.txt");
    fs::write(&attachment, prompt).await?;

    for variable in [
        "OPENCODE_CONFIG_CONTENT",
        "OPENCODE_TUI_CONFIG",
        "OPENCODE_CLI_CONFIG",
        "OPENCODE_CLI_CONFIG_CONTENT",
        "OPENCODE_PERMISSION",
    ] {
        command.env_remove(variable);
    }
    command
        .env("OPENCODE_CONFIG", &config)
        .env("OPENCODE_CONFIG_DIR", &config_dir)
        .env("XDG_CONFIG_HOME", workspace.join("xdg-config"))
        .env("XDG_CACHE_HOME", workspace.join("opencode-cache"))
        .env("XDG_STATE_HOME", workspace.join("opencode-state"))
        .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
        .env("OPENCODE_DISABLE_CLAUDE_CODE", "1")
        .env("OPENCODE_DISABLE_DEFAULT_PLUGINS", "1")
        .env("OPENCODE_DISABLE_EXTERNAL_SKILLS", "1")
        .env("OPENCODE_DISABLE_PROJECT_CONFIG", "1")
        .env("OPENCODE_PURE", "1");
    match version {
        Version::V1 => {
            // V1 keeps provider credentials in auth.json, apart from the session database.
            command
                .env("OPENCODE_DB", ":memory:")
                .env("OPENCODE_PERMISSION", r#"{"*":"deny"}"#);
        }
        Version::V2 => {
            // V2 stores credentials in its user database. A private server keeps the tool policy local to this run.
            command.arg("--standalone");
        }
    }
    command
        .args(["--agent", AGENT, "--file"])
        .arg(attachment)
        .args(["--", "Respond to the request in the attached prompt."]);
    Ok(())
}

fn isolated_config(version: Version) -> Value {
    let description = "Prompt-only CapTerm coordinator";
    match version {
        Version::V1 => json!({
            "autoupdate": false,
            "snapshot": false,
            "permission": {"*":"deny"},
            "agent": { (AGENT): {"mode":"primary", "description":description, "permission":{"*":"deny"}}}
        }),
        Version::V2 => json!({
            "update": "disable",
            "snapshots": false,
            "permissions": [{"action":"*", "resource":"*", "effect":"deny"}],
            "agents": { (AGENT): {"mode":"primary", "description":description, "permissions":[{"action":"*", "resource":"*", "effect":"deny"}]}},
            "policies": [
                {"action":"tool.use", "resource":"*", "effect":"deny"},
                {"action":"plugin.use", "resource":"*", "effect":"deny"},
                {"action":"mcp.use", "resource":"*", "effect":"deny"},
                {"action":"skill.use", "resource":"*", "effect":"deny"},
                {"action":"websearch.use", "resource":"*", "effect":"deny"}
            ]
        }),
    }
}

async fn copy_provider_defaults(
    version: Version,
    command: &mut Command,
    isolated: &mut Value,
    environment: &ConfigEnvironment<'_>,
    selected_model: Option<&str>,
) -> Result<()> {
    let config_home = match environment.var("XDG_CONFIG_HOME").await? {
        Some(home) => environment.access(home)?,
        None => environment.home().await?.join(".config"),
    };
    let mut directories = vec![config_home.join("opencode")];
    if let Some(directory) = environment.var("OPENCODE_CONFIG_DIR").await? {
        directories.push(environment.access(directory)?);
    }
    let mut defaults = Map::new();
    for directory in directories {
        for name in ["opencode.json", "opencode.jsonc"] {
            if let Some(config) = read_config(&directory.join(name)).await? {
                merge_defaults(&mut defaults, config);
            }
        }
    }
    if let Some(path) = environment.var("OPENCODE_CONFIG").await?
        && let Some(config) = read_config(&environment.access(path)?).await?
    {
        merge_defaults(&mut defaults, config);
    }
    if let Some(config) = environment
        .var("OPENCODE_CONFIG_CONTENT")
        .await?
        .and_then(|v| v.into_string().ok())
        && !config.trim().is_empty()
    {
        ensure!(config.len() <= MAX_CONFIG_BYTES, "本机 OpenCode 配置过长");
        merge_defaults(&mut defaults, parse_config(config.as_bytes().to_vec())?);
    }

    let model = selected_model
        .map(|value| Value::String(value.to_owned()))
        .or_else(|| defaults.remove("model"));
    let Some(model) = model else {
        return Ok(());
    };
    let model_name = model.as_str().context("本机 OpenCode 默认模型无效")?;
    let model_from_env = if let Some(name) = model_name
        .strip_prefix("{env:")
        .and_then(|name| name.strip_suffix('}'))
    {
        Some(
            environment
                .var(name)
                .await?
                .and_then(|v| v.into_string().ok())
                .context("缺少本机 OpenCode 默认模型的环境变量")?,
        )
    } else {
        None
    };
    let model_name = model_from_env.as_deref().unwrap_or(model_name);
    let provider = model_name.split_once('/').map(|(provider, _)| provider);
    copy_model_provider(version, command, isolated, &defaults, provider)?;
    isolated["model"] = model;
    Ok(())
}

fn copy_model_provider(
    version: Version,
    command: &mut Command,
    isolated: &mut Value,
    defaults: &Map<String, Value>,
    provider: Option<&str>,
) -> Result<()> {
    let mut secret_index = 0;
    for field in ["provider", "providers"] {
        if let Some(provider) = provider
            && let Some(record) = defaults.get(field).and_then(|config| config.get(provider))
        {
            validate_adapter(version, record)?;
            let mut record = record.clone();
            protect_credentials(command, &mut record, &mut secret_index, false);
            isolated[field] = json!({ (provider): record });
        }
    }
    Ok(())
}

fn protect_credentials(command: &mut Command, value: &mut Value, index: &mut usize, secret: bool) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                let secret = secret
                    || matches!(
                        key.to_ascii_lowercase().as_str(),
                        "apikey"
                            | "api_key"
                            | "token"
                            | "password"
                            | "authorization"
                            | "accesskeyid"
                            | "secretaccesskey"
                            | "headers"
                    );
                protect_credentials(command, value, index, secret);
            }
        }
        Value::Array(items) => {
            for item in items {
                protect_credentials(command, item, index, secret);
            }
        }
        Value::String(value) if secret && !value.contains("{env:") && !value.contains("{file:") => {
            let variable = format!("CAPTERM_OPENCODE_PROVIDER_CREDENTIAL_{index}");
            *index += 1;
            command.env(&variable, value.as_str());
            *value = format!("{{env:{variable}}}");
        }
        _ => {}
    }
}

fn merge_defaults(defaults: &mut Map<String, Value>, config: Value) {
    if let Some(model) = config.get("model") {
        defaults.insert("model".into(), model.clone());
    }
    for key in ["provider", "providers"] {
        if let Some(config) = config.get(key).and_then(Value::as_object) {
            let existing = defaults
                .entry(key)
                .or_insert_with(|| Value::Object(Map::new()));
            existing
                .as_object_mut()
                .expect("provider configuration is a map")
                .extend(config.clone());
        }
    }
}

fn validate_adapter(version: Version, provider: &Value) -> Result<()> {
    for key in ["npm", "package"] {
        if let Some(adapter) = provider.get(key) {
            let adapter = adapter.as_str().context("本机 OpenCode 提供方适配器无效")?;
            let supported = adapter.starts_with("@ai-sdk/")
                || (version == Version::V2 && adapter.starts_with("@opencode/ai/providers/"));
            ensure!(supported, "本机调度暂不支持此 OpenCode 自定义提供方适配器");
        }
    }
    Ok(())
}

async fn read_config(path: &Path) -> Result<Option<Value>> {
    let file = match fs::File::open(path).await {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("无法打开本机 OpenCode 配置"),
    };
    parse_config(
        read_limited(file, MAX_CONFIG_BYTES)
            .await
            .context("本机 OpenCode 配置过长")?,
    )
    .map(Some)
}

fn parse_config(mut bytes: Vec<u8>) -> Result<Value> {
    if bytes.starts_with(b"\xef\xbb\xbf") {
        bytes.drain(..3);
    }
    // JSONC allows comments and trailing commas. Preserve strings verbatim, including escaped quotes and URLs.
    let mut index = 0;
    let mut trailing = None;
    while index < bytes.len() {
        let current = bytes[index];
        if current == b'"' {
            trailing = None;
            index += 1;
            while index < bytes.len() {
                let current = bytes[index];
                index += if current == b'\\' { 2 } else { 1 };
                if current == b'"' {
                    break;
                }
            }
            continue;
        }
        if bytes[index..].starts_with(b"//") {
            let end = bytes[index..]
                .iter()
                .position(|byte| matches!(*byte, b'\r' | b'\n'))
                .map_or(bytes.len(), |offset| index + offset);
            bytes[index..end].fill(b' ');
            index = end;
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            let end = bytes[index + 2..]
                .windows(2)
                .position(|pair| pair == b"*/")
                .map(|offset| index + offset + 4)
                .context("本机 OpenCode 配置注释未闭合")?;
            bytes[index..end].fill(b' ');
            index = end;
            continue;
        }
        match current {
            b',' => trailing = Some(index),
            b']' | b'}' => {
                if let Some(comma) = trailing.take() {
                    bytes[comma] = b' ';
                }
            }
            character if character.is_ascii_whitespace() => {}
            _ => trailing = None,
        }
        index += 1;
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("本机 OpenCode 配置的 JSONC 格式无效"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_defaults_keep_model_but_exclude_user_tools() -> Result<()> {
        let defaults = parse_config(
            br#"{
            // Configured local fallback model.
            "model": "lab/dev",
            "provider": { "lab": { "options": { "baseURL": "http://example.test/v1" } } },
            "mcp": { "unsafe": { "command": ["test"] } },
        }"#
            .to_vec(),
        )?;
        let mut mapped = Map::new();
        merge_defaults(&mut mapped, defaults);
        assert_eq!(mapped["model"], "lab/dev");
        assert_eq!(
            mapped["provider"]["lab"]["options"]["baseURL"],
            "http://example.test/v1"
        );
        assert!(!mapped.contains_key("mcp"));
        assert_eq!(Version::parse("opencode v2.0.12"), Some(Version::V2));
        assert_eq!(Version::parse("1.1.19"), Some(Version::V1));
        Ok(())
    }

    #[test]
    fn selected_provider_is_copied_and_credentials_are_protected() -> Result<()> {
        let mut defaults = Map::new();
        merge_defaults(
            &mut defaults,
            json!({
                "model": "default/model",
                "provider": {
                    "default": {"options": {"baseURL": "https://default.test"}},
                    "selected": {"options": {"baseURL": "https://selected.test", "apiKey": "secret-value"}}
                }
            }),
        );
        let mut isolated = isolated_config(Version::V1);
        let mut command = Command::new("opencode");
        copy_model_provider(
            Version::V1,
            &mut command,
            &mut isolated,
            &defaults,
            Some("selected"),
        )?;
        assert!(isolated["provider"].get("default").is_none());
        assert_eq!(
            isolated["provider"]["selected"]["options"]["baseURL"],
            "https://selected.test"
        );
        assert_eq!(
            isolated["provider"]["selected"]["options"]["apiKey"],
            "{env:CAPTERM_OPENCODE_PROVIDER_CREDENTIAL_0}"
        );
        assert!(!isolated.to_string().contains("secret-value"));
        Ok(())
    }
}
