use std::{
    collections::{BTreeSet, HashSet},
    env,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use tokio::process::Command;
use toml::{Table, Value};

use super::{ConfigEnvironment, environment::ConfigPath};

const MAX_CONFIG_BYTES: usize = 1024 * 1024;

pub(super) struct Settings {
    pub(super) ssh_home: Option<String>,
    config: Table,
    profile: Option<Table>,
    guest_variables: Option<HashSet<String>>,
}

pub(super) struct ModelSettings {
    pub(super) schema_supported: bool,
    pub(super) retry_account_default: bool,
}

impl Settings {
    pub(super) fn native_identity(&self) -> impl serde::Serialize + '_ {
        (&self.config, &self.profile)
    }

    pub(super) fn native_profile(&self) -> Option<&str> {
        self.config.get("profile").and_then(Value::as_str)
    }

    pub(super) fn guest_account_verifiable(&self) -> bool {
        let setting = |key| {
            self.profile
                .as_ref()
                .and_then(|profile| profile.get(key))
                .or_else(|| self.config.get(key))
                .and_then(Value::as_str)
        };
        if setting("cli_auth_credentials_store") == Some("keyring") {
            return false;
        }
        let provider = setting("model_provider").unwrap_or("openai");
        !std::iter::once(&self.config)
            .chain(self.profile.iter())
            .any(|table| {
                table
                    .get("model_providers")
                    .and_then(|providers| providers.get(provider))
                    .is_some_and(|provider| {
                        provider.get("auth").is_some() || provider.get("gateway_oauth").is_some()
                    })
            })
    }

    pub(super) fn native_guest_variables(&self) -> BTreeSet<&str> {
        let mut names = BTreeSet::from([
            "CODEX_ACCESS_TOKEN",
            "CODEX_API_KEY",
            "OPENAI_API_KEY",
            "OPENAI_BASE_URL",
            "OPENAI_ORGANIZATION",
            "OPENAI_PROJECT_ID",
            "PATH",
        ]);
        for table in std::iter::once(&self.config).chain(self.profile.iter()) {
            if let Some(providers) = table.get("model_providers").and_then(Value::as_table) {
                for provider in providers.values() {
                    if let Some(key) = provider.get("env_key").and_then(Value::as_str) {
                        names.insert(key);
                    }
                    if let Some(headers) =
                        provider.get("env_http_headers").and_then(Value::as_table)
                    {
                        names.extend(headers.values().filter_map(Value::as_str));
                    }
                }
            }
        }
        names.retain(|name| {
            !name.is_empty()
                && !name.as_bytes()[0].is_ascii_digit()
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        });
        names
    }

    pub(super) fn model_identity(&self) -> impl serde::Serialize + '_ {
        let value = |key: &str| {
            self.profile
                .as_ref()
                .and_then(|p| p.get(key))
                .or_else(|| self.config.get(key))
        };
        let provider = value("model_provider")
            .and_then(Value::as_str)
            .unwrap_or("openai");
        let endpoint = |t: &Table| {
            t.get("model_providers")?
                .get(provider)?
                .get("base_url")
                .cloned()
        };
        (
            value("model"),
            provider,
            value("model_context_window"),
            value("openai_base_url"),
            value("chatgpt_base_url"),
            self.profile
                .as_ref()
                .and_then(endpoint)
                .or_else(|| endpoint(&self.config)),
        )
    }

    pub(super) fn apply(
        &self,
        command: &mut Command,
        account_default: bool,
    ) -> Result<ModelSettings> {
        apply_provider(
            command,
            &self.config,
            self.profile.as_ref(),
            account_default,
            self.guest_variables.as_ref(),
        )
    }
}

pub(super) async fn load(environment: &ConfigEnvironment<'_>) -> Result<Settings> {
    let home = match environment
        .var("CODEX_HOME")
        .await?
        .filter(|home| !home.is_empty())
    {
        Some(path) => environment.access(path)?,
        None => environment.home().await?.join(".codex"),
    };
    let config = read_config(environment, &home.join("config.toml"))
        .await?
        .unwrap_or_default();
    let profile = match config.get("profile").and_then(Value::as_str) {
        Some(name) => {
            ensure!(
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte)),
                "本机 Codex 配置的 profile 名称无效"
            );
            let profile = read_config(environment, &home.join(&format!("{name}.config.toml")))
                .await?
                .or_else(|| config.get("profiles")?.get(name)?.as_table().cloned())
                .context("找不到本机 Codex 配置指定的 profile")?;
            Some(profile)
        }
        None => None,
    };
    let guest_variables = if environment.guest.is_some() || environment.remote.is_some() {
        let mut names = HashSet::from(["OPENAI_BASE_URL"]);
        for table in std::iter::once(&config).chain(profile.iter()) {
            if let Some(providers) = table.get("model_providers").and_then(Value::as_table) {
                for provider in providers.values() {
                    if let Some(headers) =
                        provider.get("env_http_headers").and_then(Value::as_table)
                    {
                        names.extend(headers.values().filter_map(Value::as_str));
                    }
                }
            }
        }
        let script = names
            .into_iter()
            .filter(|n| {
                !n.is_empty()
                    && !n.as_bytes()[0].is_ascii_digit()
                    && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            })
            .map(|n| format!("if test \"${{{n}+x}}\" = x; then echo {n}; fi"))
            .collect::<Vec<_>>()
            .join("\n");
        Some(
            std::str::from_utf8(&environment.login_query(&script, 65536).await?)?
                .lines()
                .map(str::to_owned)
                .collect(),
        )
    } else {
        None
    };
    Ok(Settings {
        ssh_home: match home {
            ConfigPath::Remote(path) => Some(path),
            ConfigPath::Native(_) => None,
        },
        config,
        profile,
        guest_variables,
    })
}

