use std::{collections::HashSet, env, path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use tokio::{fs, io::AsyncReadExt, sync::oneshot, time::timeout};

use crate::ssh::{Connection, TaskExit, TaskOutput};

use super::{
    BotCli, NativeInvocation, shell_path, shell_quote,
    worker::{capture_local, local_directory, native_command},
};

const DEADLINE: Duration = Duration::from_secs(22);
const MAX_OUTPUT: usize = 4 * 1024 * 1024;
const MAX_MODELS: usize = 512;
const CLAUDE_REQUEST: &[u8] = b"{\"type\":\"control_request\",\"request_id\":\"capterm-models\",\"request\":{\"subtype\":\"initialize\"}}\n";
const REMOTE_CODEX_CACHE: &str = r#"
test -z "${OPENAI_BASE_URL:-}" || exit 66
state=${CODEX_HOME:-$HOME/.codex}
if test -f "$state/config.toml"; then
    if grep -Eq '^[[:space:]]*(model_provider|profile|openai_base_url|chatgpt_base_url)[[:space:]]*=' "$state/config.toml"; then exit 66; fi
fi
test -f "$state/models_cache.json" || exit 66
exec cat -- "$state/models_cache.json"
"#;

const DSH_PLUGIN: &str = r#"
export const name = 'capterm-model-catalog';
export const inject = ['llm'];
export function apply(ctx) {
  const timer = setTimeout(async () => {
    try {
      const providers = ctx.llm.listProviders();
      const catalog = await Promise.allSettled(providers.map(async ({id}) =>
        (await ctx.llm.listModels(id)).map(model => [id, model.id])
      ));
      const models = catalog.flatMap(group => group.status === 'fulfilled' ? group.value : []);
      process.stdout.write(JSON.stringify({captermModelCatalog: models}) + '\n', () => process.exit(models.length ? 0 : 2));
    } catch {
      process.stdout.write('{"captermModelCatalog":[]}\n', () => process.exit(2));
    }
  }, 750);
  ctx.on('dispose', () => clearTimeout(timer));
}
"#;

pub(crate) struct ModelDiscovery {
    pub(crate) models: Vec<String>,
    pub(crate) source: String,
}

pub(crate) async fn discover_local(
    cli: BotCli,
    executable: &str,
    cwd: &str,
) -> Result<ModelDiscovery> {
    let directory = local_directory(cwd)?;
    let probe = Probe::for_cli(cli)?;
    let (_sender, mut cancel) = oneshot::channel();
    let mut command = native_command(cli, executable, &directory)?;
    if matches!(probe, Probe::Dsh) {
        let temporary = tempfile::tempdir().context("创建 DeepSeek Harness 模型探测目录")?;
        let patch = write_dsh_patch(temporary.path(), &directory).await?;
        command
            .arg("--patch")
            .arg(patch)
            .args(["--profile", "headless"]);
        let output = capture_local(command, &[], &mut cancel, DEADLINE, MAX_OUTPUT).await?;
        return parse_catalog(probe, output.exit, &output.stdout, &output.stderr);
    }
    command.args(probe.args());
    let mut output =
        capture_local(command, probe.input(), &mut cancel, DEADLINE, MAX_OUTPUT).await?;
    if let Some(probe) = retry_probe(probe, &output.exit, &output.stdout, &output.stderr) {
        if matches!(probe, Probe::CodexCache) {
            let stdout = read_local_codex_cache(&directory).await?;
            return parse_catalog(probe, TaskExit::Exited(0), &stdout, &[]);
        }
        let mut command = native_command(cli, executable, &directory)?;
        command.args(probe.args());
        output = capture_local(command, probe.input(), &mut cancel, DEADLINE, MAX_OUTPUT).await?;
        return parse_catalog(probe, output.exit, &output.stdout, &output.stderr);
    }
    parse_catalog(probe, output.exit, &output.stdout, &output.stderr)
}

pub(crate) async fn discover_remote(
    connection: &Connection,
    cli: BotCli,
    executable: &str,
    cwd: &str,
) -> Result<ModelDiscovery> {
    discover_linux(LinuxTarget::Ssh(connection), cli, executable, cwd).await
}

pub(crate) async fn discover_wsl(
    distro: &str,
    cli: BotCli,
    executable: &str,
    cwd: &str,
) -> Result<ModelDiscovery> {
    discover_linux(LinuxTarget::Wsl(distro), cli, executable, cwd).await
}

#[derive(Clone, Copy)]
enum LinuxTarget<'a> {
    Ssh(&'a Connection),
    Wsl(&'a str),
}

async fn discover_linux(
    target: LinuxTarget<'_>,
    cli: BotCli,
    executable: &str,
    cwd: &str,
) -> Result<ModelDiscovery> {
    let probe = Probe::for_cli(cli)?;
    let (exit, stdout, stderr) = remote_probe(target, cli, executable, cwd, probe).await?;
    if let Some(probe) = retry_probe(probe, &exit, &stdout, &stderr) {
        let (exit, stdout, stderr) = remote_probe(target, cli, executable, cwd, probe).await?;
        return parse_catalog(probe, exit, &stdout, &stderr);
    }
    parse_catalog(probe, exit, &stdout, &stderr)
}

#[derive(Clone, Copy)]
enum Probe {
    Codex,
    CodexCache,
    Claude,
    OpenCode,
    OpenCodeStandalone,
    Pi,
    Dsh,
}

impl Probe {
    fn for_cli(cli: BotCli) -> Result<Self> {
        Ok(match cli {
            BotCli::Codex => Self::Codex,
            BotCli::Claude => Self::Claude,
            BotCli::OpenCode => Self::OpenCodeStandalone,
            BotCli::Pi => Self::Pi,
            BotCli::Dsh => Self::Dsh,
            BotCli::Custom => bail!("自定义 CLI 没有约定的模型目录接口，需手工填写模型标识"),
        })
    }

    fn args(self) -> &'static [&'static str] {
        match self {
            Self::Codex => &["debug", "models"],
            Self::CodexCache => &[],
            Self::Claude => &[
                "--print",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--strict-mcp-config",
                "--no-chrome",
                "--no-session-persistence",
                "--safe-mode",
            ],
            Self::OpenCode => &["models"],
            Self::OpenCodeStandalone => &["models", "--standalone"],
            Self::Pi => &["--list-models"],
            Self::Dsh => &[],
        }
    }

    fn input(self) -> &'static [u8] {
        match self {
            Self::Claude => CLAUDE_REQUEST,
            _ => &[],
        }
    }

    fn source(self) -> &'static str {
        match self {
            Self::Codex => "Codex CLI · 当前提供方目录",
            Self::CodexCache => "Codex CLI · OpenAI 近期缓存目录",
            Self::Claude => "Claude Code · 当前账户的模型选项",
            Self::OpenCode | Self::OpenCodeStandalone => "OpenCode · 当前 CLI 的模型目录",
            Self::Pi => "Pi · 已配置提供方的模型目录",
            Self::Dsh => "DeepSeek Harness · headless 已注册提供方目录",
        }
    }
}

