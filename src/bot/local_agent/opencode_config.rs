use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};
use tokio::{fs, process::Command};

use super::{ConfigEnvironment, environment::ConfigPath};

const AGENT: &str = "capterm-coordinator";
const WINDOW_FILE: &str = "opencode-window.json";
const USER_CONFIG_HOME: &str = "CAPTERM_OPENCODE_USER_CONFIG_HOME";

// Resolve the installed provider and its login on the execution host. OpenCode
// still uses CapTerm's private XDG configuration for everything else.
const V2_CANNBOT_PROVIDER: &str = r#"
import { readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

function readVk(path) {
  try {
    const { 'cannbot-vk': own, 'cannbot-cli': cli, cannbot: legacy } =
      JSON.parse(readFileSync(path, 'utf8'));
    for (const value of [
      own?.type === 'api' ? own.key : own?.type === 'oauth' ? own.refresh : null,
      cli?.type === 'oauth' ? cli.refresh : null,
      legacy?.type === 'api' ? legacy.key : null,
    ]) {
      if (typeof value === 'string' && value.trim()) return value.trim();
    }
  } catch { /* The provider can report a missing login or use its own fallback. */ }
}

export default {
  id: 'cannbot.provider.vk',
  async setup(ctx) {
    const home = homedir();
    const userConfig = process.env.CAPTERM_OPENCODE_USER_CONFIG_HOME || join(home, '.config');
    const root = join(userConfig, 'opencode');
    const { default: provider } = await import(pathToFileURL(join(root, 'plugins', 'cannbot-vk.js')).href);
    const previous = process.env.CANNBOT_VK;
    if (previous?.trim()) return provider.setup(ctx);

    const data = process.env.XDG_DATA_HOME || join(home, '.local', 'share');
    const vk = readVk(join(data, 'opencode', 'auth.json')) ?? readVk(join(root, 'auth.json'));
    if (!vk) return provider.setup(ctx);
    process.env.CANNBOT_VK = vk;
    try {
      return await provider.setup(ctx);
    } finally {
      if (previous === undefined) delete process.env.CANNBOT_VK;
      else process.env.CANNBOT_VK = previous;
    }
  },
};
"#;

// Only the isolated coordinator profile loads this observer. Correlate the
// resolved model with its native session, including when OpenCode picks a default.
const V2_OBSERVER: &str = r#"
import { writeFileSync } from 'node:fs';
function record(sample) {
  try {
    writeFileSync(process.env.CAPTERM_OPENCODE_WINDOW,
      JSON.stringify({type: 'capterm.model_window', ...sample}));
  } catch { /* Optional telemetry. */ }
}
export default {
  id: 'capterm-context',
  async setup(ctx) {
    const expected = process.env.CAPTERM_OPENCODE_RESUME_ID;
    const created = Number(process.env.CAPTERM_OPENCODE_RESUME_CREATED);
    let verified = false;
    async function verify(sessionID) {
      if (!expected || verified) return;
      const session = await ctx.session.get({sessionID});
      if (sessionID !== expected || Number(session.time.created) !== created) {
        throw new Error('CapTerm refused to send the prompt to a different OpenCode session');
      }
      verified = true;
    }
    await ctx.session.hook('context', async ({sessionID, agent, model}) => {
      if (agent !== 'capterm-coordinator') return;
      await verify(sessionID);
      const sample = {sessionID, providerID: model.providerID, modelID: model.id, verified};
      record(sample);
      try {
        const result = await ctx.model.list();
        const info = result.data.find(m => m.providerID === model.providerID && m.id === model.id);
        record({...sample, window: info?.limit?.context});
      } catch { /* The matching request's window remains unknown. */ }
    });
    await ctx.session.hook('compaction', async ({sessionID}) => {
      await verify(sessionID);
      record({sessionID, verified});
    });
    await ctx.session.hook('title', ({sessionID}) => verify(sessionID));
  }
};
"#;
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
    observe_context: bool,
    local_database: Option<&Path>,
    resume: Option<(&str, i64)>,
) -> Result<ModelSelection> {
    let mut configuration = isolated_config(version);
    let selection =
        copy_provider_defaults(version, command, &mut configuration, environment, model).await?;
    let config_dir = workspace.join("opencode-config");
    fs::create_dir_all(&config_dir).await?;
    if selection.cannbot_plugin {
        ensure!(
            allow_v2_plugin(
                &mut configuration,
                environment,
                &config_dir.join("capterm-cannbot-vk"),
                V2_CANNBOT_PROVIDER,
            )
            .await?,
            "OpenCode 提供方插件路径无效"
        );
    }
    if observe_context && version == Version::V2 {
        let directory = config_dir.join("capterm-context");
        if allow_v2_plugin(&mut configuration, environment, &directory, V2_OBSERVER).await? {
            command.env("CAPTERM_OPENCODE_WINDOW", workspace.join(WINDOW_FILE));
            if let Some((id, created)) = resume {
                command
                    .env("CAPTERM_OPENCODE_RESUME_ID", id)
                    .env("CAPTERM_OPENCODE_RESUME_CREATED", created.to_string());
            }
        } else {
            ensure!(resume.is_none(), "OpenCode 续聊校验插件路径无效");
        }
    }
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
        "OPENCODE_CONFIG_PROJECT_DISABLE",
        "CAPTERM_OPENCODE_RESUME_ID",
        "CAPTERM_OPENCODE_RESUME_CREATED",
    ] {
        if resume.is_none() || !variable.starts_with("CAPTERM_OPENCODE_RESUME_") {
            command.env_remove(variable);
        }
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
                .env(
                    "OPENCODE_DB",
                    local_database.unwrap_or_else(|| Path::new(":memory:")),
                )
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
        .args([
            "--",
            "Follow the attached prompt and return only the JSON object it specifies. \
             Apply any user-requested formatting to the content of the appropriate JSON field.",
        ]);
    Ok(selection)
}