async fn read_config(
    environment: &ConfigEnvironment<'_>,
    path: &ConfigPath,
) -> Result<Option<Table>> {
    let Some(bytes) = environment
        .read_config(path, MAX_CONFIG_BYTES)
        .await
        .context("无法读取 Codex 配置")?
    else {
        return Ok(None);
    };
    let config = std::str::from_utf8(&bytes).context("本机 Codex 配置不是 UTF-8")?;
    // TOML errors include source text, which can contain provider credentials.
    let table = config
        .parse()
        .map_err(|_| anyhow::anyhow!("本机 Codex 配置的 TOML 格式无效"))?;
    Ok(Some(table))
}

fn apply_provider(
    command: &mut Command,
    config: &Table,
    profile: Option<&Table>,
    account_default: bool,
    guest_variables: Option<&HashSet<String>>,
) -> Result<ModelSettings> {
    let defined = |name: &str| {
        guest_variables.map_or_else(|| env::var_os(name).is_some(), |vars| vars.contains(name))
    };
    let value = |key: &str| {
        profile
            .and_then(|profile| profile.get(key))
            .or_else(|| config.get(key))
    };
    let account_options = [
        "model_provider",
        "cli_auth_credentials_store",
        "service_tier",
    ];
    let model_options = [
        "model",
        "model_reasoning_effort",
        "model_verbosity",
        "model_context_window",
        "model_auto_compact_token_limit",
    ];
    let model_options = if account_default {
        &[][..]
    } else {
        &model_options[..]
    };
    for key in account_options
        .into_iter()
        .chain(model_options.iter().copied())
    {
        if let Some(value) = value(key) {
            command.args(["-c", &format!("{key}={value}")]);
        }
    }
    for key in ["openai_base_url", "chatgpt_base_url"] {
        if let Some(value) = value(key) {
            validate_url(value)?;
            command.args(["-c", &format!("{key}={value}")]);
        }
    }

    let provider = value("model_provider")
        .and_then(Value::as_str)
        .unwrap_or("openai");
    if matches!(provider, "openai" | "lmstudio" | "ollama") {
        let schema_supported = provider == "openai"
            && value("openai_base_url").is_none()
            && value("chatgpt_base_url").is_none()
            && !defined("OPENAI_BASE_URL");
        return Ok(ModelSettings {
            schema_supported,
            retry_account_default: schema_supported && !account_default && value("model").is_some(),
        });
    }
    let lookup = |table: &Table| {
        table
            .get("model_providers")?
            .get(provider)?
            .as_table()
            .cloned()
    };
    let mut record = lookup(config).unwrap_or_default();
    if let Some(overrides) = profile.and_then(lookup) {
        record.extend(overrides);
    }
    ensure!(!record.is_empty(), "找不到本机 Codex 选择的模型提供方配置");
    if let Some(url) = record.get("base_url") {
        validate_url(url)?;
    }
    if let Some(query) = record.get("query_params") {
        ensure!(
            query.as_table().is_some_and(|query| {
                query.iter().all(|(key, value)| {
                    key == "api-version"
                        && value.as_str().is_some_and(|version| {
                            version.len() < 35
                                && version
                                    .bytes()
                                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                        })
                })
            }),
            "本机调度暂不支持此 Codex 提供方 URL 查询参数"
        );
    }

    let mut provider_config = Table::new();
    for key in [
        "name",
        "base_url",
        "wire_api",
        "env_key",
        "requires_openai_auth",
        "query_params",
        "supports_websockets",
        "request_max_retries",
        "stream_max_retries",
        "stream_idle_timeout_ms",
    ] {
        if let Some(value) = record.remove(key) {
            provider_config.insert(key.into(), value);
        }
    }

    // The child's argv can be visible to other local processes. Reference the credentials through environment variables.
    if !provider_config.contains_key("env_key")
        && let Some(token) = record
            .get("experimental_bearer_token")
            .and_then(Value::as_str)
    {
        let name = "CAPTERM_CODEX_PROVIDER_BEARER";
        command.env(name, token);
        provider_config.insert("env_key".into(), Value::String(name.into()));
    }
    let mut headers = record
        .get("env_http_headers")
        .and_then(Value::as_table)
        .cloned()
        .unwrap_or_default();
    if let Some(static_headers) = record.get("http_headers").and_then(Value::as_table) {
        for (index, (header, value)) in static_headers.iter().enumerate() {
            if headers
                .get(header)
                .and_then(Value::as_str)
                .is_some_and(defined)
            {
                continue;
            }
            let value = value.as_str().context("本机 Codex 提供方请求头配置无效")?;
            let name = format!("CAPTERM_CODEX_PROVIDER_HEADER_{index}");
            command.env(&name, value);
            headers.insert(header.clone(), Value::String(name));
        }
    }
    if !headers.is_empty() {
        provider_config.insert("env_http_headers".into(), Value::Table(headers));
    }
    if let Some(auth) = record.remove("auth") {
        validate_credential_command(&auth, true)?;
        provider_config.insert("auth".into(), auth);
    }
    if let Some(gateway) = record.remove("gateway_oauth") {
        validate_gateway(&gateway)?;
        provider_config.insert("gateway_oauth".into(), gateway);
    }

    let mut providers = Table::new();
    providers.insert(provider.to_owned(), Value::Table(provider_config));
    command.args([
        "-c",
        &format!("model_providers={}", Value::Table(providers)),
    ]);
    Ok(ModelSettings {
        schema_supported: false,
        retry_account_default: false,
    })
}