fn retry_probe(probe: Probe, exit: &TaskExit, stdout: &[u8], stderr: &[u8]) -> Option<Probe> {
    let unsupported = *exit != TaskExit::Exited(0)
        && (cli_option_unavailable(stderr) || cli_option_unavailable(stdout));
    match probe {
        Probe::Codex if unsupported => Some(Probe::CodexCache),
        Probe::OpenCodeStandalone if unsupported => Some(Probe::OpenCode),
        _ => None,
    }
}

fn cli_option_unavailable(output: &[u8]) -> bool {
    let output = String::from_utf8_lossy(output).to_ascii_lowercase();
    output.contains("unrecognized subcommand")
        || output.contains("unexpected argument")
        || output.contains("unknown argument")
        || output.contains("unknown command")
        || output.contains("unknown option")
}

async fn remote_probe(
    target: LinuxTarget<'_>,
    cli: BotCli,
    executable: &str,
    cwd: &str,
    probe: Probe,
) -> Result<(TaskExit, Vec<u8>, Vec<u8>)> {
    let executable = checked_executable(cli, executable)?;
    super::validate_line(cwd, "远端工作目录", 4096)?;
    let command = match probe {
        Probe::Dsh => remote_dsh_command(executable, cwd),
        Probe::CodexCache => format!(
            "CDPATH= cd {} || exit $?; {REMOTE_CODEX_CACHE}",
            shell_path(cwd, true)
        ),
        _ => make_remote_invocation(executable, probe.args()).remote_command(cwd),
    };
    let connection = match target {
        LinuxTarget::Ssh(c) => c,
        LinuxTarget::Wsl(distro) => {
            let (_keep, mut cancel) = oneshot::channel();
            return super::wsl::capture(
                distro,
                &command,
                probe.input(),
                &mut cancel,
                DEADLINE,
                MAX_OUTPUT,
            )
            .await;
        }
    };
    let (cancel, cancellation) = oneshot::channel();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exceeded = false;
    let exit = {
        let run = connection.run_agent_task(&command, probe.input(), cancellation, |output| {
            let (buffer, chunk) = match output {
                TaskOutput::Stdout(chunk) => (&mut stdout, chunk),
                TaskOutput::Stderr(chunk) => (&mut stderr, chunk),
            };
            if buffer.len() + chunk.len() <= MAX_OUTPUT {
                buffer.extend_from_slice(&chunk);
            } else {
                exceeded = true;
            }
            std::future::ready(())
        });
        tokio::pin!(run);
        match timeout(DEADLINE, &mut run).await {
            Ok(result) => result?,
            Err(_) => {
                let _ = cancel.send(());
                let _ = timeout(Duration::from_secs(5), &mut run).await;
                bail!("等待远端 CLI 模型目录超时");
            }
        }
    };
    ensure!(!exceeded, "远端 CLI 模型目录输出过长");
    Ok((exit, stdout, stderr))
}

