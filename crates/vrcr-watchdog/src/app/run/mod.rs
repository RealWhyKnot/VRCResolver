use std::future::Future;
use std::io::Write as _;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use tokio::runtime::{Handle, Runtime};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use vrcr_shared::console::{Banner, Component, Console};
use vrcr_shared::crash::Crash;
use vrcr_shared::log::Log;
use vrcr_shared::paths::AppPaths;
use vrcr_shared::windows::{self, MutexError, NamedMutex};
#[cfg(windows)]
use vrcr_shared::windows::{HkcuKey, RegistryDword};
#[cfg(windows)]
use vrcr_shared::wininet;
#[cfg(windows)]
use vrcr_shared::wire;
use vrcr_shared::{legacy, tools};

use super::setup;
use super::{
    BuildInformation, CLOSE_WAIT, COMPONENT, ChildMode, CreateError, Instance, InstanceMutex,
    MeshSnapshot, ServerTls, Snapshot, TOOLS_NOT_FOUND, acquire_instance, child_mode,
    legacy_program_data_root, snapshot_state, stage_wrapper_hashes, start_relay, step_budget,
};
use crate::clock;
use crate::emitted::EmittedUrls;
use crate::health::{self, HealthGate};
use crate::hosts::{self, HostsManager, HostsTicker, TickerHandle};
#[cfg(target_os = "linux")]
use crate::ipc::TcpIpcServer;
use crate::ipc::{Ipc, Mesh};
use crate::local::store::Manifests;
use crate::local::{self, Local, Origin, Step};
use crate::maintenance::codec::{self, CodecCapabilities};
use crate::maintenance::patch::{self, PatchConfig, PatchManager};
use crate::maintenance::shutdown::{ShutdownCoordinator, ShutdownStep, cancel_all, panic_text};
use crate::maintenance::{
    describe_parent_process, reports_dialog, reports_prompt, update, update_dialog,
};
use crate::mesh::reporting::Reporter;
use crate::mesh::{Config, MeshClient, connect};
use crate::monitoring::heartbeat::{self, Heartbeat};
use crate::monitoring::performance::{self, PerformanceReporter, Phases, SystemInformation};
use crate::monitoring::vrchat::{self, VrchatProcesses};
use crate::monitoring::vrclog::{
    MonitorDependencies, RelayWedge, SetupPass, SetupProbe, VrcLogMonitor,
};
use crate::og_hint::OgFallbackHint;
use crate::relay::server::RelayDependencies;
use crate::relay::tls::{self, ChildPaths, RelayTls, WindowsTlsHost};
use crate::relay::upstream::{self, ReqwestUpstream, Upstream};
use crate::relay::{
    HitchDetector, RelayActivity, RelayBypass, RelayConfig, RelayPortManager, RelayServer,
};
use crate::reports::ReportsSwitch;
use crate::resolve_cache::ResolveCache;
use crate::settings::Store;
use crate::stats::Stats;
use crate::terminal::renderer::{Action, UpdateCheck};
use crate::terminal::{HistoryStore, Services, Terminal, animations_allowed, interactive_allowed};
use lifecycle::Lifecycle;

impl InstanceMutex for NamedMutex {
    fn try_acquire(&mut self) -> bool {
        NamedMutex::try_acquire(self)
    }
}

fn create_mutex(name: &str) -> Result<NamedMutex, CreateError> {
    NamedMutex::create(name).map_err(|error| match error {
        MutexError::AccessDenied => CreateError::AccessDenied,
        MutexError::Other(error) => CreateError::Other(error.to_string()),
    })
}

