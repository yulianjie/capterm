mod bot_chat;
mod bot_discovery;
mod bot_links;
mod bot_profiles;
mod bot_ui;
mod bots;
mod commands;
mod dialogs;
mod files;
mod markdown;
mod math;
mod monitor;
mod resource_bridge;
mod sender;
mod sessions;
mod startup;
mod titlebar;
mod trim;
mod ui;
mod vnc_viewer;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::io::Write;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::{Theme, TitleBar, WindowExt};
use gpui_kit::*;
use tokio::sync::{Semaphore, SemaphorePermit, mpsc, watch};
use tokio::task::AbortHandle;

use crate::config::{
    self, AuthMethod, ConnectionProfile, Protocol, Settings, StartupMode, ThemePreference,
};
use crate::local::{self, LocalShell};
use crate::ssh::{
    Connection, ConnectionPrompt, HopProgress, HopStage, HostKeySettings, Metrics,
    PasswordRejected, ShellCommand, ShellEvent,
};
use crate::telnet;
use crate::terminal::highlight::{BUNDLED, LinuxHighlights};
use crate::terminal::{ClipboardImage, TerminalCommand, TerminalSize, TerminalView};
use files::{FileEvent, FilePane};
use vnc_viewer::{ViewerEvent, VncViewer};

const DRAFT_HINT: &str = "输入命令，Enter 发送，↑ 调出历史";
const SENDER_HISTORY_LIMIT: usize = 200;
const SENDER_HISTORY_ENTRY_BYTES: usize = 16 * 1024;
const SHELL_OUTPUT_BUDGET_BYTES: usize = 8 * 1024 * 1024;
static SHELL_OUTPUT_BUDGET: Semaphore = Semaphore::const_new(SHELL_OUTPUT_BUDGET_BYTES);

