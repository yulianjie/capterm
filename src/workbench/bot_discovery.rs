use super::Workbench;
use crate::{
    bot::{BotCli, CoordinatorChoice, LOCAL_PROFILE, local_agent, models},
    folder_picker,
    ssh::Connection,
};
use anyhow::{Context as _, Result, anyhow};
use gpui_kit::*;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, oneshot};

pub(super) use crate::folder_picker::FolderListing;

#[derive(Clone)]
pub(super) struct Catalog {
    pub models: Arc<[String]>,
    pub source: String,
}

pub(super) enum Target {
    Local,
    Wsl(String),
    Ssh(Arc<Connection>),
}
pub(super) type TargetResult = std::result::Result<Target, String>;
type Waiter = oneshot::Sender<TargetResult>;

#[derive(PartialEq, Eq)]
struct CatalogKey {
    route: String,
    cwd: String,
    executable: String,
    cli: Option<BotCli>,
}

struct CachedCatalog {
    key: CatalogKey,
    available: Catalog,
    at: Instant,
    bytes: usize,
}

pub(super) struct DiscoveryState {
    waiting: HashMap<String, Vec<Waiter>>,
    cache: VecDeque<CachedCatalog>,
    slots: Arc<Semaphore>,
    requests: Arc<Semaphore>,
}

impl Default for DiscoveryState {
    fn default() -> Self {
        Self {
            waiting: HashMap::new(),
            cache: VecDeque::new(),
            slots: Arc::new(Semaphore::new(4)),
            requests: Arc::new(Semaphore::new(24)),
        }
    }
}

impl DiscoveryState {
    pub(super) fn release_catalogs(&mut self) {
        self.cache.clear();
    }

    fn remember(&mut self, key: CatalogKey, available: Catalog) {
        const BYTE_BUDGET: usize = 2 * 1024 * 1024;
        let bytes = available
            .models
            .iter()
            .map(|s| std::mem::size_of::<String>() + s.capacity())
            .sum::<usize>()
            + available.source.capacity();
        self.cache
            .retain(|item| item.key != key && item.at.elapsed() < Duration::from_secs(300));
        if bytes > BYTE_BUDGET {
            return;
        }
        while self.cache.len() >= 16
            || bytes + self.cache.iter().map(|i| i.bytes).sum::<usize>() > BYTE_BUDGET
        {
            self.cache.pop_front();
        }
        self.cache.push_back(CachedCatalog {
            key,
            available,
            bytes,
            at: Instant::now(),
        });
    }
}

impl Workbench {
    pub(super) fn target_for_lookup(
        &mut self,
        profile: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<TargetResult> {
        let (tx, rx) = oneshot::channel();
        if profile == LOCAL_PROFILE {
            let _ = tx.send(Ok(Target::Local));
        } else if let Some(distro) = crate::bot::wsl::distribution(profile) {
            let _ = tx.send(Ok(Target::Wsl(distro.to_owned())));
        } else if let Some(connection) = self.bot_tab(profile).and_then(|t| t.connection.clone()) {
            let _ = tx.send(Ok(Target::Ssh(connection)));
        } else if self.bot_profile(profile).is_none() {
            let _ = tx.send(Err("SSH 主机配置已不存在。".into()));
        } else {
            self.bot_discovery.waiting.retain(|_, waiting| {
                waiting.retain(|w| !w.is_closed());
                !waiting.is_empty()
            });
            let waiting = self
                .bot_discovery
                .waiting
                .entry(profile.to_owned())
                .or_default();
            let first = waiting.is_empty();
            waiting.push(tx);
            if first && !self.bot_connecting(profile) {
                self.connect_bot_host(profile, window, cx);
            }
        }
        rx
    }

    pub(super) fn wake_bot_discovery(&mut self) {
        let ready: Vec<_> = self
            .bot_discovery
            .waiting
            .keys()
            .filter_map(|profile| {
                Some((profile.clone(), self.bot_tab(profile)?.connection.clone()?))
            })
            .collect();
        for (profile, connection) in ready {
            for tx in self
                .bot_discovery
                .waiting
                .remove(&profile)
                .unwrap_or_default()
            {
                let _ = tx.send(Ok(Target::Ssh(connection.clone())));
            }
        }
    }

    pub(super) fn fail_bot_discovery(&mut self, profile: &str, reason: &str) {
        for tx in self
            .bot_discovery
            .waiting
            .remove(profile)
            .unwrap_or_default()
        {
            let _ = tx.send(Err(reason.to_owned()));
        }
    }

    pub(super) fn lookup<T, F>(
        &mut self,
        profile: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        operation: impl FnOnce(Target) -> F + Send + 'static,
        completed: impl FnOnce(&mut Self, Result<T>, &mut Window, &mut Context<Self>) + 'static,
    ) -> Option<tokio::task::AbortHandle>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let Ok(request) = self.bot_discovery.requests.clone().try_acquire_owned() else {
            completed(
                self,
                Err(anyhow!("正在处理其他目录或模型查询，请稍后刷新。")),
                window,
                cx,
            );
            return None;
        };
        let target = self.target_for_lookup(profile, window, cx);
        let slots = self.bot_discovery.slots.clone();
        let work = self.runtime.spawn(async move {
            let _request = request;
            let target = tokio::time::timeout(Duration::from_secs(90), target)
                .await
                .context("等待 SSH 连接超时")?
                .context("连接已关闭")?
                .map_err(anyhow::Error::msg)?;
            let _slot = slots.acquire_owned().await?;
            tokio::time::timeout(Duration::from_secs(75), operation(target))
                .await
                .context("查询超时")?
        });
        let abort = work.abort_handle();
        cx.spawn_in(window, async move |view, cx| {
            let result = work.await.context("查询中断").and_then(|r| r);
            let _ = view.update_in(cx, |view, window, cx| {
                completed(view, result, window, cx);
                window.refresh();
            });
        })
        .detach();
        Some(abort)
    }