fn checked_executable(cli: BotCli, executable: &str) -> Result<&str> {
    let executable = executable.trim();
    let executable = if executable.is_empty() {
        cli.executable()
    } else {
        executable
    };
    super::validate_line(executable, "CLI 可执行文件", 4096)?;
    ensure!(
        !executable.starts_with('-'),
        "CLI 可执行文件不能以连字符开头"
    );
    Ok(executable)
}

fn make_remote_invocation(executable: &str, args: &[&str]) -> NativeInvocation {
    NativeInvocation {
        executable: executable.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        input: Vec::new(),
        dsh_model_patch: None,
        permission_env: None,
        custom_model: None,
        disable_python_bytecode: false,
    }
}

async fn write_dsh_patch(directory: &Path, cwd: &Path) -> Result<std::path::PathBuf> {
    let home = env::var_os("DSH_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".dsh")))
        .context("找不到本机 DeepSeek Harness 配置目录")?;
    let home = cwd.join(home);
    ensure!(
        home.join("profiles/headless/package.json").is_file(),
        "本机 DeepSeek Harness 尚未有 headless CLI 配置，无法读取当前提供方目录"
    );
    let plugin = directory.join("catalog.mjs");
    fs::write(&plugin, DSH_PLUGIN).await?;
    let url = reqwest::Url::from_file_path(plugin)
        .map_err(|_| anyhow::anyhow!("DeepSeek Harness 模型探测路径无效"))?;
    let path = directory.join("catalog.patch.yml");
    fs::write(&path, dsh_patch(url.as_str())).await?;
    Ok(path)
}

async fn read_local_codex_cache(cwd: &Path) -> Result<Vec<u8>> {
    ensure!(
        env::var_os("OPENAI_BASE_URL").is_none_or(|value| value.is_empty()),
        "旧版 Codex CLI 无法确认自定义提供方的模型，请手工填入模型标识"
    );
    let home = env::var_os("CODEX_HOME")
        .filter(|home| !home.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
        .context("找不到本机 Codex 配置目录")?;
    let home = cwd.join(home);
    let config_path = home.join("config.toml");
    if config_path.is_file() {
        let config = read_bounded(&config_path).await?;
        let config = std::str::from_utf8(&config).context("本机 Codex 配置不是 UTF-8")?;
        let config: toml::Table = config
            .parse()
            .map_err(|_| anyhow::anyhow!("本机 Codex 配置格式无效"))?;
        ensure!(
            config
                .get("model_provider")
                .is_none_or(|provider| provider.as_str() == Some("openai"))
                && ["profile", "openai_base_url", "chatgpt_base_url"]
                    .iter()
                    .all(|key| !config.contains_key(*key)),
            "旧版 Codex CLI 无法确认自定义提供方的模型，请手工填入模型标识"
        );
    }
    read_bounded(&home.join("models_cache.json"))
        .await
        .context("没有可用的 Codex CLI OpenAI 模型缓存")
}

async fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .await?
        .take(MAX_OUTPUT as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    ensure!(bytes.len() <= MAX_OUTPUT, "CLI 模型目录缓存过大");
    Ok(bytes)
}

fn codex_cache_is_fresh(catalog: &Value, now: chrono::DateTime<chrono::Utc>) -> bool {
    let fetched = catalog["fetched_at"]
        .as_str()
        .and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok());
    fetched.is_some_and(|fetched| {
        let age = now.signed_duration_since(fetched);
        age >= chrono::TimeDelta::minutes(-5) && age <= chrono::TimeDelta::hours(24)
    })
}

fn dsh_patch(plugin_url: &str) -> String {
    serde_json::json!([
        {"id":"headless-runner", "disabled":true},
        {"insert":[{"id":"capterm-model-catalog", "name":plugin_url, "inject":["llm"]}]}
    ])
    .to_string()
}

fn remote_dsh_command(executable: &str, cwd: &str) -> String {
    // mktemp's fixed template keeps the interpolated file URL inside the JSON string.
    let url = "CAPTERM_DSH_PLUGIN_FILE";
    let patch = dsh_patch(url);
    let (before, after) = patch.split_once(url).expect("fixed plugin URL placeholder");
    let plugin = shell_quote(DSH_PLUGIN);
    let before = shell_quote(before);
    let after = shell_quote(after);
    let directory = shell_path(cwd, true);
    let mut launch = String::new();
    if let Some((bin_dir, _)) = executable.rsplit_once('/')
        && !bin_dir.contains(':')
    {
        let bin_dir = shell_path(if bin_dir.is_empty() { "/" } else { bin_dir }, true);
        launch.push_str(&format!(
            "PATH={bin_dir}:\"${{PATH:-/usr/bin:/bin}}\" && export PATH && "
        ));
    }
    launch.push_str(&shell_path(executable, false));
    format!(
        "CDPATH= cd {directory} || exit $?; \
         test -f \"${{DSH_HOME:-$HOME/.dsh}}/profiles/headless/package.json\" || exit 65; \
         catalog=$(mktemp -d /tmp/capterm-dsh-models.XXXXXXXX) || exit $?; \
         trap 'rm -f -- \"$catalog/catalog.mjs\" \"$catalog/catalog.patch.yml\"; rmdir -- \"$catalog\"' 0; \
         printf '%s\\n' {plugin} > \"$catalog/catalog.mjs\" && \
         printf '%s%s%s\\n' {before} \"file://$catalog/catalog.mjs\" {after} > \"$catalog/catalog.patch.yml\" && \
         {launch} --patch \"$catalog/catalog.patch.yml\" --profile headless"
    )
}

fn parse_catalog(
    probe: Probe,
    exit: TaskExit,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<ModelDiscovery> {
    if exit != TaskExit::Exited(0) {
        if cli_option_unavailable(stderr) {
            bail!("当前 CLI 版本没有可用的模型目录命令");
        }
        if matches!(probe, Probe::Dsh) && exit == TaskExit::Exited(65) {
            bail!("远端 DeepSeek Harness 尚未有 headless CLI 配置，无法读取当前提供方目录");
        }
        if matches!(probe, Probe::CodexCache) && exit == TaskExit::Exited(66) {
            bail!("旧版 Codex CLI 没有可确认的 OpenAI 模型缓存，请手工填入模型标识");
        }
        bail!("{}暂不可用（{exit:?}）", probe.source());
    }
    let stdout = std::str::from_utf8(stdout).context("CLI 模型目录不是 UTF-8")?;
    let candidates = match probe {
        Probe::Codex => {
            codex_models(&serde_json::from_str(stdout).context("Codex CLI 模型目录格式无效")?)
        }
        Probe::CodexCache => {
            let catalog = serde_json::from_str(stdout).context("Codex CLI 缓存目录格式无效")?;
            ensure!(
                codex_cache_is_fresh(&catalog, chrono::Utc::now()),
                "Codex CLI 的 OpenAI 模型缓存已过期，请手工填入模型标识"
            );
            codex_models(&catalog)
        }
        Probe::Claude => claude_models(stdout)?,
        Probe::OpenCode | Probe::OpenCodeStandalone => {
            stdout.lines().filter_map(open_code_model).collect()
        }
        Probe::Pi => pi_models(stdout),
        Probe::Dsh => dsh_models(stdout)?,
    };
    let mut seen = HashSet::new();
    let mut models = candidates
        .into_iter()
        .filter(|model| valid_model(model) && seen.insert(model.clone()))
        .take(MAX_MODELS + 1)
        .collect::<Vec<_>>();
    ensure!(
        !models.is_empty(),
        "{}未返回可选模型，请手工填入模型标识",
        probe.source()
    );
    let source = if models.len() > MAX_MODELS {
        models.truncate(MAX_MODELS);
        format!("{} · 显示前 {MAX_MODELS} 个模型", probe.source())
    } else {
        probe.source().into()
    };
    Ok(ModelDiscovery { models, source })
}

fn ndjson_response(
    stdout: &str,
    predicate: impl Fn(&Value) -> bool,
) -> Result<serde_json::Map<String, Value>> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|value| predicate(value))
        .and_then(|value| match value {
            Value::Object(event) => Some(event),
            _ => None,
        })
        .context("CLI 未返回模型目录响应")
}