pub fn open(cx: &mut App) {
    let (settings, load_error) = match Settings::load() {
        Ok(settings) => (settings, None),
        Err(error) => (
            Settings::default(),
            Some(format!("无法读取设置：{error:#}")),
        ),
    };
    ui::install_theme(cx);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        // The session runtime primarily waits on I/O. GPUI has its own workers.
        .worker_threads(std::thread::available_parallelism().map_or(2, |count| count.get().min(4)))
        .thread_name("capterm-session")
        .enable_all()
        .build()
        .expect("start session runtime");
    // On high-DPI Windows displays GPUI's DirectX buffers scale with the
    // window's physical area. Keep the initial size modest and fully resizable.
    let initial_size = if crate::platform::high_dpi_primary_display() {
        size(px(1200.), px(750.))
    } else {
        size(px(1440.), px(900.))
    };
    let window_bounds = Bounds::centered(None, initial_size, cx);
    let mut options = TitleBar::window_options();
    options.window_bounds = Some(WindowBounds::Windowed(window_bounds));
    options.window_min_size = Some(size(px(500.), px(460.)));
    if let Some(titlebar) = &mut options.titlebar {
        titlebar.title = Some("CapTerm".into());
    }
    gpui_kit::open_window(options, cx, |window, cx| {
        cx.new(|cx| Workbench::new(settings, load_error, runtime, window, cx))
    })
    .expect("open CapTerm workbench");
    cx.activate(true);
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Phase {
    Connecting,
    Connected,
    Disconnected,
    Failed,
}

impl Phase {
    fn label(self, local: bool) -> &'static str {
        match (self, local) {
            (Self::Connecting, true) => "正在启动",
            (Self::Connected, true) => "运行中",
            (Self::Disconnected, true) => "已退出",
            (Self::Failed, true) => "启动失败",
            (Self::Connecting, false) => "正在连接",
            (Self::Connected, false) => "已连接",
            (Self::Disconnected, false) => "未连接",
            (Self::Failed, false) => "连接失败",
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Drawer {
    Files,
    Sessions,
    Monitor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FilePanel {
    Unavailable,
    Closed,
    Docked,
    Drawer,
}

impl FilePanel {
    // The session only masks the user's choice. SSH keeps its panel even
    // while connecting or disconnected, before an SFTP handle exists.
    fn resolve(
        protocol: Option<Protocol>,
        compact: bool,
        docked: bool,
        drawer: Option<Drawer>,
    ) -> Self {
        if matches!(
            protocol,
            Some(Protocol::Telnet | Protocol::Vnc | Protocol::Rdp)
        ) {
            Self::Unavailable
        } else if compact && drawer == Some(Drawer::Files) {
            Self::Drawer
        } else if !compact && docked {
            Self::Docked
        } else {
            Self::Closed
        }
    }
}

#[derive(Clone, Default)]
enum SendTarget {
    #[default]
    Active,
    All,
    Selected(HashSet<u64>),
}

struct SessionNotice {
    bot: Option<(String, Option<String>)>,
    bot_wait: bool,
    tab: u64,
    label: String,
    message: String,
    time: chrono::DateTime<chrono::Local>,
    read: bool,
}

#[derive(Default)]
struct TerminalObservation {
    directory: u64,
    prompt: u64,
    notification: u64,
    fullscreen: bool,
    agent_running: bool,
}

struct ConnectionTest {
    profile: ConnectionProfile,
    started: Instant,
    hops: Vec<HopProgress>,
    form: Option<Rc<dialogs::FormStatus>>,
    _task: AbortHandle,
}

#[derive(Default)]
struct TerminalLink {
    size: Cell<TerminalSize>,
    commands: RefCell<Option<ShellInput>>,
}

enum ShellInput {
    Remote(mpsc::UnboundedSender<ShellCommand>),
    Local(std::sync::mpsc::Sender<ShellCommand>),
}

impl TerminalLink {
    fn send_input(&self, bytes: Vec<u8>) -> bool {
        self.send_command(ShellCommand::Input(bytes))
    }
    fn send_command(&self, command: ShellCommand) -> bool {
        match self.commands.borrow().as_ref() {
            Some(ShellInput::Remote(commands)) => commands.send(command).is_ok(),
            Some(ShellInput::Local(commands)) => commands.send(command).is_ok(),
            None => false,
        }
    }
    fn forward(&self, command: TerminalCommand) {
        let command = match command {
            TerminalCommand::Data(bytes) => ShellCommand::Input(bytes),
            TerminalCommand::Resize(size) => {
                self.size.set(size);
                ShellCommand::Resize {
                    columns: size.cols,
                    rows: size.rows,
                }
            }
        };
        self.send_command(command);
    }
}

#[derive(Clone)]
enum Session {
    Ssh(ConnectionProfile),
    Telnet(ConnectionProfile),
    Vnc(ConnectionProfile),
    Local(LocalShell),
}

enum TabContent {
    Terminal(TerminalTab),
    Vnc {
        viewer: Entity<VncViewer>,
        _subscription: Subscription,
    },
}

struct TerminalTab {
    terminal: Entity<TerminalView>,
    draft: Entity<TextareaState>,
    link: Rc<TerminalLink>,
    _draft_subscription: Subscription,
    _terminal_subscriptions: [Subscription; 2],
}

struct Tab {
    id: u64,
    operation_id: u64,
    session: Session,
    terminal_type: String,
    password_auth: bool,
    ssh_password_rejected: bool,
    phase: Phase,
    content: TabContent,
    line_numbers: bool,
    timestamps: bool,
    sender_override: Option<bool>,
    paste_mode: Option<bool>,
    completion_dismissed: bool,
    command_history: Rc<RefCell<VecDeque<String>>>,
    history_index: Option<usize>,
    history_draft: String,
    pending_notification: bool,
    observed_terminal: TerminalObservation,
    route: Vec<HopProgress>,
    connection: Option<Arc<Connection>>,
    operation: Option<tokio::task::JoinHandle<()>>,
    monitor: Option<AbortHandle>,
    monitor_state: monitor::MonitorState,
    sample: Option<Arc<Metrics>>,
    files: FilePane,
}

impl Tab {
    fn name(&self) -> &str {
        match &self.session {
            Session::Ssh(profile) | Session::Telnet(profile) | Session::Vnc(profile) => {
                &profile.name
            }
            Session::Local(shell) => shell.label(),
        }
    }

    fn ssh_profile(&self) -> Option<&ConnectionProfile> {
        match &self.session {
            Session::Ssh(profile) => Some(profile),
            _ => None,
        }
    }

    fn profile(&self) -> Option<&ConnectionProfile> {
        match &self.session {
            Session::Ssh(profile) | Session::Telnet(profile) | Session::Vnc(profile) => {
                Some(profile)
            }
            Session::Local(_) => None,
        }
    }

    fn can_reconnect(&self) -> bool {
        !self.is_local() && matches!(self.phase, Phase::Disconnected | Phase::Failed)
    }

    fn is_local(&self) -> bool {
        matches!(self.session, Session::Local(_))
    }

    fn shell(&self) -> Option<&TerminalTab> {
        match &self.content {
            TabContent::Terminal(shell) => Some(shell),
            TabContent::Vnc { .. } => None,
        }
    }

    fn terminal(&self) -> Option<&Entity<TerminalView>> {
        self.shell().map(|shell| &shell.terminal)
    }

    fn draft(&self) -> Option<&Entity<TextareaState>> {
        self.shell().map(|shell| &shell.draft)
    }

    fn vnc(&self) -> Option<&Entity<VncViewer>> {
        match &self.content {
            TabContent::Vnc { viewer, .. } => Some(viewer),
            TabContent::Terminal(_) => None,
        }
    }

    fn has_file_browser(&self) -> bool {
        self.phase == Phase::Connected && (self.is_local() || self.connection.is_some())
    }

    fn bind_shell(&mut self, commands: ShellInput) {
        let TabContent::Terminal(shell) = &self.content else {
            return;
        };
        self.phase = Phase::Connected;
        let size = shell.link.size.get();
        *shell.link.commands.borrow_mut() = Some(commands);
        shell.link.forward(TerminalCommand::Resize(size));
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        if let Some(shell) = self.shell() {
            shell.link.commands.borrow_mut().take();
        }
        if let Some(operation) = self.operation.take()
            && matches!(self.phase, Phase::Connecting | Phase::Connected)
        {
            operation.abort();
        }
        if let Some(monitor) = self.monitor.take() {
            monitor.abort();
        }
    }
}

enum Event {
    MainChat(bot_chat::ChatEvent),
    BotProfile(bot_profiles::ProfileEvent),
    Bot(bots::RunEvent),
    Trust(u64, ConnectionPrompt),
    Connected(u64, Arc<Connection>, mpsc::UnboundedSender<ShellCommand>),
    TelnetStarted(u64, mpsc::UnboundedSender<ShellCommand>),
    LocalStarted(
        u64,
        std::sync::mpsc::Sender<ShellCommand>,
        Result<Option<local::WslPaths>, String>,
    ),
    StartFailed(u64, String),
    PasswordRejected(u64, String),
    TestFinished(u64, Result<(), String>),
    Route(u64, HopProgress),
    ShellOutput(u64, Box<[u8]>, SemaphorePermit<'static>),
    ShellExited(u64, Option<u32>),
    ShellError(u64, String),
    Sample(u64, Metrics),
    File(u64, FileEvent),
    ResourceBridge(Vec<crate::bot::board::ResourceBridgeEvent>),
    RdpLaunched(String),
    DragFinished(String),
}

struct Workbench {
    bot_mode: bool,
    startup_choice: Option<StartupMode>,
    startup_error: Option<String>,
    bot_store: crate::bot::BotStore,
    bot_store_lock: Option<std::fs::File>,
    bot_unsaved: bool,
    bot_checkpoint: Option<Task<()>>,
    bot_saving: Option<Task<()>>,
    bot_save_again: bool,
    bot_refresh: Option<Task<()>>,
    resource_bridge_tick: Option<Task<()>>,
    bot_ui: bot_ui::BotWorkspaceUi,
    bot_problem: Option<String>,
    bot_runs: HashMap<String, bots::ActiveRun>,
    bot_workspace_revisions: bot_chat::WorkspaceRevisions,
    bot_takeovers: HashMap<String, bots::BotResume>,
    bot_handoffs: HashMap<String, u64>,
    main_turns: HashMap<bot_chat::TurnKey, bot_chat::LiveTurn>,
    bot_summaries: HashMap<String, bot_profiles::SummaryJob>,
    bot_discovery: bot_discovery::DiscoveryState,
    wsl_names: Vec<String>,
    wsl_scanning: bool,
    recent_ssh: VecDeque<ConnectionProfile>,
    settings: Settings,
    linux_highlights: Rc<LinuxHighlights>,
    load_error: Option<String>,
    events: async_channel::Sender<Event>,
    tabs: Vec<Tab>,
    active: Option<u64>,
    next_id: u64,
    filter: Entity<InputState>,
    empty_draft: Entity<TextareaState>,
    send_target: SendTarget,
    sender_histories: HashMap<String, Rc<RefCell<VecDeque<String>>>>,
    left_visible: bool,
    right_visible: bool,
    focus_mode: bool,
    vnc_fullscreen: Option<vnc_viewer::Fullscreen>,
    left_width: Pixels,
    right_width: Pixels,
    monitor_height: Pixels,
    collapsed_groups: HashSet<String>,
    drawer: Option<Drawer>,
    compact: bool,
    notice: String,
    notifications: VecDeque<SessionNotice>,
    notifications_open: bool,
    tests: HashMap<u64, ConnectionTest>,
    recent_tests: VecDeque<(String, Vec<HopProgress>)>,
    window_active: bool,
    trim: trim::Trimmer,
    monitored_operation: watch::Sender<Option<u64>>,
    monitor_interval: Arc<AtomicU64>,
    file_editors: Vec<files::FileEditor>,
    active_file_editor: Option<u64>,
    file_editor_to_activate: Option<u64>,
    bot_link_generation: u64,
    pending_local_link: Option<(u64, bot_links::FileLink)>,
    _pump: Task<()>,
    _subscriptions: Vec<Subscription>,
    runtime: tokio::runtime::Runtime,
}

impl Workbench {
    fn new(
        mut settings: Settings,
        load_error: Option<String>,
        runtime: tokio::runtime::Runtime,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (events, receiver) = async_channel::bounded(256);
        let pump = cx.spawn_in(window, async move |view, cx| {
            while let Ok(event) = receiver.recv().await {
                if view
                    .update_in(cx, |this, window, cx| this.apply_event(event, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        if settings.theme == ThemePreference::System {
            Theme::sync_system_appearance(Some(window), cx);
            settings.light = !Theme::global(cx).is_dark();
        }
        ui::apply_theme(&settings, cx);
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("搜索名称、主机或用户"));
        let filter_subscription = cx.subscribe(&filter, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            this.window_active = window.is_window_active();
            this.set_monitored_tab(this.active);
            this.trim_window_changed(window, cx);
        });
        let visibility = cx.observe_window_visibility(window, |this, _, window, cx| {
            this.trim_window_changed(window, cx);
        });
        let appearance = cx.observe_window_appearance(window, |this, window, cx| {
            if this.settings.theme == ThemePreference::System {
                Theme::sync_system_appearance(Some(window), cx);
                this.update_theme(!Theme::global(cx).is_dark(), cx);
            }
        });
        let keys = Self::install_shortcuts(window, cx);
        let monitor_interval = Arc::new(AtomicU64::new(settings.monitor_interval.clamp(1, 60)));
        let (linux_highlights, highlight_error) =
            match config::linux_highlights_path().and_then(|path| LinuxHighlights::load(&path)) {
                Ok(rules) => (rules, None),
                Err(error) => (
                    LinuxHighlights::bundled(),
                    Some(format!(
                        "无法读取 Linux 高亮规则，已使用内置规则：{error:#}"
                    )),
                ),
            };
        let mut this = Self {
            bot_mode: false,
            startup_choice: (settings.startup_mode.is_none() && load_error.is_none())
                .then_some(StartupMode::default()),
            startup_error: None,
            bot_store: Default::default(),
            bot_store_lock: None,
            bot_unsaved: false,
            bot_checkpoint: None,
            bot_saving: None,
            bot_save_again: false,
            bot_refresh: None,
            resource_bridge_tick: None,
            bot_ui: bot_ui::BotWorkspaceUi::new(window, cx),
            bot_problem: None,
            bot_runs: HashMap::new(),
            bot_workspace_revisions: Default::default(),
            bot_takeovers: HashMap::new(),
            bot_handoffs: HashMap::new(),
            main_turns: HashMap::new(),
            bot_summaries: HashMap::new(),
            bot_discovery: Default::default(),
            wsl_names: Vec::new(),
            wsl_scanning: false,
            recent_ssh: VecDeque::new(),
            notice: load_error.clone().or(highlight_error).unwrap_or_default(),
            left_width: px(settings.left_sidebar_width)
                .clamp(ui::MIN_LEFT_WIDTH, ui::MAX_LEFT_WIDTH),
            right_width: px(settings.right_sidebar_width)
                .clamp(ui::MIN_RIGHT_WIDTH, ui::MAX_RIGHT_WIDTH),
            settings,
            linux_highlights: Rc::new(linux_highlights),
            load_error,
            events,
            tabs: Vec::new(),
            active: None,
            next_id: 0,
            filter,
            empty_draft: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(1, 6)
                    .placeholder(DRAFT_HINT)
            }),
            send_target: SendTarget::default(),
            sender_histories: HashMap::new(),
            left_visible: true,
            right_visible: true,
            focus_mode: false,
            vnc_fullscreen: None,
            monitor_height: px(424.),
            collapsed_groups: HashSet::new(),
            drawer: None,
            compact: window.viewport_size().width < px(900.),
            notifications: VecDeque::new(),
            notifications_open: false,
            tests: HashMap::new(),
            recent_tests: VecDeque::new(),
            window_active: window.is_window_active(),
            trim: trim::Trimmer::new(window),
            monitored_operation: watch::Sender::new(None),
            monitor_interval,
            file_editors: Vec::new(),
            active_file_editor: None,
            file_editor_to_activate: None,
            bot_link_generation: 0,
            pending_local_link: None,
            _pump: pump,
            _subscriptions: vec![
                filter_subscription,
                activation,
                visibility,
                appearance,
                keys,
            ],
            runtime,
        };
        this.start_linked_config_sync(window, cx);
        this._subscriptions.push(cx.on_release(|view, _| {
            if view.bot_store_lock.is_some()
                && (view.bot_unsaved
                    || view.bot_saving.is_some()
                    || view.bot_checkpoint.is_some()
                    || !view.bot_runs.is_empty()
                    || !view.main_turns.is_empty())
                && let Err(error) = view.bot_store.save()
            {
                eprintln!("无法保存进行中的 Bot 任务：{error:#}");
            }
        }));
        if this.startup_choice.is_none() {
            this.open_startup_workspace(
                this.settings.startup_mode.unwrap_or(StartupMode::Terminal),
                window,
                cx,
            );
        }
        this.trim_schedule(cx);
        this
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.active.and_then(|id| self.tab(id))
    }

    fn file_panel(&self) -> FilePanel {
        FilePanel::resolve(
            self.active_tab()
                .and_then(Tab::profile)
                .map(|profile| profile.protocol),
            self.compact,
            self.left_visible,
            self.drawer,
        )
    }

    fn tab(&self, id: u64) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    fn tab_for_operation(&self, id: u64) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.operation_id == id)
    }

    fn tab_mut_for_operation(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.operation_id == id)
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn announce(&mut self, notice: impl Into<String>, cx: &mut Context<Self>) {
        self.notice = notice.into();
        cx.notify();
    }

    fn persist(&mut self, mut settings: Settings, cx: &mut Context<Self>) -> bool {
        settings.prune_session_icons();
        settings
            .sender_history
            .retain(|id, _| settings.profiles.iter().any(|profile| &profile.id == id));
        let result = match &self.load_error {
            Some(error) => Err(anyhow::anyhow!("{error}")),
            None => settings.save(),
        };
        match result {
            Ok(()) => {
                let numbers_changed = self.settings.show_line_numbers != settings.show_line_numbers;
                let timestamps_changed = self.settings.show_timestamps != settings.show_timestamps;
                let concurrency_changed =
                    self.settings.transfer_concurrency != settings.transfer_concurrency;
                let monitor_pause_changed = self.settings.monitor_pause_in_background
                    != settings.monitor_pause_in_background;
                let ui_font_size = settings.ui_font_size();
                let ui_font_size_changed = self.settings.ui_font_size() != ui_font_size;
                let markdown_images_changed =
                    self.settings.markdown_remote_images != settings.markdown_remote_images;
                self.settings = settings;
                if markdown_images_changed {
                    self.reload_markdown_images(cx);
                }
                if ui_font_size_changed {
                    Theme::update(cx, |theme| theme.font_size = px(ui_font_size));
                }
                self.monitor_interval.store(
                    self.settings.monitor_interval.clamp(1, 60),
                    Ordering::Relaxed,
                );
                if numbers_changed || timestamps_changed {
                    for tab in &mut self.tabs {
                        if numbers_changed {
                            tab.line_numbers = self.settings.show_line_numbers;
                        }
                        if timestamps_changed {
                            tab.timestamps = self.settings.show_timestamps;
                        }
                        if let Some(terminal) = tab.terminal() {
                            terminal.update(cx, |term, cx| {
                                term.set_gutters(tab.line_numbers, tab.timestamps, cx);
                            });
                        }
                    }
                }
                if concurrency_changed {
                    self.schedule_transfers(cx);
                }
                if monitor_pause_changed {
                    self.set_monitored_tab(self.active);
                }
                cx.notify();
                true
            }
            Err(error) => {
                self.announce(format!("无法保存设置：{error:#}"), cx);
                false
            }
        }
    }

    fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let theme = if self.settings.light {
            ThemePreference::Dark
        } else {
            ThemePreference::Light
        };
        self.set_theme_preference(theme, window, cx);
    }

    fn set_theme_preference(
        &mut self,
        theme: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut settings = self.settings.clone();
        settings.theme = theme;
        settings.light = match theme {
            ThemePreference::Legacy => settings.light,
            ThemePreference::Dark => false,
            ThemePreference::Light => true,
            ThemePreference::System => {
                !gpui_kit::component::ThemeMode::from(window.appearance()).is_dark()
            }
        };
        let light = settings.light;
        if self.persist(settings, cx) {
            self.update_theme(light, cx);
        }
    }

    fn update_theme(&mut self, light: bool, cx: &mut Context<Self>) {
        self.settings.light = light;
        ui::apply_theme(&self.settings, cx);
        for terminal in self.tabs.iter().filter_map(Tab::terminal) {
            terminal.update(cx, |terminal, cx| terminal.set_light(light, cx));
        }
        cx.notify();
    }

    fn apply_terminal_preferences(&mut self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            let Some(terminal) = tab.terminal() else {
                continue;
            };
            terminal.update(cx, |term, cx| {
                configure_terminal(
                    term,
                    &self.settings,
                    &self.linux_highlights,
                    &tab.session,
                    cx,
                );
            });
        }
        cx.notify();
    }

    fn edit_linux_highlights(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> anyhow::Result<_> {
            let path = config::linux_highlights_path()?;
            if !path.try_exists()? {
                let directory = path.parent().expect("Linux highlights settings directory");
                std::fs::create_dir_all(directory)?;
                let mut file = tempfile::NamedTempFile::new_in(directory)?;
                file.write_all(BUNDLED.as_bytes())?;
                if let Err(error) = file.persist_noclobber(&path)
                    && error.error.kind() != std::io::ErrorKind::AlreadyExists
                {
                    return Err(error.into());
                }
            }
            Ok(path)
        })();
        match result {
            Ok(path) => cx.open_with_system(&path),
            Err(error) => self.announce(format!("无法打开 Linux 高亮规则：{error:#}"), cx),
        }
    }

    fn reload_linux_highlights(&mut self, cx: &mut Context<Self>) {
        match config::linux_highlights_path().and_then(|path| LinuxHighlights::load(&path)) {
            Ok(rules) => {
                self.linux_highlights = Rc::new(rules);
                self.apply_terminal_preferences(cx);
                self.announce("已重载 Linux 高亮规则", cx);
            }
            Err(error) => self.announce(format!("Linux 高亮规则未更新：{error:#}"), cx),
        }
    }

    fn apply_font_preferences(&mut self, cx: &mut Context<Self>) {
        ui::apply_theme(&self.settings, cx);
        self.apply_terminal_preferences(cx);
    }

    fn select_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.bot_mode && self.active.is_some() {
            // Connecting a bot host must preserve the selected terminal/editor and its draft.
            cx.notify();
            return;
        }
        self.activate_tab(id, window, cx);
    }

    fn activate_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab(id) {
            let files_were_open = self.active.is_some() && self.file_panel() == FilePanel::Drawer;
            if self.active != Some(id) {
                self.release_active_vnc_input(cx);
            }
            if !self.bot_mode {
                self.focus_tab(tab, window, cx);
            }
            self.active = Some(id);
            self.active_file_editor = None;
            self.file_editor_to_activate = None;
            self.set_monitored_tab(Some(id));
            if let Some(tab) = self.tab_mut(id) {
                tab.pending_notification = false;
            }
            for note in self.notifications.iter_mut().filter(|note| note.tab == id) {
                note.read = true;
            }
            // Keep a compact file drawer across tabs that temporarily mask it.
            // Ordinary switches between file-capable tabs still dismiss it.
            if !self.compact
                || self.drawer != Some(Drawer::Files)
                || (files_were_open && self.file_panel() == FilePanel::Drawer)
            {
                self.drawer = None;
            }
            cx.notify();
        }
    }

    fn release_active_vnc_input(&self, cx: &mut Context<Self>) {
        if let Some(viewer) = self.active_tab().and_then(Tab::vnc) {
            viewer.update(cx, |viewer, cx| viewer.deactivate(cx));
        }
    }

    fn focus_tab(&self, tab: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        match &tab.content {
            TabContent::Vnc { viewer, .. } => {
                viewer.update(cx, |viewer, cx| viewer.focus(window, cx))
            }
            TabContent::Terminal(shell) => shell
                .terminal
                .update(cx, |terminal, cx| terminal.focus(window, cx)),
        }
    }

    fn set_monitored_tab(&self, id: Option<u64>) {
        let monitored = id
            .and_then(|id| self.tab(id))
            .filter(|tab| {
                !self.bot_mode
                    && (self.window_active || !self.settings.monitor_pause_in_background)
                    && tab.ssh_profile().is_some()
                    && !tab.monitor_state.paused
            })
            .map(|tab| tab.operation_id);
        self.monitored_operation.send_if_modified(|current| {
            if *current == monitored {
                return false;
            }
            *current = monitored;
            true
        });
    }

    fn close_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        self.cancel_file_transfers(id, cx);
        let mut tab = self.tabs.remove(index);
        self.release_bot_handoff(id);
        if let Some(connection) = tab.connection.take() {
            self.disconnect(connection);
        }
        drop(tab);
        if self.active == Some(id) {
            self.active = None;
            if let Some(tab) = self.tabs.get(index.min(self.tabs.len().saturating_sub(1))) {
                self.select_tab(tab.id, window, cx);
            } else {
                self.set_monitored_tab(None);
            }
        }
        cx.notify();
    }

    fn move_tab(&mut self, id: u64, target: u64, cx: &mut Context<Self>) {
        if reorder_tabs(&mut self.tabs, id, target, |tab| tab.id)
            || reorder_tabs(&mut self.file_editors, id, target, |editor| editor.id)
        {
            cx.notify();
        }
    }

    fn disconnect(&self, connection: Arc<Connection>) {
        self.runtime.spawn(async move {
            let _ = connection.disconnect().await;
        });
    }

    fn connect(
        &mut self,
        profile: ConnectionProfile,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.reusable_profile_tab(&profile, false) {
            self.select_tab(id, window, cx);
        } else {
            self.connect_new(profile, password, window, cx);
        }
    }

    fn open_saved_session(
        &mut self,
        profile: ConnectionProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.settings.open_saved_session_in_new_tab
            && let Some(id) = self.reusable_profile_tab(&profile, true)
        {
            self.select_tab(id, window, cx);
        } else {
            self.connect_new(profile, None, window, cx);
        }
    }

    fn reusable_profile_tab(
        &self,
        profile: &ConnectionProfile,
        include_disconnected: bool,
    ) -> Option<u64> {
        self.tabs
            .iter()
            .filter(|tab| {
                tab.profile().is_some_and(|saved| {
                    saved.id == profile.id && saved.protocol == profile.protocol
                }) && (include_disconnected
                    || matches!(tab.phase, Phase::Connected | Phase::Connecting))
            })
            .max_by_key(|tab| {
                (
                    Some(tab.id) == self.active,
                    tab.phase == Phase::Connected,
                    tab.phase == Phase::Connecting,
                )
            })
            .map(|tab| tab.id)
    }

    fn connect_new(
        &mut self,
        profile: ConnectionProfile,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match profile.protocol {
            Protocol::Telnet => {
                let id = self.start_telnet_tab(profile, window, cx);
                self.select_tab(id, window, cx);
                return;
            }
            Protocol::Rdp => {
                self.open_rdp(profile, cx);
                return;
            }
            _ => {}
        }
        let password = if password.is_none() && profile.auth == AuthMethod::Password {
            let Some(password) = self.load_or_prompt_password(
                &profile,
                dialogs::CredentialTarget::NewTab,
                window,
                cx,
            ) else {
                return;
            };
            Some(password)
        } else {
            password
        };
        if profile.protocol == Protocol::Vnc {
            let id = self.add_tab(Session::Vnc(profile), password.is_some(), window, cx);
            self.reconnect_vnc(id, password, window, cx);
            return;
        }
        match self.start_ssh_tab(profile, password, window, cx) {
            Ok(id) => self.select_tab(id, window, cx),
            Err(error) => self.announce(format!("无法打开已知主机文件：{error:#}"), cx),
        }
    }

    fn start_ssh_tab(
        &mut self,
        mut profile: ConnectionProfile,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<u64> {
        let host_keys = self.ssh_host_keys()?;
        self.settings.resolve_jump_references(&mut profile);
        let mut target = profile.clone();
        self.settings.apply_ssh_defaults(&mut target);
        let reuse_jumps = self.settings.reuse_jumps;
        Ok(self.start_tab(
            Session::Ssh(profile),
            password.is_some(),
            window,
            cx,
            move |id, initial, events| {
                run_ssh(
                    id,
                    target,
                    password,
                    host_keys,
                    reuse_jumps,
                    initial,
                    events,
                )
            },
        ))
    }

    fn request_reconnect(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tab(id).filter(|tab| tab.can_reconnect()) else {
            return;
        };
        if let Session::Vnc(profile) = &tab.session {
            if tab.password_auth || profile.auth == AuthMethod::Password {
                self.credential_dialog(
                    profile.clone(),
                    dialogs::CredentialTarget::Reconnect(id),
                    None,
                    window,
                    cx,
                );
            } else {
                self.reconnect_vnc(id, None, window, cx);
            }
            return;
        }
        if let Session::Telnet(profile) = &tab.session {
            let target = profile.clone();
            self.restart_tab(
                id,
                Session::Telnet(profile.clone()),
                window,
                cx,
                move |operation, initial, events| run_telnet(operation, target, initial, events),
            );
            return;
        }
        if tab.password_auth
            && let Some(profile) = tab.ssh_profile().cloned()
        {
            if tab.ssh_password_rejected {
                self.credential_dialog(
                    profile,
                    dialogs::CredentialTarget::Reconnect(id),
                    Some("服务器拒绝了上次的密码，请重新输入。".into()),
                    window,
                    cx,
                );
                return;
            }
            if let Some(password) = self.load_or_prompt_password(
                &profile,
                dialogs::CredentialTarget::Reconnect(id),
                window,
                cx,
            ) {
                self.reconnect_ssh(id, Some(password), window, cx);
            }
        } else {
            self.reconnect_ssh(id, None, window, cx);
        }
    }

    fn reconnect_vnc(
        &mut self,
        id: u64,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.start_vnc(id, password, cx) {
            self.select_tab(id, window, cx);
        }
    }

    fn start_vnc(&mut self, id: u64, password: Option<String>, cx: &mut Context<Self>) -> bool {
        let Some(tab) = self.tab_mut(id).filter(|tab| tab.can_reconnect()) else {
            return false;
        };
        let (TabContent::Vnc { viewer, .. }, Session::Vnc(profile)) = (&tab.content, &tab.session)
        else {
            return false;
        };
        tab.password_auth = password.is_some();
        tab.phase = Phase::Connecting;
        let host = profile.host.clone();
        let port = profile.port;
        viewer.update(cx, |view, cx| view.connect(host, port, password, cx));
        self.notice.clear();
        cx.notify();
        true
    }

    fn open_rdp(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        self.announce(format!("正在打开 RDP 会话 · {}", profile.name), cx);
        let events = self.events.clone();
        self.runtime.spawn(async move {
            let notice = match crate::rdp::launch(&profile.host, profile.port).await {
                Ok(()) => format!("已交给远程桌面客户端 · {}", profile.name),
                Err(error) => format!("无法打开 RDP 会话 · {} · {error:#}", profile.name),
            };
            let _ = events.send(Event::RdpLaunched(notice)).await;
        });
    }

    fn reconnect_ssh(
        &mut self,
        id: u64,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut profile) = self
            .tab(id)
            .filter(|tab| tab.can_reconnect())
            .and_then(Tab::ssh_profile)
            .cloned()
        else {
            return;
        };
        let host_keys = match self.ssh_host_keys() {
            Ok(path) => path,
            Err(error) => {
                self.announce(format!("无法打开已知主机文件：{error:#}"), cx);
                return;
            }
        };
        self.settings.resolve_jump_references(&mut profile);
        let mut target = profile.clone();
        self.settings.apply_ssh_defaults(&mut target);
        let reuse_jumps = self.settings.reuse_jumps;
        self.restart_tab(
            id,
            Session::Ssh(profile),
            window,
            cx,
            move |operation, initial, events| {
                run_ssh(
                    operation,
                    target,
                    password,
                    host_keys,
                    reuse_jumps,
                    initial,
                    events,
                )
            },
        );
    }

    fn restart_tab<F: Future<Output = ()> + Send + 'static>(
        &mut self,
        id: u64,
        session: Session,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(u64, TerminalSize, async_channel::Sender<Event>) -> F,
    ) {
        let Some(tab) = self.tab(id) else { return };
        let Some(shell) = tab.shell() else { return };
        let terminal_type = match &session {
            Session::Ssh(profile) => self.settings.terminal_type(profile),
            _ => config::DEFAULT_TERMINAL_TYPE,
        }
        .to_owned();
        let initial = shell.link.size.get();
        let link = Rc::new(TerminalLink::default());
        link.size.set(initial);
        let (numbers, timestamps) = (tab.line_numbers, tab.timestamps);
        let (terminal, subscriptions) = self.build_terminal(id, &session, &link, window, cx);
        terminal.update(cx, |terminal, cx| {
            terminal.set_gutters(numbers, timestamps, cx);
            terminal.system_message("正在重新连接…", cx);
        });
        let operation_id = self.new_id();
        let tab = self.tab_mut(id).expect("retrying tab is still open");
        let TabContent::Terminal(shell) = &mut tab.content else {
            return;
        };
        let previous = tab.operation.take();
        tab.operation_id = operation_id;
        tab.phase = Phase::Connecting;
        tab.ssh_password_rejected = false;
        tab.session = session;
        tab.terminal_type = terminal_type;
        shell.link = link;
        shell.terminal = terminal;
        tab.observed_terminal = TerminalObservation::default();
        tab.route.clear();
        shell._terminal_subscriptions = subscriptions;
        let run = run(operation_id, initial, self.events.clone());
        let operation = self.runtime.spawn(async move {
            // Finish closing the old transport and its forwarding listeners before rebinding.
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            run.await;
        });
        self.tab_mut(id)
            .expect("retrying tab is still open")
            .operation = Some(operation);
        self.notice.clear();
        self.select_tab(id, window, cx);
    }

    fn start_telnet_tab(
        &mut self,
        profile: ConnectionProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        let target = profile.clone();
        self.start_tab(
            Session::Telnet(profile),
            false,
            window,
            cx,
            move |id, initial, events| run_telnet(id, target, initial, events),
        )
    }

    fn launch_local(&mut self, shell: LocalShell, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.start_local_tab(shell, window, cx);
        self.select_tab(id, window, cx);
    }

    fn start_local_tab(
        &mut self,
        shell: LocalShell,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.start_local_tab_for(shell, None, window, cx)
    }

    fn start_local_tab_for(
        &mut self,
        shell: LocalShell,
        distribution: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.start_tab(
            Session::Local(shell),
            false,
            window,
            cx,
            move |id, initial, events| async move {
                let paths = if shell == LocalShell::Wsl {
                    local::wsl_paths(distribution.as_deref())
                        .await
                        .map(Some)
                        .map_err(|error| format!("{error:#}"))
                } else {
                    Ok(None)
                };
                if distribution.is_some()
                    && let Err(error) = &paths
                {
                    let _ = events.send(Event::StartFailed(id, error.clone())).await;
                    return;
                }
                let wsl = paths.as_ref().ok().and_then(Option::as_ref);
                let (commands, output) =
                    match local::open(shell, initial.cols, initial.rows, wsl).await {
                        Ok(shell) => shell,
                        Err(error) => {
                            let _ = events
                                .send(Event::StartFailed(id, format!("{error:#}")))
                                .await;
                            return;
                        }
                    };
                if events
                    .send(Event::LocalStarted(id, commands, paths))
                    .await
                    .is_ok()
                {
                    relay_shell_output(id, output, &events).await;
                }
            },
        )
    }

    fn build_terminal(
        &self,
        id: u64,
        session: &Session,
        link: &Rc<TerminalLink>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<TerminalView>, [Subscription; 2]) {
        let terminal = cx.new(|cx| {
            let link = link.clone();
            TerminalView::new(
                self.settings.scrollback_lines() as usize,
                move |command| link.forward(command),
                cx,
            )
        });
        terminal.update(cx, |terminal, cx| {
            if cfg!(windows) && matches!(session, Session::Local(LocalShell::PowerShell)) {
                terminal.enable_powershell_padding_fix();
            }
            terminal.set_light(self.settings.light, cx);
            terminal.set_compact(self.compact, cx);
            terminal.set_gutters(
                self.settings.show_line_numbers,
                self.settings.show_timestamps,
                cx,
            );
            configure_terminal(
                terminal,
                &self.settings,
                &self.linux_highlights,
                session,
                cx,
            );
        });
        let terminal_subscription = cx.observe_in(&terminal, window, move |view, _, window, cx| {
            view.observe_terminal(id, window, cx);
        });
        let clipboard_subscription =
            cx.subscribe(&terminal, move |view, _, image: &ClipboardImage, cx| {
                view.upload_terminal_clipboard(id, image.bytes.clone(), image.extension, cx);
            });
        (terminal, [terminal_subscription, clipboard_subscription])
    }

    fn start_tab<F: Future<Output = ()> + Send + 'static>(
        &mut self,
        session: Session,
        password_auth: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(u64, TerminalSize, async_channel::Sender<Event>) -> F,
    ) -> u64 {
        let id = self.add_tab(session, password_auth, window, cx);
        let tab = self.tabs.last_mut().expect("tab was just added");
        let initial = tab
            .terminal()
            .expect("shell tab was just added")
            .read(cx)
            .size();
        tab.phase = Phase::Connecting;
        tab.operation = Some(self.runtime.spawn(run(id, initial, self.events.clone())));
        self.notice.clear();
        id
    }

    fn add_tab(
        &mut self,
        session: Session,
        password_auth: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        let id = self.new_id();
        let content = if matches!(session, Session::Vnc(_)) {
            let viewer = cx.new(|cx| VncViewer::new(self.runtime.handle().clone(), cx));
            let subscription = cx.subscribe_in(
                &viewer,
                window,
                move |this, viewer, event: &ViewerEvent, window, cx| match event {
                    ViewerEvent::Changed => {
                        if let Some(tab) = this.tab_mut(id) {
                            tab.phase = viewer.read(cx).phase();
                            cx.notify();
                        }
                    }
                    ViewerEvent::Reconnect => this.request_reconnect(id, window, cx),
                    ViewerEvent::ToggleFullscreen => this.toggle_vnc_fullscreen(id, window, cx),
                    ViewerEvent::Clipboard(text) => {
                        if this.active == Some(id)
                            && !this.bot_mode
                            && this.active_file_editor.is_none()
                            && window.is_window_active()
                            && viewer.read(cx).is_focused(window)
                        {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                        }
                    }
                },
            );
            TabContent::Vnc {
                viewer,
                _subscription: subscription,
            }
        } else {
            TabContent::Terminal(self.build_shell_tab(id, &session, window, cx))
        };
        let (history_key, saved_history, terminal_type) = match &session {
            Session::Ssh(profile) => (
                Some(format!("ssh:{}", profile.id)),
                self.settings.sender_history.get(&profile.id),
                self.settings.terminal_type(profile),
            ),
            Session::Local(shell) => (
                Some(format!("local:{}", shell.label())),
                None,
                config::DEFAULT_TERMINAL_TYPE,
            ),
            Session::Telnet(profile) => (
                Some(format!("telnet:{}", profile.id)),
                None,
                config::DEFAULT_TERMINAL_TYPE,
            ),
            Session::Vnc(_) => (None, None, "VNC"),
        };
        let terminal_type = terminal_type.to_owned();
        let command_history = history_key.map_or_else(Rc::default, |key| {
            self.sender_histories
                .entry(key)
                .or_insert_with(|| {
                    Rc::new(RefCell::new(saved_history.cloned().unwrap_or_default()))
                })
                .clone()
        });
        self.tabs.push(Tab {
            id,
            operation_id: id,
            session,
            terminal_type,
            password_auth,
            ssh_password_rejected: false,
            phase: Phase::Disconnected,
            content,
            line_numbers: self.settings.show_line_numbers,
            timestamps: self.settings.show_timestamps,
            sender_override: None,
            paste_mode: None,
            completion_dismissed: false,
            command_history,
            history_index: None,
            history_draft: String::new(),
            pending_notification: false,
            observed_terminal: TerminalObservation::default(),
            route: Vec::new(),
            connection: None,
            operation: None,
            monitor: None,
            monitor_state: monitor::MonitorState::default(),
            sample: None,
            files: FilePane::default(),
        });
        id
    }

    fn build_shell_tab(
        &self,
        id: u64,
        session: &Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TerminalTab {
        let link = Rc::new(TerminalLink::default());
        let (terminal, terminal_subscriptions) =
            self.build_terminal(id, session, &link, window, cx);
        let draft = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(true)
                .placeholder(DRAFT_HINT)
        });
        let draft_subscription = cx.subscribe_in(
            &draft,
            window,
            move |view, _, event, window, cx| match event {
                InputEvent::PressEnter {
                    shift: false,
                    secondary: false,
                } => {
                    view.send_draft(id, window, cx);
                }
                InputEvent::Change => {
                    if let Some(tab) = view.tab_mut(id) {
                        tab.completion_dismissed = false;
                    }
                    if view.active == Some(id) {
                        cx.notify();
                    }
                }
                InputEvent::Focus | InputEvent::Blur if view.active == Some(id) => {
                    cx.notify();
                }
                _ => {}
            },
        );
        TerminalTab {
            terminal,
            draft,
            link,
            _draft_subscription: draft_subscription,
            _terminal_subscriptions: terminal_subscriptions,
        }
    }

    fn test(&mut self, profile: ConnectionProfile, window: &mut Window, cx: &mut Context<Self>) {
        self.request_test(profile, None, None, window, cx);
    }

    fn test_form(
        &mut self,
        profile: ConnectionProfile,
        password: Option<String>,
        form: Rc<dialogs::FormStatus>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_test(profile, password, Some(form), window, cx);
    }

    fn request_test(
        &mut self,
        profile: ConnectionProfile,
        password: Option<String>,
        form: Option<Rc<dialogs::FormStatus>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let password = if matches!(profile.protocol, Protocol::Ssh | Protocol::Vnc)
            && password.is_none()
            && profile.auth == AuthMethod::Password
        {
            let Some(password) = self.load_or_prompt_password(
                &profile,
                dialogs::CredentialTarget::Test(form.clone()),
                window,
                cx,
            ) else {
                return;
            };
            Some(password)
        } else {
            password
        };
        if self.begin_test(profile, password, form.clone(), cx) {
            if let Some(form) = form {
                form.start(window);
            }
        } else if let Some(form) = form {
            form.fail(self.notice.clone(), window);
        }
    }

    fn begin_test(
        &mut self,
        mut profile: ConnectionProfile,
        password: Option<String>,
        form: Option<Rc<dialogs::FormStatus>>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .tests
            .values()
            .any(|test| test.profile.id == profile.id)
        {
            self.announce("此会话正在测试连接", cx);
            return false;
        }
        let id = self.new_id();
        let events = self.events.clone();
        let task = if profile.protocol != Protocol::Ssh {
            let protocol = profile.protocol;
            let host = profile.host.clone();
            let port = profile.port;
            self.runtime.spawn(async move {
                let result = match protocol {
                    Protocol::Telnet => telnet::connect(&host, port, telnet::DEFAULT_TIMEOUT)
                        .await
                        .map(drop),
                    Protocol::Vnc => crate::vnc::probe(&host, port, password.as_deref()).await,
                    Protocol::Rdp => crate::rdp::probe(&host, port, Duration::from_secs(10)).await,
                    Protocol::Ssh => unreachable!("SSH route is handled separately"),
                };
                let result = result.map_err(|error| format!("{error:#}"));
                let _ = events.send(Event::TestFinished(id, result)).await;
            })
        } else {
            let host_keys = match self.ssh_host_keys() {
                Ok(path) => path,
                Err(error) => {
                    self.announce(format!("无法打开已知主机文件：{error:#}"), cx);
                    return false;
                }
            };
            self.settings.resolve_jump_references(&mut profile);
            let mut target = profile.clone();
            self.settings.apply_ssh_defaults(&mut target);
            target.ssh.port_forwards.clear();
            let reuse_jumps = self.settings.reuse_jumps;
            self.runtime.spawn(async move {
                let result =
                    establish(id, &target, password, host_keys, reuse_jumps, &events).await;
                let result = match result {
                    Ok(connection) => {
                        let _ = connection.disconnect().await;
                        Ok(())
                    }
                    Err(error) => Err(format!("{error:#}")),
                };
                let _ = events.send(Event::TestFinished(id, result)).await;
            })
        };
        self.announce(format!("正在测试 {}…", profile.name), cx);
        self.tests.insert(
            id,
            ConnectionTest {
                profile,
                started: Instant::now(),
                hops: Vec::new(),
                form,
                _task: task.abort_handle(),
            },
        );
        true
    }

    fn ssh_host_keys(&self) -> anyhow::Result<HostKeySettings> {
        Ok(HostKeySettings {
            path: config::known_hosts()?,
            require_known: self.settings.ssh_require_known_host,
        })
    }

    fn test_progress(&self, profile: &str, hop: usize) -> Option<&HopProgress> {
        let active = self.tests.values().find(|test| test.profile.id == profile);
        let route = if let Some(test) = active {
            &test.hops
        } else {
            &self.recent_tests.iter().find(|(id, _)| id == profile)?.1
        };
        route.iter().find(|progress| progress.index == hop)
    }

    fn send_draft(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tab(id) else { return };
        let Some(shell) = tab.shell() else { return };
        if tab.phase != Phase::Connected || !tab.sender_expanded(cx) {
            return;
        }
        let command = shell.draft.read(cx).value();
        if command.trim().is_empty() {
            return;
        }
        let execute = !tab
            .paste_mode
            .unwrap_or_else(|| shell.terminal.read(cx).agent_name().is_some());
        let receivers = self.draft_receivers(id);
        if receivers.is_empty() {
            self.announce("请选择至少一个已连接的发送目标", cx);
            return;
        }
        if !execute
            && command.chars().any(char::is_control)
            && let Some(receiver) = receivers.iter().filter_map(|id| self.tab(*id)).find(|tab| {
                tab.terminal()
                    .is_some_and(|terminal| !terminal.read(cx).bracketed_paste_enabled())
            })
        {
            self.announce(
                format!(
                    "{} 尚未启用括号粘贴，无法安全发送含换行或控制字符的内容",
                    receiver.name()
                ),
                cx,
            );
            return;
        }
        for receiver in receivers {
            if let Some(terminal) = self.tab(receiver).and_then(Tab::terminal) {
                terminal.update(cx, |terminal, cx| {
                    terminal.send_draft(&command, execute, cx)
                });
            }
        }
        let history_update = {
            let tab = self.tab_mut(id).expect("sender tab is still open");
            tab.history_index = None;
            tab.history_draft.clear();
            if let Some(draft) = tab.draft() {
                draft.update(cx, |draft, cx| draft.clean(window, cx));
            }
            let mut history = tab.command_history.borrow_mut();
            if command.len() <= SENDER_HISTORY_ENTRY_BYTES
                && history.front().is_none_or(|last| last != command.as_ref())
            {
                history.push_front(command.to_string());
                history.truncate(SENDER_HISTORY_LIMIT);
                tab.ssh_profile()
                    .map(|profile| (profile.id.clone(), history.clone()))
            } else {
                None
            }
        };
        if let Some((id, history)) = history_update
            && self
                .settings
                .profiles
                .iter()
                .any(|profile| profile.id == id)
        {
            let mut settings = self.settings.clone();
            settings.sender_history.insert(id, history);
            self.persist(settings, cx);
        }
    }

    fn apply_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Bot(event) => {
                self.apply_bot_event(event, window, cx);
                self.release_idle_bot_store();
            }
            Event::MainChat(event) => {
                self.apply_chat_event(event, window, cx);
                self.release_idle_bot_store();
            }
            Event::BotProfile(event) => {
                self.apply_summary_event(event, cx);
                self.release_idle_bot_store();
            }
            Event::Trust(id, request) => {
                if self.tab_for_operation(id).is_some() || self.tests.contains_key(&id) {
                    match request {
                        ConnectionPrompt::HostKey(request) => {
                            self.prompt_trust(request, window, cx)
                        }
                        ConnectionPrompt::ProxyCommand(request) => {
                            self.prompt_proxy_command(request, window, cx)
                        }
                    }
                }
            }
            Event::Connected(operation_id, connection, commands) => {
                let Some(tab) = self.tab_mut_for_operation(operation_id) else {
                    self.disconnect(connection);
                    return;
                };
                let id = tab.id;
                tab.connection = Some(connection.clone());
                tab.bind_shell(ShellInput::Remote(commands));
                let profile = tab.ssh_profile().cloned();
                if let Some(terminal) = tab.terminal() {
                    for rule in connection.forwardings() {
                        terminal.update(cx, |terminal, cx| {
                            terminal.system_message(format!("已启用端口转发 · {rule}"), cx);
                        });
                    }
                }
                if let Some(profile) = profile {
                    self.recent_ssh.retain(|past| past.id != profile.id);
                    self.recent_ssh.push_front(profile);
                    self.recent_ssh.truncate(64);
                }
                let monitor = self.runtime.spawn(monitor::sample_host(
                    operation_id,
                    connection,
                    self.monitored_operation.subscribe(),
                    self.monitor_interval.clone(),
                    self.events.clone(),
                ));
                if let Some(tab) = self.tab_mut(id) {
                    tab.monitor = Some(monitor.abort_handle());
                }
                self.list(id, ".".into(), cx);
                self.resume_chat_assignments(window, cx);
                self.wake_bot_discovery();
                self.resume_bot_summaries(cx);
                cx.notify();
            }
            Event::TelnetStarted(operation_id, commands) => {
                if let Some(tab) = self.tab_mut_for_operation(operation_id) {
                    tab.bind_shell(ShellInput::Remote(commands));
                    cx.notify();
                }
            }
            Event::LocalStarted(id, commands, paths) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.bind_shell(ShellInput::Local(commands));
                    self.start_local_files(id, paths, cx);
                    if let Some((_, file)) = self.pending_local_link.take_if(|link| link.0 == id) {
                        self.show_link_file(id, self.bot_link_generation, file, window, cx);
                    }
                    cx.notify();
                }
            }
            Event::StartFailed(operation_id, error) => {
                if self
                    .pending_local_link
                    .take_if(|link| link.0 == operation_id)
                    .is_some()
                {
                    self.bot_link_error(format!("无法打开文件所在终端 · {error}"), cx);
                }
                self.finish_tab(operation_id, Phase::Failed, &error, window, cx);
            }
            Event::PasswordRejected(operation_id, error) => {
                if let Some(tab) = self.tab_mut_for_operation(operation_id) {
                    tab.ssh_password_rejected = true;
                }
                self.finish_tab(operation_id, Phase::Failed, &error, window, cx);
            }
            Event::TestFinished(id, result) => {
                if let Some(test) = self.tests.remove(&id) {
                    let ok = result.is_ok();
                    let name = &test.profile.name;
                    let times = test
                        .hops
                        .iter()
                        .map(|hop| hop.rtt_ms)
                        .collect::<Option<Vec<_>>>();
                    let notice = match result {
                        Ok(()) if test.profile.protocol == Protocol::Telnet => {
                            format!("Telnet 端口可连接 · {name}")
                        }
                        Ok(()) if test.profile.protocol == Protocol::Vnc => {
                            format!("VNC 握手与认证通过 · {name}")
                        }
                        Ok(()) if test.profile.protocol == Protocol::Rdp => {
                            format!("RDP 协议协商通过 · {name}")
                        }
                        Ok(())
                            if times.as_ref().is_some_and(|times| {
                                times.len() == test.profile.jumps.len() + 1
                            }) =>
                        {
                            let rtt: u64 = times.into_iter().flatten().sum();
                            format!("连接测试通过 · {name} · 全链路往返 {rtt} ms")
                        }
                        Ok(()) => format!(
                            "连接测试通过 · {name} · 建立用时 {} ms",
                            test.started.elapsed().as_millis()
                        ),
                        Err(error) => format!("连接测试失败 · {name} · {error}"),
                    };
                    self.recent_tests.retain(|(id, _)| id != &test.profile.id);
                    self.recent_tests.push_front((test.profile.id, test.hops));
                    self.recent_tests.truncate(64);
                    if let Some(form) = test.form {
                        form.finish(notice.clone(), ok, window);
                    }
                    self.announce(notice, cx);
                }
            }
            Event::Route(operation_id, progress) => {
                if let Some(test) = self.tests.get_mut(&operation_id) {
                    record_hop(&mut test.hops, progress);
                    if test.form.is_some() {
                        window.refresh();
                    }
                    return;
                }
                if let Some(tab) = self.tab_mut_for_operation(operation_id) {
                    let node = tab
                        .ssh_profile()
                        .map(|profile| {
                            profile
                                .jumps
                                .get(progress.index)
                                .map(|hop| hop.host.as_str())
                                .unwrap_or(&profile.host)
                        })
                        .unwrap_or("SSH");
                    let step = match progress.stage {
                        HopStage::Connecting => "正在建立连接",
                        HopStage::ProxyApproval => "等待确认代理命令",
                        HopStage::Trust => "等待确认主机密钥",
                        HopStage::Authenticating => "正在认证",
                        HopStage::Connected => "连接已建立",
                        HopStage::Failed => "连接失败",
                    };
                    let mut message = format!("第 {} 跳 · {node} · {step}", progress.index + 1);
                    if let Some(rtt) = progress.rtt_ms {
                        message.push_str(&format!(" · {rtt} ms"));
                    }
                    if let Some(error) = progress.error.as_deref() {
                        message.push_str(&format!(" · {error}"));
                    }
                    if let Some(terminal) = tab.terminal() {
                        terminal.update(cx, |terminal, cx| terminal.system_message(message, cx));
                    }
                    record_hop(&mut tab.route, progress);
                    cx.notify();
                }
            }
            Event::ShellOutput(operation_id, bytes, _budget) => {
                self.trim_terminal_output(cx);
                if let Some(terminal) = self.tab_for_operation(operation_id).and_then(Tab::terminal)
                {
                    terminal.update(cx, |terminal, cx| terminal.feed(&bytes, cx));
                }
            }
            Event::ShellExited(operation_id, code) => {
                let Some(tab) = self.tab_for_operation(operation_id) else {
                    return;
                };
                let reason = match (&tab.session, code) {
                    (Session::Local(_), Some(code)) => format!("本地 Shell 已退出 · 退出码 {code}"),
                    (Session::Local(_), None) => "本地 Shell 已关闭".into(),
                    (Session::Ssh(_), Some(code)) => format!("SSH 会话已退出 · 退出码 {code}"),
                    (Session::Ssh(_), None) => "SSH 通道已关闭".into(),
                    (Session::Telnet(_), _) => "Telnet 连接已关闭".into(),
                    (Session::Vnc(_), _) => return,
                };
                self.finish_tab(operation_id, Phase::Disconnected, &reason, window, cx);
            }
            Event::ShellError(operation_id, error) => {
                self.finish_tab(operation_id, Phase::Failed, &error, window, cx);
            }
            Event::Sample(operation_id, sample) => {
                if let Some(tab) = self
                    .tab_mut_for_operation(operation_id)
                    .filter(|tab| tab.phase == Phase::Connected)
                {
                    let id = tab.id;
                    let sample = Arc::new(sample);
                    tab.monitor_state.push(sample.clone());
                    tab.sample = Some(sample);
                    if self.active == Some(id) {
                        cx.notify();
                    }
                }
            }
            Event::File(operation_id, event) => {
                self.apply_file_event(operation_id, event, window, cx)
            }
            Event::ResourceBridge(events) => self.apply_resource_bridge(events, window, cx),
            Event::DragFinished(notice) | Event::RdpLaunched(notice) => self.announce(notice, cx),
        }
    }

    fn finish_tab(
        &mut self,
        operation_id: u64,
        phase: Phase,
        reason: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self
            .tab_for_operation(operation_id)
            .filter(|tab| matches!(tab.phase, Phase::Connecting | Phase::Connected))
        else {
            return;
        };
        let id = tab.id;
        self.cancel_file_transfers(id, cx);
        let Some(tab) = self.tab_mut(id) else { return };
        tab.phase = phase;
        if let Some(shell) = tab.shell() {
            shell.link.commands.borrow_mut().take();
        }
        if let Some(monitor) = tab.monitor.take() {
            monitor.abort();
        }
        tab.sample = None;
        tab.monitor_state.clear();
        tab.files = FilePane::default();
        tab.connection = None;
        let reason = reason.replace(['\r', '\n', '\x1b'], " ");
        if let Some(terminal) = tab.terminal() {
            terminal.update(cx, |terminal, cx| {
                terminal.end_session(cx);
                terminal.system_message(reason.clone(), cx);
            });
        }
        let notice = format!("{} · {reason}", tab.name());
        let profile = tab.ssh_profile().map(|p| p.id.clone());
        self.release_bot_handoff(id);
        if let Some(profile_id) = profile {
            if self.bot_mode {
                self.bot_problem = Some(notice.clone());
            }
            if !self.bot_online(&profile_id) && !self.bot_connecting(&profile_id) {
                self.fail_waiting_chat(&profile_id, &notice, window, cx);
                if !self.main_turns.is_empty() {
                    self.sync_bot_notices(window, cx);
                }
                self.fail_waiting_summaries(&profile_id, &notice, cx);
                self.fail_bot_discovery(&profile_id, &notice);
            }
        }
        self.announce(notice, cx);
    }
}