async fn allow_v2_plugin(
    configuration: &mut Value,
    environment: &ConfigEnvironment<'_>,
    directory: &Path,
    entrypoint: &str,
) -> Result<bool> {
    let target = if let Some(remote) = &environment.remote_workspace {
        let relative = directory
            .strip_prefix(environment.workspace)?
            .to_str()
            .context("OpenCode 插件路径无效")?
            .replace('\\', "/");
        format!("{remote}/{relative}")
    } else if let Some(guest) = environment.guest {
        guest.guest_path(directory)?
    } else {
        directory.to_string_lossy().into_owned()
    };
    if target.contains(['*', '?']) {
        return Ok(false);
    }
    fs::create_dir_all(directory).await?;
    fs::write(directory.join("index.js"), entrypoint).await?;
    configuration["plugins"]
        .as_array_mut()
        .unwrap()
        .push(json!(target));
    configuration["policies"]
        .as_array_mut()
        .unwrap()
        .push(json!({"action":"plugin.use","resource":target,"effect":"allow"}));
    Ok(true)
}

#[derive(Default)]
pub(super) struct ModelSelection {
    pub(super) route: Option<String>,
    pub(super) window: Option<u64>,
    cannbot_plugin: bool,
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
            "plugins": [],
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
) -> Result<ModelSelection> {
    let user_config = environment.var("XDG_CONFIG_HOME").await?;
    let config_home = match &user_config {
        Some(home) => environment.access(home.clone())?,
        None => environment.home().await?.join(".config"),
    };
    let mut directories = vec![config_home.join("opencode")];
    if let Some(directory) = environment.var("OPENCODE_CONFIG_DIR").await? {
        directories.push(environment.access(directory)?);
    }
    let mut defaults = Map::new();
    for directory in directories {
        for name in ["opencode.json", "opencode.jsonc"] {
            if let Some(config) = read_config(environment, &directory.join(name)).await? {
                merge_defaults(&mut defaults, config);
            }
        }
    }
    if let Some(path) = environment.var("OPENCODE_CONFIG").await?
        && let Some(config) = read_config(environment, &environment.access(path)?).await?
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
        return Ok(ModelSelection::default());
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
    let cannbot_plugin = version == Version::V2
        && provider == Some("cannbot-vk")
        && isolated["providers"]["cannbot-vk"].is_null()
        && isolated["provider"]["cannbot-vk"].is_null();
    if cannbot_plugin {
        if let Some(home) = user_config {
            command.env(USER_CONFIG_HOME, home);
        } else {
            command.env_remove(USER_CONFIG_HOME);
        }
    }
    let window = configured_window(isolated, model_name, version);
    let route = model_name.split('#').next().map(str::to_owned);
    isolated["model"] = model;
    Ok(ModelSelection {
        route,
        window,
        cannbot_plugin,
    })
}