fn codex_models(response: &Value) -> Vec<String> {
    response
        .get("models")
        .or_else(|| response.get("data"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry["visibility"]
                .as_str()
                .is_none_or(|visibility| visibility == "list")
                && entry["hidden"].as_bool() != Some(true)
        })
        .filter_map(|entry| {
            entry["slug"]
                .as_str()
                .or_else(|| entry["model"].as_str())
                .or_else(|| entry["id"].as_str())
                .map(str::to_owned)
        })
        .collect()
}

fn claude_models(stdout: &str) -> Result<Vec<String>> {
    let response = ndjson_response(stdout, |value| {
        value["type"] == "control_response" && value["response"]["request_id"] == "capterm-models"
    })?;
    let response = response
        .get("response")
        .context("Claude Code 没有返回初始化结果")?;
    ensure!(
        response["subtype"] == "success",
        "Claude Code 无法初始化模型选择器"
    );
    Ok(response["response"]["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            entry["value"]
                .as_str()
                .filter(|model| *model != "default")
                .map(str::to_owned)
        })
        .collect())
}

fn open_code_model(line: &str) -> Option<String> {
    let model = line.trim();
    let (provider, name) = model.split_once('/')?;
    (valid_route(provider)
        && !name.is_empty()
        && model.bytes().all(|character| {
            character.is_ascii_alphanumeric() || b"-_.:/#@+[]".contains(&character)
        }))
    .then(|| model.to_owned())
}