fn reorder_tabs<T>(tabs: &mut Vec<T>, id: u64, target: u64, tab_id: impl Fn(&T) -> u64) -> bool {
    if id == target {
        return false;
    }
    let Some(source) = tabs.iter().position(|tab| tab_id(tab) == id) else {
        return false;
    };
    let Some(destination) = tabs.iter().position(|tab| tab_id(tab) == target) else {
        return false;
    };
    let tab = tabs.remove(source);
    tabs.insert(destination, tab);
    true
}

fn record_hop(route: &mut Vec<HopProgress>, progress: HopProgress) {
    if let Some(existing) = route.iter_mut().find(|hop| hop.index == progress.index) {
        *existing = progress;
    } else {
        route.push(progress);
    }
}

fn configure_terminal(
    terminal: &mut TerminalView,
    settings: &Settings,
    linux_highlights: &Rc<LinuxHighlights>,
    session: &Session,
    cx: &mut Context<TerminalView>,
) {
    let family = Theme::global(cx).mono_font_family.clone();
    terminal.set_font_family(Some(family.as_str()), cx);
    terminal.set_shift_enter(settings.shift_enter);
    terminal.set_kitty_keyboard(settings.kitty_keyboard);
    terminal.set_synchronized_output(settings.synchronized_output, cx);
    terminal.set_font_metrics(
        settings.terminal_font_size,
        settings.terminal_line_height,
        cx,
    );
    terminal.set_timeline_options(
        settings.timestamp_format.into(),
        settings
            .show_idle_separator
            .then(|| Duration::from_secs(settings.idle_threshold.max(1))),
        settings.dim_repeated_timestamps,
        cx,
    );
    let highlights = (settings.linux_highlighting
        && matches!(
            session,
            Session::Ssh(_) | Session::Local(LocalShell::Wsl | LocalShell::Default)
        ))
    .then(|| linux_highlights.clone());
    terminal.set_linux_highlights(highlights, cx);
    terminal.set_clipboard_preferences(settings.osc52_write, settings.confirm_multiline_paste, cx);
    terminal.configure_completion(
        settings
            .terminal_auto_completion
            .then(|| sender::completion_shell(session)),
        &settings.snippets,
    );
}