fn validate_credential_command(config: &Value, bearer: bool) -> Result<()> {
    let config = config.as_table().context("本机 Codex 认证助手配置无效")?;
    let command = config
        .get("command")
        .and_then(Value::as_str)
        .context("本机 Codex 认证助手缺少可执行文件")?;
    ensure!(
        !command.trim().is_empty(),
        "本机 Codex 认证助手缺少可执行文件"
    );
    #[cfg(windows)]
    ensure!(
        !Path::new(command)
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|extension| ["cmd", "bat", "ps1"]
                .iter()
                .any(|script| extension.eq_ignore_ascii_case(script))),
        "本机 Codex 认证助手应使用原生可执行文件"
    );
    ensure!(
        config.iter().all(|(key, value)| match key.as_str() {
            "command" | "timeout_ms" => true,
            "cwd" | "refresh_interval_ms" => bearer,
            "args" => value.as_array().is_some_and(Vec::is_empty),
            _ => false,
        }),
        "本机调度无法安全传递 Codex 认证助手的参数。请改用环境变量认证或无参数的认证可执行文件。"
    );
    Ok(())
}

fn validate_gateway(value: &Value) -> Result<()> {
    let gateway = value.as_table().context("本机 Codex 网关 OAuth 配置无效")?;
    for (key, value) in gateway {
        match key.as_str() {
            "authorization_url" | "token_url" | "device_authorization_url" => validate_url(value)?,
            "client_id" | "resource" | "scopes" | "redirect_port" | "credentials_store" => {}
            "delivery" => ensure!(
                value.as_table().is_some_and(|delivery| delivery
                    .keys()
                    .all(|key| matches!(key.as_str(), "kind" | "name" | "scheme"))),
                "本机 Codex 网关 OAuth 的令牌传递配置无效"
            ),
            "credential_export" => validate_credential_command(value, false)?,
            _ => anyhow::bail!("本机调度无法安全传递此 Codex 网关 OAuth 配置字段"),
        }
    }
    Ok(())
}