fn pi_models(stdout: &str) -> Vec<String> {
    let mut rows = stdout.lines().skip_while(|line| {
        let mut columns = line.split_whitespace();
        columns.next() != Some("provider") || columns.next() != Some("model")
    });
    rows.next();
    rows.filter_map(|line| {
        let mut columns = line.split_whitespace();
        let provider = columns.next()?;
        let model = columns.next()?;
        (valid_route(provider) && valid_model(model)).then(|| format!("{provider}/{model}"))
    })
    .collect()
}

fn dsh_models(stdout: &str) -> Result<Vec<String>> {
    let response = ndjson_response(stdout, |value| value["captermModelCatalog"].is_array())?;
    Ok(response["captermModelCatalog"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let [provider, model] = item.as_array()?.as_slice() else {
                return None;
            };
            let provider = provider.as_str()?;
            let model = model.as_str()?;
            (valid_route(provider) && valid_model(model)).then(|| format!("{provider}/{model}"))
        })
        .collect())
}

fn valid_route(route: &str) -> bool {
    !route.is_empty()
        && route
            .bytes()
            .all(|character| character.is_ascii_alphanumeric() || b"-_.".contains(&character))
}

fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 256
        && !model.starts_with('-')
        && model
            .chars()
            .all(|character| !character.is_whitespace() && !character.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_native_catalogs_and_filters_hidden_rows() -> Result<()> {
        let codex = br#"{"models":[{"slug":"live","visibility":"list"},{"slug":"hidden","visibility":"hide"},{"slug":"live"}]}"#;
        assert_eq!(
            parse_catalog(Probe::Codex, TaskExit::Exited(0), codex, &[])?.models,
            ["live"]
        );
        let claude = br#"{"type":"control_response","response":{"request_id":"capterm-models","subtype":"success","response":{"models":[{"value":"default"},{"value":"claude-fixture[1m]"}]}}}"#;
        assert_eq!(
            parse_catalog(Probe::Claude, TaskExit::Exited(0), claude, &[])?.models,
            ["claude-fixture[1m]"]
        );
        let opencode = b"provider/open/fixture#variant\nwarning: logged out\n---\n";
        assert_eq!(
            parse_catalog(Probe::OpenCode, TaskExit::Exited(0), opencode, &[])?.models,
            ["provider/open/fixture#variant"]
        );
        let pi =
            b"using pi\nprovider model context max-out thinking images\nlab dev 1M 16K no no\n";
        assert_eq!(
            parse_catalog(Probe::Pi, TaskExit::Exited(0), pi, &[])?.models,
            ["lab/dev"]
        );
        let dsh = b"startup\n{\"captermModelCatalog\":[[\"example\",\"provider-model\"]]}\n";
        assert_eq!(
            parse_catalog(Probe::Dsh, TaskExit::Exited(0), dsh, &[])?.models,
            ["example/provider-model"]
        );
        assert!(parse_catalog(Probe::OpenCode, TaskExit::Exited(0), b"", &[]).is_err());
        Ok(())
    }

    #[test]
    fn ignores_stale_or_unverifiable_codex_caches() -> Result<()> {
        let now: chrono::DateTime<chrono::Utc> = "2026-12-06T08:30:00Z".parse()?;
        assert!(codex_cache_is_fresh(
            &serde_json::json!({"fetched_at":"2026-12-06T08:00:00Z"}),
            now
        ));
        assert!(!codex_cache_is_fresh(
            &serde_json::json!({"fetched_at":"2026-12-04T19:00:00Z"}),
            now
        ));
        assert!(!codex_cache_is_fresh(
            &serde_json::json!({"models":[{"slug":"unverifiable"}]}),
            now
        ));
        Ok(())
    }
}