async fn run_telnet(
    id: u64,
    target: ConnectionProfile,
    initial: TerminalSize,
    events: async_channel::Sender<Event>,
) {
    let stream = match telnet::connect(&target.host, target.port, telnet::DEFAULT_TIMEOUT).await {
        Ok(stream) => stream,
        Err(error) => {
            let _ = events
                .send(Event::StartFailed(id, format!("{error:#}")))
                .await;
            return;
        }
    };
    let (commands, output) =
        telnet::shell(stream, initial.cols, initial.rows, telnet::DEFAULT_TIMEOUT);
    if events
        .send(Event::TelnetStarted(id, commands))
        .await
        .is_ok()
    {
        relay_shell_output(id, output, &events).await;
    }
}

async fn run_ssh(
    id: u64,
    target: ConnectionProfile,
    password: Option<String>,
    host_keys: HostKeySettings,
    reuse_jumps: bool,
    initial: TerminalSize,
    events: async_channel::Sender<Event>,
) {
    match establish(id, &target, password, host_keys, reuse_jumps, &events).await {
        Ok(connection) => run_shell(id, Arc::new(connection), initial, &events).await,
        Err(error) => {
            let event = if error.is::<PasswordRejected>() {
                Event::PasswordRejected(id, format!("{error:#}"))
            } else {
                Event::StartFailed(id, format!("{error:#}"))
            };
            let _ = events.send(event).await;
        }
    }
}