    pub(super) fn browse_bot_folders(
        &mut self,
        profile: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        completed: impl FnOnce(Result<FolderListing>, &mut Window, &mut App) + 'static,
    ) {
        self.browse_bot_folders_page(profile, path, 0, window, cx, completed)
    }

    pub(super) fn browse_bot_folders_page(
        &mut self,
        profile: &str,
        path: &str,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
        completed: impl FnOnce(Result<FolderListing>, &mut Window, &mut App) + 'static,
    ) {
        let path = path.to_owned();
        self.lookup(
            profile,
            window,
            cx,
            move |target| async move {
                match target {
                    Target::Local => {
                        tokio::task::spawn_blocking(move || {
                            folder_picker::local_page(&path, offset)
                        })
                        .await?
                    }
                    Target::Ssh(connection) => connection.bot_folder_page(&path, offset).await,
                    Target::Wsl(distro) => {
                        crate::bot::wsl::folder_page(&distro, &path, offset).await
                    }
                }
            },
            move |_, result, window, cx| completed(result, window, cx),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn discover_bot_models(
        &mut self,
        profile: &str,
        cli: Option<BotCli>,
        executable: &str,
        cwd: &str,
        refresh: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        completed: impl FnOnce(Result<Catalog>, &mut Window, &mut App) + 'static,
    ) {
        let route = if crate::bot::on_device(profile) {
            profile.to_owned()
        } else if let Some(mut p) = self.bot_profile(profile).cloned() {
            self.settings.resolve_jump_references(&mut p);
            hex::encode(Sha256::digest(
                serde_json::to_vec(&p).expect("serialize SSH configuration"),
            ))
        } else {
            completed(Err(anyhow!("SSH 主机配置已不存在")), window, cx);
            return;
        };
        let key = CatalogKey {
            route,
            cwd: cwd.to_owned(),
            executable: executable.to_owned(),
            cli,
        };
        if !refresh
            && let Some(cached) = self
                .bot_discovery
                .cache
                .iter()
                .find(|item| item.key == key && item.at.elapsed() < Duration::from_secs(300))
        {
            let result = cached.available.clone();
            window.defer(cx, move |window, cx| {
                completed(Ok(result), window, cx);
                window.refresh();
            });
            return;
        }
        let cwd = cwd.to_owned();
        let executable = executable.to_owned();
        self.lookup(
            profile,
            window,
            cx,
            move |target| async move {
                let cli = match (cli, &target) {
                    (Some(cli), _) => cli,
                    (None, Target::Ssh(connection)) => {
                        local_agent::resolve_remote_coordinator_cli(connection, &executable, &cwd)
                            .await?
                    }
                    (None, target) => {
                        let distribution = if let Target::Wsl(distro) = target {
                            Some(distro.clone())
                        } else {
                            None
                        };
                        local_agent::resolve_coordinator_cli(&CoordinatorChoice {
                            cli: None,
                            distribution,
                            executable: executable.clone(),
                            bypass_permissions: false,
                        })
                        .await?
                    }
                };
                let found = match target {
                    Target::Local => models::discover_local(cli, &executable, &cwd).await?,
                    Target::Ssh(c) => models::discover_remote(&c, cli, &executable, &cwd).await?,
                    Target::Wsl(distro) => {
                        models::discover_wsl(&distro, cli, &executable, &cwd).await?
                    }
                };
                Ok(Catalog {
                    models: found.models.into(),
                    source: found.source,
                })
            },
            move |view, result, window, cx| {
                if view.bot_mode
                    && let Ok(catalog) = &result
                {
                    view.bot_discovery.remember(key, catalog.clone());
                }
                completed(result, window, cx);
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{BotCli, Catalog, CatalogKey, DiscoveryState};
    use std::sync::Arc;

    #[test]
    fn discovery_cache_limits_retained_catalog_bytes_and_entries() {
        let key = |i: usize| CatalogKey {
            route: "route".into(),
            cwd: format!("/work/{i}"),
            executable: String::new(),
            cli: Some(BotCli::Codex),
        };
        let catalog = |n| Catalog {
            models: Arc::from(["x".repeat(n)]),
            source: "test".into(),
        };
        let mut state = DiscoveryState::default();
        for i in 0..20 {
            state.remember(key(i), catalog(30));
        }
        assert_eq!(state.cache.len(), 16);
        for i in 20..23 {
            state.remember(key(i), catalog(900 * 1024));
        }
        assert_eq!(state.cache.len(), 2);
        state.remember(key(24), catalog(3 * 1024 * 1024));
        assert!(!state.cache.iter().any(|c| c.key == key(24)));
        state.release_catalogs();
        assert!(state.cache.is_empty());
    }
}