fn install_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|executable| executable.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn run(build: BuildInformation, arguments: &[String]) -> i32 {
    windows::prepare_signals();
    windows::enable_vt_output();
    let paths = AppPaths::from_env();
    paths.migrate_from_legacy_product(&mut |line| {
        let _ = writeln!(std::io::stdout(), "{line}");
    });

    let log = Log::install(&paths.logs_dir(), COMPONENT);
    log.set_development_console(build.development);
    log.line(&format!(
        "[console] quick_edit={}",
        windows::disable_quick_edit()
    ));
    let console = Console::new(
        Box::new(io::stdout()),
        crate::diagnostics::startup::console_style(
            !io::stdout().is_terminal(),
            std::env::var("NO_COLOR").ok().as_deref(),
        ),
        vrcr_shared::console::local_clock,
    )
    .with_width(windows::console_width);
    console.tee_to(log.clone());

    let reports = ReportsSwitch::default();
    let reporter = Arc::new(Reporter::from_env(
        &build.version,
        console.clone(),
        reports.clone(),
    ));
    let crash = Crash::install(paths.crashes_dir(), COMPONENT, &build.version);

    if let Some(mode) = child_mode(arguments) {
        return run_child(mode, arguments, &paths, &console);
    }

    let (instance, local) = acquire_instance(create_mutex);
    if local {
        console.log_warn(
            Component::Terminal,
            "could not create global mutex; using session-local mutex.",
        );
    }
    let held = match instance {
        Instance::Acquired(held) => held,
        Instance::AlreadyRunning => {
            console.event(vrcr_shared::console::Notice::AlreadyRunning);
            console.log_warn(Component::Terminal, "VRCResolver is already running.");
            return 1;
        }
        Instance::Failed(text) => {
            log.line(&format!("Mutex creation failed: {text}"));
            console.event(vrcr_shared::console::Notice::InstanceCheckFailed);
            return 3;
        }
    };

    let install_dir = install_dir();
    update::apply_staged_updater(&install_dir, &console, &log);

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(super::worker_thread_count())
        .max_blocking_threads(16)
        .thread_name("vrcr-worker")
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            console.event(vrcr_shared::console::Notice::StartupFailed);
            console.log_error(
                Component::Terminal,
                &format!("could not start the async runtime: {error}"),
            );
            return 3;
        }
    };
    let code = {
        let _entered = runtime.enter();
        let life = Arc::new(Lifecycle::new(runtime.handle().clone()));
        let app = App {
            build,
            paths,
            install_dir,
            console,
            log,
            reporter,
            reports,
            crash,
            parts: Arc::new(Parts::default()),
            life: Arc::clone(&life),
        };
        let code = app.watch(&runtime);
        life.finish();
        code
    };
    runtime.shutdown_timeout(Duration::from_millis(500));
    drop(held);
    code
}

fn run_child(mode: ChildMode, arguments: &[String], paths: &AppPaths, console: &Console) -> i32 {
    match mode {
        ChildMode::AddHosts => hosts::run_add(&hosts::hosts_path(), console),
        ChildMode::RemoveHosts => hosts::run_remove(&hosts::hosts_path(), console),
        ChildMode::TlsBootstrap | ChildMode::TlsRemove | ChildMode::TlsCheck => {
            let host = match WindowsTlsHost::current() {
                Ok(host) => host,
                Err(error) => {
                    console.event(vrcr_shared::console::Notice::SecureSetupFailed);
                    console.log_error(Component::Relay, &format!("HTTPS setup failed: {error}"));
                    return 1;
                }
            };
            let program_data_root = paths.program_data_root();
            let child = ChildPaths {
                state_dir: paths.state_root(),
                legacy_program_data_root: legacy_program_data_root(&program_data_root),
                program_data_root,
            };
            match mode {
                ChildMode::TlsBootstrap => {
                    let rest = arguments.get(1..).unwrap_or(&[]);
                    tls::run_bootstrap(rest, &host, &child, console, SystemTime::now())
                }
                ChildMode::TlsCheck => tls::run_check(&host, &child),
                _ => tls::run_remove(&host, &child, console),
            }
        }
    }
}

type Task = (CancellationToken, JoinHandle<()>);