async fn establish(
    id: u64,
    profile: &ConnectionProfile,
    password: Option<String>,
    host_keys: HostKeySettings,
    reuse_jumps: bool,
    events: &async_channel::Sender<Event>,
) -> anyhow::Result<Connection> {
    let (sender, mut requests) = mpsc::unbounded_channel();
    let (route_tx, mut route_rx) = mpsc::unbounded_channel();
    let connect = Connection::connect_with_progress(
        profile,
        password,
        host_keys,
        sender,
        reuse_jumps,
        move |progress| {
            let _ = route_tx.send(progress);
        },
    );
    tokio::pin!(connect);
    loop {
        tokio::select! {
            result = &mut connect => {
                while let Ok(progress) = route_rx.try_recv() {
                    events.send(Event::Route(id, progress)).await?;
                }
                return result;
            },
            Some(request) = requests.recv() => {
                while let Ok(progress) = route_rx.try_recv() {
                    events.send(Event::Route(id, progress)).await?;
                }
                events.send(Event::Trust(id, request)).await?;
            },
            Some(progress) = route_rx.recv() => events.send(Event::Route(id, progress)).await?,
        }
    }
}

async fn run_shell(
    id: u64,
    connection: Arc<Connection>,
    initial: TerminalSize,
    events: &async_channel::Sender<Event>,
) {
    let (command_sender, output) = match connection.shell(initial.cols, initial.rows).await {
        Ok(shell) => shell,
        Err(error) => {
            let _ = connection.disconnect().await;
            let _ = events
                .send(Event::StartFailed(id, format!("{error:#}")))
                .await;
            return;
        }
    };
    let (sender, mut input) = mpsc::unbounded_channel();
    if events
        .send(Event::Connected(id, connection.clone(), sender))
        .await
        .is_err()
    {
        let _ = connection.disconnect().await;
        return;
    }
    // The bounded backend channel may fill while a large paste is written. Keep
    // receiving output while waiting for capacity so neither direction stalls.
    let commands = async {
        while let Some(command) = input.recv().await {
            if command_sender.send(command).await.is_err() {
                break;
            }
        }
    };
    let shell_output = relay_shell_output(id, output, events);
    tokio::pin!(shell_output);
    tokio::select! {
        _ = commands => {
            let _ = command_sender.try_send(ShellCommand::Close);
            if tokio::time::timeout(Duration::from_millis(250), &mut shell_output).await.is_err() {
                let _ = events.send(Event::ShellExited(id, None)).await;
            }
        }
        _ = &mut shell_output => {}
    }
    let _ = connection.disconnect().await;
}