pub(super) async fn configuration_identity(
    version: Version,
    environment: &ConfigEnvironment<'_>,
    model: Option<&str>,
) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut command = Command::new("opencode");
    let mut isolated = isolated_config(version);
    let selection =
        copy_provider_defaults(version, &mut command, &mut isolated, environment, model).await?;
    let credentials: Vec<_> = command.as_std().get_envs().collect();
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&(
        isolated,
        selection.route,
        credentials,
    ))?)))
}

fn configured_window(config: &Value, route: &str, version: Version) -> Option<u64> {
    let (provider, model) = route.split_once('/')?;
    let model = model.split('#').next()?;
    let providers = match version {
        Version::V1 => "provider",
        Version::V2 => "providers",
    };
    config[providers][provider]["models"][model]["limit"]["context"]
        .as_u64()
        .filter(|&n| n > 0)
}

pub(super) async fn window_event(
    workspace: &Path,
    remote_stderr: Option<&[u8]>,
    session: &str,
) -> Option<Value> {
    if let Some(bytes) = remote_stderr {
        return reported_window(bytes, session);
    }
    let file = fs::File::open(workspace.join(WINDOW_FILE)).await.ok()?;
    let bytes = super::read_limited(file, 1024).await.ok()?;
    reported_window(&bytes, session)
}

fn reported_window(bytes: &[u8], session: &str) -> Option<Value> {
    bytes
        .rsplit(|&b| b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find(|e| e["type"] == "capterm.model_window" && e["sessionID"] == session)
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

async fn read_config(
    environment: &ConfigEnvironment<'_>,
    path: &ConfigPath,
) -> Result<Option<Value>> {
    environment
        .read_config(path, MAX_CONFIG_BYTES)
        .await
        .context("无法读取 OpenCode 配置")?
        .map(parse_config)
        .transpose()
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

    #[tokio::test]
    async fn provider_and_observer_are_allowed_without_enabling_other_resources() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let environment = ConfigEnvironment {
            guest: None,
            remote: None,
            remote_workspace: Some("/tmp/capterm-test".into()),
            workspace: scratch.path(),
        };
        let mut config = isolated_config(Version::V2);
        let policies = config["policies"].as_array().unwrap().clone();
        for (name, entrypoint) in [
            ("capterm-cannbot-vk", V2_CANNBOT_PROVIDER),
            ("capterm-context", V2_OBSERVER),
        ] {
            let directory = scratch.path().join("opencode-config").join(name);
            assert!(allow_v2_plugin(&mut config, &environment, &directory, entrypoint).await?);
            assert_eq!(
                fs::read_to_string(directory.join("index.js")).await?,
                entrypoint
            );
        }
        let plugins = config["plugins"].as_array().unwrap();
        assert_eq!(
            plugins,
            &[
                json!("/tmp/capterm-test/opencode-config/capterm-cannbot-vk"),
                json!("/tmp/capterm-test/opencode-config/capterm-context"),
            ]
        );
        let actual = config["policies"].as_array().unwrap();
        assert_eq!(&actual[..policies.len()], &policies);
        for (policy, plugin) in actual[policies.len()..].iter().zip(plugins) {
            assert_eq!(
                policy,
                &json!({"action":"plugin.use","resource":plugin,"effect":"allow"})
            );
        }
        assert_eq!(actual.len(), policies.len() + plugins.len());
        Ok(())
    }

    #[test]
    fn observer_matches_native_session_and_window() {
        let records = br#"other diagnostic
{"type":"capterm.model_window","sessionID":"ses_current","window":131072}
{"type":"capterm.model_window","sessionID":"ses_other","window":200000}
"#;
        assert_eq!(
            reported_window(records, "ses_current").unwrap()["window"],
            131072
        );
        assert_eq!(reported_window(records, "ses_missing"), None);
    }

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