#[derive(Default)]
struct Parts {
    terminal: Mutex<Option<Arc<Terminal>>>,
    heartbeat: Mutex<Option<Task>>,
    performance: Mutex<Option<Task>>,
    hosts_ticker: Mutex<Option<TickerHandle>>,
    logmon: Mutex<Option<Task>>,
    ipc: Mutex<Option<Vec<JoinHandle<()>>>>,
    #[cfg(target_os = "linux")]
    tcp_ipc: Mutex<Option<Arc<TcpIpcServer>>>,
    relay: Mutex<Option<Arc<RelayServer>>>,
    mesh: Mutex<Option<MeshClient>>,
    cache: Mutex<Option<Arc<ResolveCache>>>,
    patch: Mutex<Option<Arc<PatchManager>>>,
    ports: Mutex<Option<Arc<RelayPortManager>>>,
    vrchat: Mutex<Option<vrchat::WatchHandle>>,
}

fn put<T>(slot: &Mutex<Option<T>>, value: T) {
    *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(value);
}

fn take<T>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

fn peek<T: Clone>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn present<T>(slot: &Mutex<Option<T>>) -> bool {
    slot.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_some()
}

async fn blocking(callback: impl FnOnce() + Send + 'static) -> Result<(), String> {
    tokio::task::spawn_blocking(callback)
        .await
        .map_err(|error| panic_text(&error))
}

async fn cancel_task((cancel, handle): Task) -> Result<(), String> {
    cancel.cancel();
    handle.await.map_err(|error| panic_text(&error))
}
fn step<F, Fut>(name: &str, run: F) -> ShutdownStep
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<(), String>> + Send + 'static,
{
    ShutdownStep::new(name, step_budget(name), run)
}

impl Parts {
    fn steps(&self) -> Vec<ShutdownStep> {
        let mut steps = Vec::new();
        if let Some(watch) = take(&self.vrchat) {
            watch.stop();
        }
        if let Some(terminal) = peek(&self.terminal) {
            steps.push(step("terminal", move || blocking(move || terminal.stop())));
        }
        let beats: Vec<Task> = take(&self.performance)
            .into_iter()
            .chain(take(&self.heartbeat))
            .collect();
        if !beats.is_empty() {
            steps.push(step("heartbeat", move || cancel_all(beats)));
        }
        if let Some(ticker) = take(&self.hosts_ticker) {
            steps.push(step("hosts-ticker", move || {
                blocking(move || ticker.stop())
            }));
        }
        if let Some(task) = take(&self.logmon) {
            steps.push(step("logmon", move || cancel_task(task)));
        }
        if let Some(handles) = take(&self.ipc) {
            steps.push(step("ipc", move || async move {
                for handle in handles {
                    handle.abort();
                    let _ = handle.await;
                }
                Ok(())
            }));
        }
        #[cfg(target_os = "linux")]
        if let Some(tcp_ipc) = take(&self.tcp_ipc) {
            steps.push(step("ipc", move || async move {
                tcp_ipc.abort_and_clean();
                Ok(())
            }));
        }
        if let Some(relay) = take(&self.relay) {
            let stopping = std::sync::Arc::clone(&relay);
            steps.push(step("relay", move || async move {
                stopping.stop().await;
                Ok(())
            }));
            steps.push(step("relay-dispose", move || async move {
                drop(relay);
                Ok(())
            }));
        }
        if let Some(mesh) = peek(&self.mesh) {
            steps.push(step("mesh", move || async move {
                mesh.stop().await;
                Ok(())
            }));
        }
        if let Some(cache) = peek(&self.cache) {
            steps.push(step("resolve-cache", move || {
                blocking(move || cache.flush_now())
            }));
        }
        steps
    }