fn validate_url(value: &Value) -> Result<()> {
    let url = reqwest::Url::parse(value.as_str().unwrap_or_default())
        .map_err(|_| anyhow::anyhow!("本机 Codex 提供方 URL 无效"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "本机 Codex 提供方 URL 应为无内嵌凭据或查询参数的 HTTP(S) 地址"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn coordinator_applies_codex_permissions_and_schema_to_start_and_resume() -> Result<()> {
        use super::super::{BotCli, COORDINATOR_SCHEMA, CommandSession, configure_command};

        let workspace = tempfile::tempdir()?;
        let environment = ConfigEnvironment {
            guest: None,
            remote: None,
            remote_workspace: None,
            workspace: workspace.path(),
        };
        let settings = Settings {
            ssh_home: None,
            config: Table::new(),
            profile: None,
            guest_variables: Some(HashSet::new()),
        };
        let thread = "019220a0-1111-7222-8333-123456789abc";
        for resume in [None, Some(thread)] {
            let mut command = Command::new("codex");
            configure_command(
                BotCli::Codex,
                None,
                Some((&settings, false)),
                &mut command,
                &environment,
                "",
                COORDINATOR_SCHEMA,
                None,
                false,
                &Default::default(),
                CommandSession {
                    resume_id: resume,
                    ..Default::default()
                },
            )
            .await?;
            let args = command.as_std().get_args().collect::<Vec<_>>();
            assert!(args.starts_with(&[
                "exec".as_ref(),
                "--sandbox".as_ref(),
                "read-only".as_ref()
            ]));
            assert_eq!(args.iter().any(|arg| *arg == "resume"), resume.is_some());
            for flag in ["--ignore-user-config", "--ignore-rules", "--json"] {
                assert!(args.iter().any(|arg| *arg == flag), "{flag}");
            }
            for setting in [
                "approval_policy=\"never\"",
                "web_search=\"disabled\"",
                "features.shell_tool=false",
                "features.unified_exec=false",
                "features.apps=false",
                "features.plugins=false",
                "features.hooks=false",
                "features.request_permissions_tool=false",
            ] {
                assert!(
                    args.windows(2)
                        .any(|pair| pair[0] == "-c" && pair[1] == setting),
                    "{setting}"
                );
            }
            let schema_path = args
                .windows(2)
                .find(|pair| pair[0] == "--output-schema")
                .context("missing --output-schema")?[1];
            assert_eq!(std::fs::read_to_string(schema_path)?, COORDINATOR_SCHEMA);
            std::fs::remove_file(schema_path)?;
        }
        Ok(())
    }

    #[test]
    fn exposes_only_credential_helpers_without_command_line_secrets() -> Result<()> {
        let command: Value = r#"{ command = "example-auth", timeout_ms = 5000 }"#.parse()?;
        validate_credential_command(&command, true)?;
        let arguments: Value =
            r#"{ command = "example-auth", args = ["credential-value"] }"#.parse()?;
        assert!(validate_credential_command(&arguments, true).is_err());
        let oauth: Value = r#"{ authorization_url = "https://auth.example/authorize", token_url = "https://auth.example/token", client_id = "public-client" }"#.parse()?;
        validate_gateway(&oauth)?;
        Ok(())
    }

    #[test]
    fn account_default_retry_drops_model_specific_overrides() -> Result<()> {
        let config: Table = r#"
            model = 'unavailable-model'
            model_provider = 'openai'
            model_reasoning_effort = 'xhigh'
            model_verbosity = 'high'
            cli_auth_credentials_store = 'keyring'
        "#
        .parse()?;
        let mut command = Command::new("codex");
        let model = apply_provider(&mut command, &config, None, true, None)?;
        assert!(!model.retry_account_default);
        let args = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>();
        assert!(args.iter().any(|arg| arg.starts_with("model_provider=")));
        assert!(
            args.iter()
                .any(|arg| arg.starts_with("cli_auth_credentials_store="))
        );
        assert!(!args.iter().any(|arg| arg.starts_with("model=")
            || arg.starts_with("model_reasoning_effort=")
            || arg.starts_with("model_verbosity=")));
        Ok(())
    }

    #[test]
    fn keeps_selected_provider_and_passes_secrets_through_environment() -> Result<()> {
        let config: Table = r#"
            model = 'primary'
            model_provider = 'lab'
            [model_providers.lab]
            name = 'Lab'
            base_url = 'http://127.0.0.1:8765/v1'
            wire_api = 'responses'
            experimental_bearer_token = 'fixture-bearer'
            [model_providers.lab.http_headers]
            Authorization = 'fixture-header'
            [mcp_servers.tools]
            command = 'should-not-load'
        "#
        .parse()?;
        let profile: Table = "model = 'profile-model'".parse()?;
        let mut command = Command::new("codex");
        let configured = apply_provider(&mut command, &config, Some(&profile), false, None)?;
        assert!(!configured.schema_supported && !configured.retry_account_default);
        let args = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>();
        assert!(args.iter().any(|arg| arg.contains("profile-model")));
        assert!(
            args.iter().any(|arg| arg.contains("model_providers")
                && arg.contains("CAPTERM_CODEX_PROVIDER_BEARER"))
        );
        assert!(
            !args
                .iter()
                .any(|arg| arg.contains("fixture-") || arg.contains("should-not-load"))
        );
        assert!(command.as_std().get_envs().any(|(key, value)| {
            key == "CAPTERM_CODEX_PROVIDER_BEARER"
                && value.is_some_and(|value| value == "fixture-bearer")
        }));
        Ok(())
    }
}