async fn relay_shell_output(
    id: u64,
    mut output: mpsc::Receiver<ShellEvent>,
    events: &async_channel::Sender<Event>,
) {
    let mut pending = None;
    loop {
        let event = match pending.take() {
            Some(event) => event,
            None => match output.recv().await {
                Some(event) => event,
                None => break,
            },
        };
        let event = match event {
            ShellEvent::Output(mut bytes) => {
                while bytes.len() < 256 * 1024 {
                    match output.try_recv() {
                        Ok(ShellEvent::Output(more)) => bytes.extend_from_slice(&more),
                        Ok(next) => {
                            pending = Some(next);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                if !send_shell_output(id, bytes, events).await {
                    return;
                }
                continue;
            }
            ShellEvent::Exited(code) => Event::ShellExited(id, code),
            ShellEvent::Error(error) => Event::ShellError(id, error),
        };
        let _ = events.send(event).await;
        return;
    }
    let _ = events.send(Event::ShellExited(id, None)).await;
}

async fn send_shell_output(id: u64, bytes: Vec<u8>, events: &async_channel::Sender<Event>) -> bool {
    // A workbench queue slot is shared with state changes. A separate byte
    // budget prevents large output batches from filling it with buffers.
    async fn send(id: u64, bytes: Box<[u8]>, events: &async_channel::Sender<Event>) -> bool {
        let permit = tokio::select! {
            result = SHELL_OUTPUT_BUDGET.acquire_many(bytes.len() as u32) => {
                result.expect("shell output budget stays open")
            }
            () = events.closed() => return false,
        };
        events
            .send(Event::ShellOutput(id, bytes, permit))
            .await
            .is_ok()
    }

    if bytes.len() <= SHELL_OUTPUT_BUDGET_BYTES {
        return send(id, bytes.into_boxed_slice(), events).await;
    }
    for chunk in bytes.chunks(SHELL_OUTPUT_BUDGET_BYTES) {
        if !send(id, chunk.into(), events).await {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tab_tests {
    use super::{
        Drawer, Event, FilePanel, Protocol, SHELL_OUTPUT_BUDGET_BYTES, ShellEvent,
        relay_shell_output, reorder_tabs,
    };

    #[test]
    fn file_panel_restores_the_terminal_choice_after_sessions_without_files() {
        for (compact, docked, drawer, expected) in [
            (false, true, None, FilePanel::Docked),
            (false, false, None, FilePanel::Closed),
            (true, true, None, FilePanel::Closed),
            (true, false, Some(Drawer::Files), FilePanel::Drawer),
            (true, true, Some(Drawer::Sessions), FilePanel::Closed),
        ] {
            let panel = |protocol| FilePanel::resolve(protocol, compact, docked, drawer);
            assert_eq!(panel(Some(Protocol::Ssh)), expected);
            for protocol in [Protocol::Vnc, Protocol::Telnet, Protocol::Rdp] {
                assert_eq!(panel(Some(protocol)), FilePanel::Unavailable);
            }
            assert_eq!(panel(None), expected); // local terminal
            assert_eq!(panel(Some(Protocol::Ssh)), expected);
        }
    }

    #[test]
    fn reorders_workspace_tabs_in_either_direction() {
        let mut tabs = vec![11, 22, 33];
        assert!(reorder_tabs(&mut tabs, 11, 33, |id| *id));
        assert_eq!(tabs, [22, 33, 11]);
        assert!(reorder_tabs(&mut tabs, 11, 22, |id| *id));
        assert_eq!(tabs, [11, 22, 33]);
        assert!(!reorder_tabs(&mut tabs, 11, 44, |id| *id));
        assert_eq!(tabs, [11, 22, 33]);
    }

    #[tokio::test]
    async fn shell_output_waits_for_byte_budget_and_keeps_exit_in_order() {
        const BATCH_BYTES: usize = 256 * 1024;
        const FULL_QUEUE: usize = SHELL_OUTPUT_BUDGET_BYTES / BATCH_BYTES;
        const BATCH_COUNT: usize = FULL_QUEUE + 2;

        let (backend, output) = tokio::sync::mpsc::channel(BATCH_COUNT + 1);
        for index in 0..BATCH_COUNT {
            backend
                .try_send(ShellEvent::Output(vec![index as u8; BATCH_BYTES]))
                .unwrap();
        }
        backend.try_send(ShellEvent::Exited(Some(7))).unwrap();
        let (events, workbench) = async_channel::bounded(256);
        let relay = tokio::spawn(async move { relay_shell_output(42, output, &events).await });

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while workbench.len() < FULL_QUEUE {
                tokio::task::yield_now().await;
            }
            assert_eq!(workbench.len(), FULL_QUEUE);
            assert!(!relay.is_finished());

            for index in 0..BATCH_COUNT {
                let Ok(Event::ShellOutput(42, bytes, _budget)) = workbench.recv().await else {
                    panic!("expected queued terminal output before exit");
                };
                assert_eq!(bytes.len(), BATCH_BYTES);
                assert!(bytes.iter().all(|&byte| byte == index as u8));
            }
            assert!(matches!(
                workbench.recv().await,
                Ok(Event::ShellExited(42, Some(7)))
            ));
            relay.await.unwrap();
        })
        .await
        .unwrap();
    }
}