    fn snapshot(&self, life: &Lifecycle) -> Snapshot {
        Snapshot {
            mesh: peek(&self.mesh).map(|mesh_client| MeshSnapshot {
                connected: mesh_client.is_connected(),
                server_protocol_version: mesh_client.server_protocol_version(),
                node: mesh_client.server_node(),
                warp_active: mesh_client.warp_active(),
            }),
            patch: peek(&self.patch).map(|patch_manager| {
                patch_manager
                    .vrc_tools_dir()
                    .map(|path| path.display().to_string())
            }),
            ipc: {
                #[cfg(target_os = "linux")]
                {
                    present(&self.ipc) || present(&self.tcp_ipc)
                }
                #[cfg(not(target_os = "linux"))]
                {
                    present(&self.ipc)
                }
            },
            terminal: present(&self.terminal),
            shutdown_started: life.started.load(Ordering::SeqCst),
            fast_shutdown: life.fast.load(Ordering::SeqCst),
        }
    }
}

struct App {
    build: BuildInformation,
    paths: AppPaths,
    install_dir: PathBuf,
    console: Console,
    log: Log,
    reporter: Arc<Reporter>,
    reports: ReportsSwitch,
    crash: Crash,
    parts: Arc<Parts>,
    life: Arc<Lifecycle>,
}

impl App {
    fn hook_console(&self) {
        let life = std::sync::Arc::clone(&self.life);
        if !windows::install_ctrl_handler(Box::new(move |event| life.on_ctrl(event))) {
            self.console
                .event(vrcr_shared::console::Notice::CloseHandlerFailed);
            self.console.log_warn(
                Component::Shutdown,
                "could not hook console close events; if this window is closed, VRChat's tools are put back on the next start.",
            );
        }
        self.log.line(&format!(
            "[startup] parent={}",
            describe_parent_process().unwrap_or_else(|| "unknown".to_owned())
        ));
        let parts = std::sync::Arc::clone(&self.parts);
        let life = std::sync::Arc::clone(&self.life);
        let state_root = self.paths.state_root();
        self.crash.set_snapshot(Some(Arc::new(move || {
            crate::diagnostics::startup::record(&state_root, "panic_observed");
            snapshot_state(&parts.snapshot(&life))
        })));
    }

    fn banner(&self, state_root: &Path) {
        let tools = self.paths.vrc_tools_dir(None).map_or_else(
            || TOOLS_NOT_FOUND.to_owned(),
            |path| path.display().to_string(),
        );
        self.console.banner(&Banner {
            version: &self.build.version,
            channel: self.build.channel_label(),
            sha: &self.build.sha,
            build_time: &self.build.build_time,
            development: self.build.development,
            paths: &[
                ("install", self.install_dir.display().to_string()),
                ("vrc tools", tools),
                ("state", state_root.display().to_string()),
                ("os", windows::os_description()),
                ("runtime", self.build.runtime.clone()),
            ],
        });
    }

    fn install_shutdown(&self, patcher: Arc<PatchManager>) {
        let parts = std::sync::Arc::clone(&self.parts);
        let console = self.console.clone();
        let restore = Arc::new(move |trigger: &str| {
            let restored = patcher.restore_now(trigger);
            if let Some(ports) = peek(&parts.ports) {
                ports.delete_port_file();
            }
            if restored {
                console.event(vrcr_shared::console::Notice::Closing);
            } else {
                console.event(vrcr_shared::console::Notice::RestoreFailed);
            }
            Ok::<bool, String>(restored)
        });
        let parts = std::sync::Arc::clone(&self.parts);
        let log = self.log.clone();
        let state_root = self.paths.state_root();
        let coordinator = ShutdownCoordinator::new(
            restore,
            Arc::new(move || parts.steps()),
            Arc::new(move |line: &str| {
                if let Some(trigger) = line.strip_prefix("shutdown trigger=") {
                    crate::diagnostics::startup::record(
                        &state_root,
                        &format!("shutdown-{}", crate::diagnostics::token(trigger)),
                    );
                }
                log.line(&format!("[shutdown] {line}"));
            }),
        );
        let _ = self.life.coordinator.set(coordinator);
    }

    fn raise_wininet(&self, state_root: &Path) {
        #[cfg(windows)]
        {
            let console = self.console.clone();
            let raised = HkcuKey::create(wininet::KEY_PATH).and_then(|key| {
                let mut store = RegistryDword {
                    key: &key,
                    name: wininet::VALUE_NAME,
                };
                wininet::ensure(
                    &mut store,
                    &state_root.join(wininet::MARKER_FILE),
                    &mut |message| console.log_write(Component::Relay, &message),
                )
            });
            if let Err(error) = raised {
                self.console.log_warn(
                    Component::Relay,
                    &format!("could not raise WinINet connection limit: {error}"),
                );
            }
        }
        #[cfg(not(windows))]
        {
            let _ = state_root;
        }
    }

    fn start_hosts_ticker(&self, manager: Arc<HostsManager>) {
        let ticker = Arc::new(HostsTicker::new(
            manager,
            clock::system(),
            self.console.clone(),
            self.log.clone(),
        ));
        put(&self.parts.hosts_ticker, ticker.start(hosts::TICK_INTERVAL));
    }

    fn start_terminal(
        &self,
        settings: Arc<Store>,
        stats: Arc<Stats>,
        mesh: MeshClient,
        state_root: &Path,
        repair: Action,
        update_check: UpdateCheck,
    ) {
        let stdin_tty = io::stdin().is_terminal();
        let services = Services {
            console: self.console.clone(),
            stats,
            settings,
            mesh_connected: Arc::new(move || mesh.is_connected()),
            repair,
            update_check,
            reports: self.reports.clone(),
            width: windows::console_width,
            animations_available: animations_allowed(
                crate::terminal::interactive::OutputSupport {
                    input_is_terminal: stdin_tty,
                    output_supported: self.console.style().color,
                },
                legacy::env_with_fallback("NO_ANIMATIONS").as_deref(),
            ),
            now: SystemTime::now,
        };
        let history = HistoryStore::new(&state_root.join("terminal"));
        let terminal = Arc::new(Terminal::new(services, history));
        put(&self.parts.terminal, std::sync::Arc::clone(&terminal));
        if terminal_interactive() {
            terminal.start();
        }
    }

    fn update_prompter(
        &self,
        settings: &Arc<Store>,
        gate: &update::UpdateGate,
    ) -> update::Prompter {
        let console = self.console.clone();
        update::Prompter {
            settings: Arc::clone(settings),
            gate: gate.clone(),
            flight: update::CheckFlight::default(),
            install_dir: self.install_dir.clone(),
            spawn: update::spawn_detached,
            current: self.build.version.clone(),
            interactive: cfg!(windows) && terminal_interactive(),
            closing: self.life.closing.clone(),
            console: self.console.clone(),
            prompt: Arc::new(move |release, current, closing| {
                update_dialog::ask(release, current, closing, &console)
            }),
        }
    }

    fn reports_prompter(&self, settings: &Arc<Store>) -> reports_prompt::ReportsPrompter {
        let console = self.console.clone();
        reports_prompt::ReportsPrompter {
            settings: Arc::clone(settings),
            switch: self.reports.clone(),
            interactive: terminal_interactive(),
            closing: self.life.closing.clone(),
            console: self.console.clone(),
            prompt: Arc::new(move |closing| reports_dialog::ask(closing, &console)),
        }
    }
}

fn terminal_interactive() -> bool {
    interactive_allowed(
        crate::terminal::interactive::OutputSupport {
            input_is_terminal: io::stdin().is_terminal(),
            output_supported: io::stdout().is_terminal(),
        },
        legacy::env_with_fallback("NO_INTERACTIVE_TERMINAL").as_deref(),
    )
}

mod lifecycle;
mod permission;
mod relay_setup;
mod repair;
#[cfg(windows)]
mod session_end;
mod startup;

#[cfg(test)]
mod tests;
