//! Supervisor for nested `niri` workspaces.
//!
//! A nested workspace is a second desktop session in a window on the host
//! desktop. It is not a sandbox: its programs run as the same user, with the
//! same files and network, and with the environment of the user's graphical
//! session, so all installed software is available. What a workspace has for
//! itself is its session state:
//! - a `niri` compositor (`Backend::Winit`) with its own Wayland and IPC sockets and its own input seat,
//! - a private session `dbus-daemon` and AT-SPI2 bus,
//! - a `sketch-control-panel --nested-workspace` daemon with its own lease and pill,
//! - optional PipeWire / PulseAudio socket passthrough, and
//! - a separate browser profile.
//!
//! One workspace owns two directories from the moment its id is allocated until
//! it is closed: `$XDG_RUNTIME_DIR/sketch-control-panel/nested-<N>` (sockets and
//! configuration) and `$XDG_CACHE_HOME/sketch-control-panel/nested/nested-<N>`
//! (logs and the temporary browser profile). Every program of the workspace has
//! the first one as its `XDG_RUNTIME_DIR`; this is how leftover programs are found.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use sketch_core::{
    BrowserProfileMode, DaemonSnapshot, IpcClient, IpcRequest, NestedWorkspaceInfo,
    NestedWorkspaceSpec, SessionCapabilities,
};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

/// Time a workspace stays open after its lease stopped. A new approval from the
/// same agent renews the lease in this time and keeps the open programs.
pub const IDLE_GRACE: Duration = Duration::from_secs(10 * 60);
/// [`NestedWorkspaceSupervisor::supervise`] runs once a second and reads the
/// leases on every fifth run.
const LEASE_POLL_EVERY: u64 = 5;
const SUPERVISOR_PID_FILE: &str = "supervisor.pid";
const LOG_TAIL_BYTES: usize = 2000;

/// Environment variables of this process that are not valid in another session.
const SESSION_BOUND_VARS: &[&str] = &[
    "NIRI_SOCKET",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "SKETCH_SOCKET",
    "SKETCH_NESTED_WORKSPACE_ID",
    // Set by the service manager for this process only.
    "NOTIFY_SOCKET",
    "NOTIFY_FD",
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "SYSTEMD_EXEC_PID",
    "MANAGERPID",
];

const CHROMIUM_BROWSERS: &[&str] = &[
    "chromium",
    "chromium-browser",
    "ungoogled-chromium",
    "google-chrome",
    "google-chrome-stable",
    "brave",
    "brave-browser",
    "vivaldi",
    "microsoft-edge",
    "microsoft-edge-stable",
];

const FIREFOX_BROWSERS: &[&str] = &[
    "firefox",
    "firefox-esr",
    "librewolf",
    "zen",
    "zen-browser",
    "zen-beta",
    "zen-twilight",
    "floorp",
    "waterfox",
    "mullvad-browser",
];

/// What the supervisor did by itself in one [`NestedWorkspaceSupervisor::supervise`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NestedEvent {
    /// The operator closed the workspace window.
    WindowClosed(String),
    /// The lease was stopped for [`IDLE_GRACE`], so the workspace was closed.
    IdleClosed(String),
}

struct WorkspaceDirs {
    runtime: PathBuf,
    cache: PathBuf,
}

impl WorkspaceDirs {
    fn remove(&self) {
        let _ = fs::remove_dir_all(&self.runtime);
        let _ = fs::remove_dir_all(&self.cache);
    }

    fn log_tail(&self, name: &str) -> String {
        let raw = fs::read(self.cache.join(name)).unwrap_or_default();
        let start = raw.len().saturating_sub(LOG_TAIL_BYTES);
        String::from_utf8_lossy(&raw[start..]).trim().to_owned()
    }
}

/// The processes and directories of one workspace, also while it starts.
struct WorkspaceProcesses {
    dirs: WorkspaceDirs,
    dbus: Option<Child>,
    atspi_launcher: Option<Child>,
    atspi_registry: Option<Child>,
    niri: Option<Child>,
    panel: Option<Child>,
}

impl WorkspaceProcesses {
    fn new(dirs: WorkspaceDirs) -> Self {
        Self {
            dirs,
            dbus: None,
            atspi_launcher: None,
            atspi_registry: None,
            niri: None,
            panel: None,
        }
    }

    fn children(&mut self) -> impl Iterator<Item = &mut Child> {
        // The order in which the processes stop.
        [
            &mut self.panel,
            &mut self.niri,
            &mut self.atspi_registry,
            &mut self.atspi_launcher,
            &mut self.dbus,
        ]
        .into_iter()
        .flatten()
    }

    /// Stops the lease, every process of the workspace and removes its directories.
    async fn close(&mut self) {
        let daemon = IpcClient::new(daemon_socket_in(&self.dirs.runtime));
        let _ = tokio::time::timeout(
            Duration::from_millis(250),
            daemon.send(&IpcRequest::StopSession),
        )
        .await;
        for child in self.children() {
            let _ = child.kill().await;
        }
        terminate_session_processes(&self.dirs.runtime).await;
        self.dirs.remove();
    }
}

impl Drop for WorkspaceProcesses {
    fn drop(&mut self) {
        for child in self.children() {
            let _ = child.start_kill();
        }
        self.dirs.remove();
    }
}

struct ManagedNestedWorkspace {
    info: NestedWorkspaceInfo,
    processes: WorkspaceProcesses,
    /// The persistent browser profile that this workspace uses, if any.
    named_profile: Option<PathBuf>,
    /// When the supervisor first saw the lease stopped.
    stopped_since: Option<Instant>,
}

enum Slot {
    /// The id and directories are taken; the processes are starting.
    Starting {
        named_profile: Option<PathBuf>,
    },
    Running(Box<ManagedNestedWorkspace>),
}

impl Slot {
    fn named_profile(&self) -> Option<&Path> {
        match self {
            Self::Starting { named_profile } => named_profile.as_deref(),
            Self::Running(ws) => ws.named_profile.as_deref(),
        }
    }
}

/// Programs that a workspace needs, found in the session environment.
pub struct LaunchTools {
    pub niri: PathBuf,
    pub dbus_daemon: PathBuf,
    pub xwayland_satellite: Option<PathBuf>,
}

/// Supervises concurrent nested `niri` workspaces spawned by the host daemon.
#[derive(Default)]
pub struct NestedWorkspaceSupervisor {
    slots: Mutex<BTreeMap<String, Slot>>,
    supervise_runs: AtomicU64,
}

impl NestedWorkspaceSupervisor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Launches a new nested `niri` workspace, starts its inner control panel daemon
    /// and layer-shell pill, and activates the initial lease inside it.
    pub async fn start_workspace(
        &self,
        duration_secs: Option<u64>,
        mut capabilities: SessionCapabilities,
        reason: Option<String>,
        spec: NestedWorkspaceSpec,
    ) -> anyhow::Result<NestedWorkspaceInfo> {
        // A window id of the host compositor has no meaning in the nested one.
        capabilities.pinned_window_id = None;

        let host_env = sketch_core::env::discover_desktop_env();
        let host_wl = host_env
            .wayland_display
            .as_deref()
            .context("cannot start nested `niri`: host `WAYLAND_DISPLAY` is not available")?;
        let host_wl_path = if Path::new(host_wl).is_absolute() {
            PathBuf::from(host_wl)
        } else {
            host_env.runtime_dir.join(host_wl)
        };
        if !is_socket(&host_wl_path) {
            bail!(
                "host Wayland socket {} does not exist",
                host_wl_path.display()
            );
        }

        let session_env = sketch_core::env::session_environment().await;
        let program_env = program_environment(std::env::vars_os(), session_env);
        let tools = resolve_launch_tools(&program_env)?;
        let named_profile = named_profile_dir(&spec.browser_profile)?;

        let runtime_base = host_env.runtime_dir.join("sketch-control-panel");
        let cache_base = cache_base_dir(&runtime_base);
        self.reap_orphans_in(&runtime_base, &cache_base).await;
        let (session_id, dirs) = self
            .claim(&runtime_base, &cache_base, named_profile.clone())
            .await?;

        let mut processes = WorkspaceProcesses::new(dirs);
        let host = HostSession {
            wayland_socket: host_wl_path,
            runtime_dir: host_env.runtime_dir,
            niri_socket: host_env.niri_socket,
        };
        let launched = launch(
            &mut processes,
            &session_id,
            &host,
            &tools,
            program_env,
            &spec,
            named_profile.as_deref(),
        )
        .await;
        let started = match launched {
            Ok(mut info) => {
                let lease = IpcClient::new(PathBuf::from(&info.daemon_socket))
                    .call::<DaemonSnapshot>(&IpcRequest::StartSession {
                        duration_secs,
                        capabilities,
                        reason,
                    })
                    .await;
                match lease {
                    Ok(snap) => {
                        info.lease_status = snap.lease.status_name().into();
                        info.remaining_seconds = snap.remaining_seconds;
                        Ok(info)
                    }
                    Err(err) => Err(anyhow::anyhow!(
                        "failed starting lease on nested daemon: {}",
                        err.message
                    )),
                }
            }
            Err(err) => Err(err),
        };

        let mut slots = self.slots.lock().await;
        match started {
            Ok(info) => {
                slots.insert(
                    session_id,
                    Slot::Running(Box::new(ManagedNestedWorkspace {
                        info: info.clone(),
                        processes,
                        named_profile,
                        stopped_since: None,
                    })),
                );
                Ok(info)
            }
            Err(err) => {
                slots.remove(&session_id);
                drop(slots);
                let niri_log = processes.dirs.log_tail("niri.log");
                processes.close().await;
                if niri_log.is_empty() {
                    Err(err)
                } else {
                    Err(err.context(format!("nested `niri` log: {niri_log}")))
                }
            }
        }
    }

    /// Takes the first free `nested-<N>` id and creates its directories. The id
    /// is in `slots` before the directory exists, so [`Self::reap_orphans_in`]
    /// never sees a directory of this supervisor that it does not know.
    async fn claim(
        &self,
        runtime_base: &Path,
        cache_base: &Path,
        named_profile: Option<PathBuf>,
    ) -> anyhow::Result<(String, WorkspaceDirs)> {
        let mut slots = self.slots.lock().await;
        if let Some(profile) = &named_profile
            && let Some((holder, _)) = slots
                .iter()
                .find(|(_, slot)| slot.named_profile() == Some(profile.as_path()))
        {
            bail!(
                "browser profile `{}` is in use by nested workspace `{holder}`; stop that workspace or use a different profile name",
                profile.file_name().unwrap_or_default().to_string_lossy()
            );
        }

        fs::create_dir_all(runtime_base)
            .with_context(|| format!("cannot create {}", runtime_base.display()))?;
        let _ = fs::set_permissions(runtime_base, fs::Permissions::from_mode(0o700));

        let mut index = 0_u64;
        loop {
            index += 1;
            let session_id = format!("nested-{index}");
            if slots.contains_key(&session_id) {
                continue;
            }
            let runtime = runtime_base.join(&session_id);
            // `create` fails for a directory that exists: a workspace of another
            // supervisor, which keeps its id.
            match fs::DirBuilder::new().mode(0o700).create(&runtime) {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("cannot create {}", runtime.display()));
                }
            }
            let dirs = WorkspaceDirs {
                cache: cache_base.join(&session_id),
                runtime,
            };
            let prepared = fs::write(
                dirs.runtime.join(SUPERVISOR_PID_FILE),
                std::process::id().to_string(),
            )
            .and_then(|()| {
                // A cache directory with this name is from a session that ended.
                let _ = fs::remove_dir_all(&dirs.cache);
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&dirs.cache)
            });
            if let Err(err) = prepared {
                dirs.remove();
                return Err(err)
                    .with_context(|| format!("cannot prepare nested workspace `{session_id}`"));
            }
            slots.insert(session_id.clone(), Slot::Starting { named_profile });
            return Ok((session_id, dirs));
        }
    }

    /// Closes the workspaces that a supervisor left behind when it did not stop
    /// cleanly (for example after `SIGKILL`): their processes still run, but no
    /// control reaches them.
    pub async fn reap_orphans(&self) {
        let runtime_base = sketch_core::env::runtime_dir().join("sketch-control-panel");
        let cache_base = cache_base_dir(&runtime_base);
        self.reap_orphans_in(&runtime_base, &cache_base).await;
    }

    async fn reap_orphans_in(&self, runtime_base: &Path, cache_base: &Path) {
        let own: Vec<String> = self.slots.lock().await.keys().cloned().collect();
        for runtime in nested_dirs_in(runtime_base) {
            let Some(name) = runtime.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            if own.iter().any(|id| id == name) || supervisor_is_alive(&runtime) {
                continue;
            }
            tracing::warn!(
                workspace = name,
                "closing nested workspace without supervisor"
            );
            terminate_session_processes(&runtime).await;
            let _ = fs::remove_dir_all(&runtime);
            let _ = fs::remove_dir_all(cache_base.join(name));
        }
        // A cache directory without runtime directory is from a session that ended.
        for cache in nested_dirs_in(cache_base) {
            if let Some(name) = cache.file_name()
                && !runtime_base.join(name).exists()
            {
                let _ = fs::remove_dir_all(&cache);
            }
        }
    }

    /// Does the periodic work: removes workspaces whose window was closed and
    /// workspaces whose lease was stopped for [`IDLE_GRACE`].
    pub async fn supervise(&self) -> Vec<NestedEvent> {
        let run = self.supervise_runs.fetch_add(1, Ordering::Relaxed);
        if run.is_multiple_of(LEASE_POLL_EVERY) {
            self.refresh_leases().await;
        }

        let mut closed = Vec::new();
        {
            let mut slots = self.slots.lock().await;
            let ids: Vec<String> = slots.keys().cloned().collect();
            for id in ids {
                let Some(Slot::Running(ws)) = slots.get_mut(&id) else {
                    continue;
                };
                let window_closed = match ws.processes.niri.as_mut() {
                    Some(niri) => !matches!(niri.try_wait(), Ok(None)),
                    None => true,
                };
                let idle = ws.stopped_since.is_some_and(|t| t.elapsed() >= IDLE_GRACE);
                if !window_closed && !idle {
                    continue;
                }
                if let Some(Slot::Running(ws)) = slots.remove(&id) {
                    let event = if window_closed {
                        NestedEvent::WindowClosed(id)
                    } else {
                        NestedEvent::IdleClosed(id)
                    };
                    closed.push((event, ws));
                }
            }
        }

        let mut events = Vec::with_capacity(closed.len());
        for (event, mut ws) in closed {
            ws.processes.close().await;
            events.push(event);
        }
        events
    }

    /// Reads the lease of every running workspace from its daemon.
    async fn refresh_leases(&self) {
        let sockets: Vec<(String, PathBuf)> = self
            .slots
            .lock()
            .await
            .iter()
            .filter_map(|(id, slot)| match slot {
                Slot::Running(ws) => Some((id.clone(), PathBuf::from(&ws.info.daemon_socket))),
                Slot::Starting { .. } => None,
            })
            .collect();

        let mut leases = Vec::with_capacity(sockets.len());
        for (id, socket) in sockets {
            if let Ok(Ok(snap)) = tokio::time::timeout(
                Duration::from_millis(250),
                IpcClient::new(socket).call::<DaemonSnapshot>(&IpcRequest::GetSnapshot),
            )
            .await
            {
                leases.push((id, snap));
            }
        }

        let mut slots = self.slots.lock().await;
        for (id, snap) in leases {
            if let Some(Slot::Running(ws)) = slots.get_mut(&id) {
                ws.info.lease_status = snap.lease.status_name().into();
                ws.info.remaining_seconds = snap.remaining_seconds;
                if matches!(snap.lease, sketch_core::LeaseState::Stopped) {
                    ws.stopped_since.get_or_insert_with(Instant::now);
                } else {
                    ws.stopped_since = None;
                }
            }
        }
    }

    /// Lists the running workspaces with the current state of their leases.
    pub async fn list(&self) -> Vec<NestedWorkspaceInfo> {
        self.refresh_leases().await;
        self.slots
            .lock()
            .await
            .values()
            .filter_map(|slot| match slot {
                Slot::Running(ws) => Some(ws.info.clone()),
                Slot::Starting { .. } => None,
            })
            .collect()
    }

    /// Starts a new lease in a workspace that is still running, which keeps its
    /// open programs. Returns `None` when `session_id` is not running.
    pub async fn renew_workspace(
        &self,
        session_id: &str,
        duration_secs: Option<u64>,
        mut capabilities: SessionCapabilities,
        reason: Option<String>,
    ) -> anyhow::Result<Option<NestedWorkspaceInfo>> {
        capabilities.pinned_window_id = None;
        let Ok(socket) = self.lookup_socket(session_id).await else {
            return Ok(None);
        };
        let snap: DaemonSnapshot = IpcClient::new(socket)
            .call(&IpcRequest::StartSession {
                duration_secs,
                capabilities,
                reason,
            })
            .await
            .map_err(|e| {
                anyhow::anyhow!("cannot renew the lease of `{session_id}`: {}", e.message)
            })?;

        let mut slots = self.slots.lock().await;
        let Some(Slot::Running(ws)) = slots.get_mut(session_id) else {
            return Ok(None);
        };
        ws.info.lease_status = snap.lease.status_name().into();
        ws.info.remaining_seconds = snap.remaining_seconds;
        ws.stopped_since = None;
        Ok(Some(ws.info.clone()))
    }

    pub async fn pause_workspace(&self, session_id: &str) -> anyhow::Result<()> {
        let sock = self.lookup_socket(session_id).await?;
        let client = IpcClient::new(sock);
        let _: DaemonSnapshot = client
            .call(&IpcRequest::PauseSession)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        Ok(())
    }

    pub async fn resume_workspace(&self, session_id: &str) -> anyhow::Result<()> {
        let sock = self.lookup_socket(session_id).await?;
        let client = IpcClient::new(sock);
        let _: DaemonSnapshot = client
            .call(&IpcRequest::ResumeSession)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        Ok(())
    }

    /// Closes a running workspace: its lease, its programs and its directories.
    /// Returns `false` when `session_id` is not running.
    pub async fn stop_workspace(&self, session_id: &str) -> bool {
        let removed = {
            let mut slots = self.slots.lock().await;
            match slots.get(session_id) {
                Some(Slot::Running(_)) => slots.remove(session_id),
                _ => None,
            }
        };
        match removed {
            Some(Slot::Running(mut ws)) => {
                ws.processes.close().await;
                true
            }
            _ => false,
        }
    }

    pub async fn shutdown_all(&self) {
        let all = std::mem::take(&mut *self.slots.lock().await);
        for slot in all.into_values() {
            if let Slot::Running(mut ws) = slot {
                ws.processes.close().await;
            }
        }
    }

    async fn lookup_socket(&self, session_id: &str) -> anyhow::Result<PathBuf> {
        match self.slots.lock().await.get(session_id) {
            Some(Slot::Running(ws)) => Ok(PathBuf::from(&ws.info.daemon_socket)),
            Some(Slot::Starting { .. }) => {
                bail!("nested workspace `{session_id}` is still starting")
            }
            None => bail!("unknown nested workspace `{session_id}`"),
        }
    }
}

/// The host desktop session that shows the workspace window.
struct HostSession {
    wayland_socket: PathBuf,
    runtime_dir: PathBuf,
    niri_socket: Option<PathBuf>,
}

/// Starts the processes of a workspace in `processes` and waits until its
/// daemon answers. On an error the caller closes `processes`.
async fn launch(
    processes: &mut WorkspaceProcesses,
    session_id: &str,
    host: &HostSession,
    tools: &LaunchTools,
    mut program_env: BTreeMap<OsString, OsString>,
    spec: &NestedWorkspaceSpec,
    named_profile: Option<&Path>,
) -> anyhow::Result<NestedWorkspaceInfo> {
    let nested_dir = processes.dirs.runtime.clone();
    let cache_dir = processes.dirs.cache.clone();

    let audio_enabled = spec.enable_audio.unwrap_or(true);
    if audio_enabled {
        setup_audio_symlinks(&host.runtime_dir, &nested_dir);
    }

    let profile_dir = match named_profile {
        Some(dir) => dir.to_owned(),
        None => cache_dir.join("browser-profiles"),
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&profile_dir)
        .with_context(|| {
            format!(
                "cannot create browser profile directory {}",
                profile_dir.display()
            )
        })?;

    let session_path = program_env
        .get(OsStr::new("PATH"))
        .cloned()
        .unwrap_or_default();
    let shim_bin_dir = nested_dir.join("bin");
    setup_browser_shims(&shim_bin_dir, &profile_dir, &session_path)?;
    let nested_path = std::env::join_paths(
        std::iter::once(shim_bin_dir).chain(std::env::split_paths(&session_path)),
    )
    .context("cannot construct PATH for the nested workspace")?;

    let dbus_sock = nested_dir.join("bus");
    let dbus_address = format!("unix:path={}", dbus_sock.display());
    program_env.insert("PATH".into(), nested_path);
    program_env.insert("XDG_RUNTIME_DIR".into(), nested_dir.clone().into());
    program_env.insert(
        "DBUS_SESSION_BUS_ADDRESS".into(),
        dbus_address.clone().into(),
    );
    program_env.insert("QT_LINUX_ACCESSIBILITY_ALWAYS_ON".into(), "1".into());
    program_env.insert("ACCESSIBILITY_ENABLED".into(), "1".into());

    let config_path = nested_dir.join("config.kdl");
    fs::write(
        &config_path,
        generate_nested_niri_kdl(tools.xwayland_satellite.as_deref()),
    )
    .with_context(|| format!("cannot write {}", config_path.display()))?;

    // 1. The session D-Bus daemon of the workspace.
    let dbus_child = processes.dbus.insert(
        Command::new(&tools.dbus_daemon)
            .arg("--session")
            .arg("--nofork")
            .arg("--nopidfile")
            .arg(format!("--address={dbus_address}"))
            .env("XDG_RUNTIME_DIR", &nested_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log_file(&cache_dir, "dbus.log"))
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("cannot start {}", tools.dbus_daemon.display()))?,
    );
    wait_for_socket(&dbus_sock, dbus_child, Duration::from_secs(3))
        .await
        .context("nested session dbus-daemon failed to start")?;

    // 1b. Start the AT-SPI2 bus and registry now, so that `org.a11y.atspi.Registry`
    // has an owner also on `dbus-broker` systems without `org.freedesktop.systemd1`.
    (processes.atspi_launcher, processes.atspi_registry) =
        spawn_nested_atspi_daemons(&nested_dir, &dbus_address).await;

    // 2. The nested `niri` (`Backend::Winit`): a client of the host compositor
    // that serves its own sockets in `nested_dir`. Its environment is the
    // environment of every program in the workspace.
    let (prev_host_focus, prev_host_win_ids) = match sketch_wayland::niri::query_state(0).await {
        Ok(s) => (
            s.focused_window.map(|w| w.id),
            s.windows.into_iter().map(|w| w.id).collect::<Vec<_>>(),
        ),
        Err(_) => (None, Vec::new()),
    };
    let niri_child = processes.niri.insert(
        Command::new(&tools.niri)
            .arg("-c")
            .arg(&config_path)
            .env_clear()
            .envs(&program_env)
            .env("WAYLAND_DISPLAY", &host.wayland_socket)
            .env("vblank_mode", "0")
            .env("NIRI_DISABLE_SYSTEM_MANAGER_NOTIFY", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log_file(&cache_dir, "niri.log"))
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("cannot start {}", tools.niri.display()))?,
    );
    let compositor_pid = niri_child.id().unwrap_or(0);
    let (wayland_display, niri_socket) =
        wait_for_nested_niri(&nested_dir, niri_child, Duration::from_secs(6)).await?;

    let x11_display = match tools.xwayland_satellite {
        Some(_) => wait_for_x11_display(compositor_pid).await,
        None => None,
    };

    // 3. The control panel daemon of the workspace (`sketchctl headless` when
    // there is no panel binary).
    let daemon_socket = daemon_socket_in(&nested_dir);
    let panel_child = processes.panel.insert(spawn_nested_panel_daemon(
        session_id,
        &daemon_socket,
        &nested_dir,
        &wayland_display,
        &niri_socket,
        &dbus_address,
    )?);
    let nested_client = IpcClient::new(daemon_socket.clone());
    let mut ready = false;
    for _ in 0..50 {
        if nested_client.is_alive().await {
            ready = true;
            break;
        }
        if let Ok(Some(status)) = panel_child.try_wait() {
            bail!("nested control panel exited early with {status}");
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    if !ready {
        bail!(
            "nested control panel daemon at {} did not become ready within 4s",
            daemon_socket.display()
        );
    }

    if compositor_pid > 0 {
        let host_niri = HostNiri {
            bin: &tools.niri,
            socket: host.niri_socket.as_deref(),
        };
        let outer_id = wait_for_outer_host_window(
            compositor_pid as i32,
            &prev_host_win_ids,
            Duration::from_millis(800),
        )
        .await;
        if let (Some(win_id), Some([w, h])) = (outer_id, spec.size)
            && w >= 320
            && h >= 240
        {
            host_niri.resize_window(win_id, w, h).await;
        }
        if let Some(prev_id) = prev_host_focus {
            host_niri.focus_window(prev_id).await;
        }
    }

    Ok(NestedWorkspaceInfo {
        session_id: session_id.to_owned(),
        label: spec.label.clone(),
        compositor_pid,
        daemon_socket: daemon_socket.to_string_lossy().into_owned(),
        xdg_runtime_dir: nested_dir.to_string_lossy().into_owned(),
        wayland_display,
        niri_socket: niri_socket.to_string_lossy().into_owned(),
        dbus_address,
        x11_display,
        audio_enabled,
        browser_profile_dir: profile_dir.to_string_lossy().into_owned(),
        lease_status: "stopped".into(),
        remaining_seconds: None,
    })
}

/// Builds the environment for the compositor of a nested workspace, and so for
/// the programs in it: the environment of the user's graphical session
/// (`session`), so that all installed software is available as on the host
/// desktop. Variables that `session` does not define come from this process
/// (`own`), without the entries that the package wrapper added for the panel's
/// own use and without variables that are valid for this process only.
///
/// This function is the one place that decides what a nested program can see. A
/// restricted mode (for example `bubblewrap`) belongs here and in [`launch`].
pub fn program_environment(
    own: impl IntoIterator<Item = (OsString, OsString)>,
    session: Option<Vec<(String, String)>>,
) -> BTreeMap<OsString, OsString> {
    let mut env: BTreeMap<OsString, OsString> = own.into_iter().collect();

    // The wrapper records what it put in front of these two lists.
    for (list, record) in [
        ("PATH", "SKETCH_WRAPPER_PATH"),
        ("LD_LIBRARY_PATH", "SKETCH_WRAPPER_LD_LIBRARY_PATH"),
    ] {
        let Some(added) = env.remove(OsStr::new(record)) else {
            continue;
        };
        let added: Vec<PathBuf> = std::env::split_paths(&added).collect();
        let kept: Vec<PathBuf> = env
            .get(OsStr::new(list))
            .map(|value| std::env::split_paths(value).collect())
            .unwrap_or_default();
        let kept = kept.into_iter().filter(|entry| !added.contains(entry));
        match std::env::join_paths(kept) {
            Ok(value) if !value.is_empty() => env.insert(list.into(), value),
            _ => env.remove(OsStr::new(list)),
        };
    }

    for (key, value) in session.into_iter().flatten() {
        if key == "PATH" {
            // The session order comes first; directories that only this process has stay available.
            let mut merged: Vec<PathBuf> = std::env::split_paths(&value).collect();
            if let Some(own_path) = env.get(OsStr::new("PATH")) {
                for entry in std::env::split_paths(own_path) {
                    if !merged.contains(&entry) {
                        merged.push(entry);
                    }
                }
            }
            if let Ok(joined) = std::env::join_paths(merged) {
                env.insert("PATH".into(), joined);
            }
        } else {
            env.insert(key.into(), value.into());
        }
    }

    for key in SESSION_BOUND_VARS {
        env.remove(OsStr::new(key));
    }
    env
}

/// Finds the programs that a nested workspace needs. Each one comes from its
/// `SKETCH_*_BIN` variable, then from the `PATH` of `program_env` (the session
/// `PATH`, also when this process runs as a service with a minimal one), then
/// from the copy that is packaged with the panel. Thus the workspace uses the
/// compositor of the session when there is one.
pub fn resolve_launch_tools(
    program_env: &BTreeMap<OsString, OsString>,
) -> anyhow::Result<LaunchTools> {
    let path = program_env
        .get(OsStr::new("PATH"))
        .cloned()
        .unwrap_or_default();
    Ok(LaunchTools {
        niri: resolve_tool(
            "SKETCH_NIRI_BIN",
            "niri",
            &path,
            option_env!("SKETCH_COMPILED_NIRI"),
        )?,
        dbus_daemon: resolve_tool(
            "SKETCH_DBUS_DAEMON_BIN",
            "dbus-daemon",
            &path,
            option_env!("SKETCH_COMPILED_DBUS_DAEMON"),
        )?,
        xwayland_satellite: find_tool(
            "SKETCH_XWAYLAND_SATELLITE_BIN",
            "xwayland-satellite",
            &path,
            option_env!("SKETCH_COMPILED_XWAYLAND_SATELLITE"),
        )?,
    })
}

/// Finds the tools with the environment that [`NestedWorkspaceSupervisor::start_workspace`] uses.
pub async fn launch_tools() -> anyhow::Result<LaunchTools> {
    let session_env = sketch_core::env::session_environment().await;
    resolve_launch_tools(&program_environment(std::env::vars_os(), session_env))
}

fn daemon_socket_in(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("sketch-control-panel").join("daemon.sock")
}

/// Directory on disk for the logs and temporary browser profiles of all
/// workspaces. They can become large, and the runtime directory is in memory.
fn cache_base_dir(runtime_base: &Path) -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".cache"))
        })
        .map(|cache| cache.join("sketch-control-panel").join("nested"))
        .unwrap_or_else(|| runtime_base.join("nested-cache"))
}

fn nested_dirs_in(base: &Path) -> Vec<PathBuf> {
    fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(OsStr::to_str)
                .and_then(|name| name.strip_prefix("nested-"))
                .is_some_and(|index| index.parse::<u64>().is_ok())
        })
        .collect()
}

/// Returns `true` when the supervisor that created `runtime_dir` still runs.
fn supervisor_is_alive(runtime_dir: &Path) -> bool {
    fs::read_to_string(runtime_dir.join(SUPERVISOR_PID_FILE))
        .ok()
        .and_then(|raw| raw.trim().parse::<i32>().ok())
        .is_some_and(|pid| pid > 0 && kill(Pid::from_raw(pid), None).is_ok())
}

/// Lists the processes that were started in the session of `runtime_dir`.
fn session_pids(runtime_dir: &Path) -> Vec<Pid> {
    let wanted = [b"XDG_RUNTIME_DIR=", runtime_dir.as_os_str().as_bytes()].concat();
    let own = std::process::id();
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| pid != own)
        .filter(|pid| {
            fs::read(format!("/proc/{pid}/environ"))
                .is_ok_and(|environ| environ.split(|&b| b == 0).any(|var| var == wanted))
        })
        .filter_map(|pid| i32::try_from(pid).ok().map(Pid::from_raw))
        .collect()
}

/// Stops every process of the session of `runtime_dir`, such as a browser that
/// continues to run after its compositor stopped.
async fn terminate_session_processes(runtime_dir: &Path) {
    let pids = session_pids(runtime_dir);
    if pids.is_empty() {
        return;
    }
    for pid in pids {
        let _ = kill(pid, Signal::SIGTERM);
    }
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if session_pids(runtime_dir).is_empty() {
            return;
        }
    }
    for pid in session_pids(runtime_dir) {
        let _ = kill(pid, Signal::SIGKILL);
    }
}

/// Opens a log file for the error output of a child process. A pipe that
/// nobody reads would stop the child when it is full.
fn log_file(cache_dir: &Path, name: &str) -> Stdio {
    fs::File::create(cache_dir.join(name)).map_or_else(|_| Stdio::null(), Stdio::from)
}

/// Generates the minimal KDL configuration for nested `niri` instances.
pub fn generate_nested_niri_kdl(xwayland_satellite_path: Option<&Path>) -> String {
    let xwayland_block = match xwayland_satellite_path.and_then(|p| p.to_str()) {
        Some(path) => format!(
            "xwayland-satellite {{\n    path \"{}\"\n}}\n",
            escape_kdl_str(path)
        ),
        None => "xwayland-satellite {\n    off\n}\n".into(),
    };

    format!(
        r#"// Auto-generated configuration for a sketch-control-panel nested niri workspace.
prefer-no-csd

hotkey-overlay {{
    skip-at-startup
}}

environment {{
    vblank_mode null
    QT_QPA_PLATFORM "wayland"
    GDK_BACKEND "wayland"
    QT_LINUX_ACCESSIBILITY_ALWAYS_ON "1"
    ACCESSIBILITY_ENABLED "1"
}}

{xwayland_block}
layer-rule {{
    match namespace="^sketch-control-panel-overlay$"
    block-out-from "screencast"
    shadow {{
        off
    }}
}}

binds {{
    Mod+Q {{ close-window; }}
    Mod+F {{ maximize-column; }}
    Mod+Shift+F {{ fullscreen-window; }}
    Mod+Left {{ focus-column-left; }}
    Mod+Right {{ focus-column-right; }}
    Mod+1 {{ focus-workspace 1; }}
    Mod+2 {{ focus-workspace 2; }}
    Mod+3 {{ focus-workspace 3; }}
    Mod+4 {{ focus-workspace 4; }}
    Mod+5 {{ focus-workspace 5; }}
}}
"#
    )
}

fn escape_kdl_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn setup_audio_symlinks(host_runtime_dir: &Path, nested_dir: &Path) {
    let pw = host_runtime_dir.join("pipewire-0");
    if pw.exists() {
        let _ = symlink(&pw, nested_dir.join("pipewire-0"));
    }
    let pulse_native = host_runtime_dir.join("pulse").join("native");
    if pulse_native.exists() {
        let nested_pulse = nested_dir.join("pulse");
        if fs::create_dir_all(&nested_pulse).is_ok() {
            let _ = fs::set_permissions(&nested_pulse, fs::Permissions::from_mode(0o700));
            let _ = symlink(&pulse_native, nested_pulse.join("native"));
        }
    }
}

/// Returns the directory of a persistent browser profile, or `None` for a
/// temporary profile, which is in the cache directory of the workspace.
fn named_profile_dir(mode: &BrowserProfileMode) -> anyhow::Result<Option<PathBuf>> {
    let BrowserProfileMode::Named { name } = mode else {
        return Ok(None);
    };
    let clean: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if clean.is_empty() {
        bail!("named browser profile must contain alphanumeric characters");
    }
    let data_base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join("share"))
        })
        .context("a named browser profile needs `XDG_DATA_HOME` or `HOME`")?;
    Ok(Some(
        data_base
            .join("sketch-control-panel")
            .join("profiles")
            .join(clean),
    ))
}

/// Writes one launcher per installed browser into `shim_dir`. The launcher
/// starts the browser from `search_path` with its profile under `profile_root`,
/// so that it does not join the browser process of another session.
fn setup_browser_shims(
    shim_dir: &Path,
    profile_root: &Path,
    search_path: &OsStr,
) -> anyhow::Result<()> {
    fs::create_dir_all(shim_dir)
        .with_context(|| format!("cannot create {}", shim_dir.display()))?;
    fs::set_permissions(shim_dir, fs::Permissions::from_mode(0o700))?;

    let find_real = |name: &str| sketch_core::env::find_program_in(name, search_path);

    for &browser in CHROMIUM_BROWSERS {
        if let Some(real_bin) = find_real(browser) {
            let prof = profile_root.join(browser);
            let script = format!(
                "#!/bin/sh\nhas_udd=0\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    --user-data-dir|--user-data-dir=*) has_udd=1 ;;\n  esac\ndone\nmkdir -p '{}'\nif [ \"$has_udd\" -eq 0 ]; then\n  exec '{}' --ozone-platform=wayland '--user-data-dir={}' \"$@\"\nelse\n  exec '{}' --ozone-platform=wayland \"$@\"\nfi\n",
                shell_single_quote(&prof.to_string_lossy()),
                shell_single_quote(&real_bin.to_string_lossy()),
                shell_single_quote(&prof.to_string_lossy()),
                shell_single_quote(&real_bin.to_string_lossy()),
            );
            write_executable(&shim_dir.join(browser), &script)?;
        }
    }

    for &browser in FIREFOX_BROWSERS {
        if let Some(real_bin) = find_real(browser) {
            let prof = profile_root.join(browser);
            let script = format!(
                "#!/bin/sh\nexport MOZ_ENABLE_WAYLAND=1\nexport MOZ_NO_REMOTE=1\nhas_prof=0\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    -profile|-P|--profile) has_prof=1 ;;\n  esac\ndone\nmkdir -p '{}'\nif [ \"$has_prof\" -eq 0 ]; then\n  exec '{}' --new-instance -profile '{}' \"$@\"\nelse\n  exec '{}' \"$@\"\nfi\n",
                shell_single_quote(&prof.to_string_lossy()),
                shell_single_quote(&real_bin.to_string_lossy()),
                shell_single_quote(&prof.to_string_lossy()),
                shell_single_quote(&real_bin.to_string_lossy()),
            );
            write_executable(&shim_dir.join(browser), &script)?;
        }
    }

    Ok(())
}

fn shell_single_quote(s: &str) -> String {
    s.replace('\'', "'\\''")
}

fn write_executable(path: &Path, content: &str) -> anyhow::Result<()> {
    fs::write(path, content).with_context(|| format!("cannot write {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// Starts the control panel daemon of a workspace. It is this program again,
/// so it keeps the environment of this process and gets only the session addresses.
fn spawn_nested_panel_daemon(
    session_id: &str,
    daemon_socket: &Path,
    nested_dir: &Path,
    wayland_display: &str,
    niri_socket: &Path,
    dbus_address: &str,
) -> anyhow::Result<Child> {
    let mut cmd = if let Some(gui_bin) = sketch_core::env::find_gui_binary() {
        let mut c = Command::new(gui_bin);
        c.arg("--nested-workspace")
            .arg(session_id)
            .arg("--minimized")
            .arg("--socket")
            .arg(daemon_socket);
        c
    } else if let Some(cli_bin) = find_sketchctl_binary() {
        let mut c = Command::new(cli_bin);
        c.arg("--socket").arg(daemon_socket).arg("headless");
        c
    } else {
        bail!("cannot locate `sketch-control-panel` or `sketchctl` binary to host nested daemon");
    };

    cmd.env("XDG_RUNTIME_DIR", nested_dir)
        .env("WAYLAND_DISPLAY", wayland_display)
        .env("NIRI_SOCKET", niri_socket)
        .env("DBUS_SESSION_BUS_ADDRESS", dbus_address)
        .env("SKETCH_NESTED_WORKSPACE_ID", session_id)
        .env_remove("DISPLAY")
        .env_remove("SKETCH_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("cannot spawn nested control panel daemon")
}

async fn spawn_nested_atspi_daemons(
    nested_dir: &Path,
    dbus_address: &str,
) -> (Option<Child>, Option<Child>) {
    let Some((launcher_bin, registryd_bin)) = discover_atspi_daemons() else {
        return (None, None);
    };

    let Ok(mut launcher) = Command::new(&launcher_bin)
        .arg("--launch-immediately")
        .env("XDG_RUNTIME_DIR", nested_dir)
        .env("DBUS_SESSION_BUS_ADDRESS", dbus_address)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    else {
        return (None, None);
    };

    let atspi_dir = nested_dir.join("at-spi");
    for _ in 0..25 {
        let has_sock = fs::read_dir(&atspi_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| is_socket(&e.path()));
        if has_sock {
            break;
        }
        if launcher.try_wait().ok().flatten().is_some() {
            return (None, None);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let registry = Command::new(&registryd_bin)
        .env("XDG_RUNTIME_DIR", nested_dir)
        .env("DBUS_SESSION_BUS_ADDRESS", dbus_address)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok();
    if registry.is_some() {
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    (Some(launcher), registry)
}

fn discover_atspi_daemons() -> Option<(PathBuf, PathBuf)> {
    let pair_from_launcher = |launcher: PathBuf| -> Option<(PathBuf, PathBuf)> {
        if !is_executable(&launcher) {
            return None;
        }
        let registry = std::env::var_os("SKETCH_ATSPI_REGISTRYD_BIN")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| option_env!("SKETCH_COMPILED_ATSPI_REGISTRYD").map(PathBuf::from))
            .filter(|p| is_executable(p))
            .or_else(|| launcher.parent().map(|d| d.join("at-spi2-registryd")))?;
        is_executable(&registry).then_some((launcher, registry))
    };

    if let Some(env_l) = std::env::var_os("SKETCH_ATSPI_LAUNCHER_BIN").filter(|v| !v.is_empty())
        && let Some(pair) = pair_from_launcher(PathBuf::from(env_l))
    {
        return Some(pair);
    }
    if let Some(comp_l) = option_env!("SKETCH_COMPILED_ATSPI_LAUNCHER")
        && let Some(pair) = pair_from_launcher(PathBuf::from(comp_l))
    {
        return Some(pair);
    }

    let mut share_dirs: Vec<PathBuf> = std::env::var_os("XDG_DATA_DIRS")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    for fallback in [
        "/run/current-system/sw/share",
        "/usr/share",
        "/usr/local/share",
    ] {
        share_dirs.push(PathBuf::from(fallback));
    }
    for dir in share_dirs {
        let svc = dir.join("dbus-1/services/org.a11y.Bus.service");
        if let Ok(raw) = fs::read_to_string(&svc) {
            for line in raw.lines() {
                if let Some(rest) = line.strip_prefix("Exec=")
                    && let Some(bin) = rest.split_whitespace().next()
                    && let Some(pair) = pair_from_launcher(PathBuf::from(bin))
                {
                    return Some(pair);
                }
            }
        }
    }

    for fixed in [
        "/usr/libexec/at-spi-bus-launcher",
        "/usr/lib/at-spi2-core/at-spi-bus-launcher",
    ] {
        if let Some(pair) = pair_from_launcher(PathBuf::from(fixed)) {
            return Some(pair);
        }
    }
    None
}

fn find_sketchctl_binary() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if exe.file_name().and_then(|n| n.to_str()) == Some("sketchctl") {
            return Some(exe);
        }
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("sketchctl");
            if is_executable(&sibling) {
                return Some(sibling);
            }
        }
    }
    sketch_core::env::find_program_on_path("sketchctl")
}

async fn wait_for_socket(sock: &Path, child: &mut Child, limit: Duration) -> anyhow::Result<()> {
    let steps = (limit.as_millis() / 30).max(1);
    for _ in 0..steps {
        if is_socket(sock) {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            bail!("process exited early with {status}");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    bail!(
        "socket {} did not appear within {:?}",
        sock.display(),
        limit
    )
}

async fn wait_for_nested_niri(
    nested_dir: &Path,
    child: &mut Child,
    limit: Duration,
) -> anyhow::Result<(String, PathBuf)> {
    let steps = (limit.as_millis() / 40).max(1);
    for _ in 0..steps {
        if let Ok(Some(status)) = child.try_wait() {
            bail!("nested `niri` exited early with {status}");
        }
        if let Some((wl, niri_sock)) = find_nested_sockets(nested_dir)
            && sketch_wayland::niri::query_state_at(&niri_sock, 0)
                .await
                .is_ok()
        {
            return Ok((wl, niri_sock));
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    bail!(
        "nested `niri` sockets did not become ready in {}",
        nested_dir.display()
    )
}

fn find_nested_sockets(nested_dir: &Path) -> Option<(String, PathBuf)> {
    let entries: Vec<_> = fs::read_dir(nested_dir).ok()?.flatten().collect();
    let wl = entries.iter().find_map(|e| {
        let name = e.file_name().into_string().ok()?;
        (name.starts_with("wayland-") && !name.ends_with(".lock") && is_socket(&e.path()))
            .then_some(name)
    })?;
    let prefix = format!("niri.{wl}.");
    let niri_sock = entries.iter().find_map(|e| {
        let name = e.file_name().into_string().ok()?;
        (name.starts_with(&prefix) && name.ends_with(".sock") && is_socket(&e.path()))
            .then(|| e.path())
    })?;
    Some((wl, niri_sock))
}

async fn wait_for_outer_host_window(
    compositor_pid: i32,
    prev_ids: &[u64],
    limit: Duration,
) -> Option<u64> {
    let steps = (limit.as_millis() / 25).max(1);
    for _ in 0..steps {
        if let Ok(host_state) = sketch_wayland::niri::query_state(0).await
            && let Some(win) = host_state.windows.iter().find(|w| {
                w.pid == Some(compositor_pid)
                    || (!prev_ids.contains(&w.id)
                        && w.app_id
                            .as_deref()
                            .is_some_and(|a| a.eq_ignore_ascii_case("niri")))
            })
        {
            return Some(win.id);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    None
}

/// `niri msg` on the host compositor.
struct HostNiri<'a> {
    bin: &'a Path,
    socket: Option<&'a Path>,
}

impl HostNiri<'_> {
    async fn action(&self, args: &[&str]) {
        let mut cmd = Command::new(self.bin);
        cmd.args(["msg", "action"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(socket) = self.socket {
            cmd.env("NIRI_SOCKET", socket);
        }
        let _ = cmd.status().await;
    }

    async fn focus_window(&self, window_id: u64) {
        self.action(&["focus-window", "--id", &window_id.to_string()])
            .await;
    }

    async fn resize_window(&self, window_id: u64, width: u32, height: u32) {
        let id = window_id.to_string();
        self.action(&["set-window-width", "--id", &id, &width.to_string()])
            .await;
        self.action(&["set-window-height", "--id", &id, &height.to_string()])
            .await;
    }
}

/// Waits a short time for the X11 display that `niri` opens for xwayland-satellite.
async fn wait_for_x11_display(compositor_pid: u32) -> Option<String> {
    for _ in 0..20 {
        if let Some(display) = x11_display_of(compositor_pid) {
            return Some(display);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

/// Finds the X11 display on which process `pid` listens. `niri` sets `DISPLAY`
/// only for the programs that it starts, so the sockets that it holds are the
/// source: `/proc/<pid>/fd` gives their inodes and `/proc/net/unix` their paths.
fn x11_display_of(pid: u32) -> Option<String> {
    let held: Vec<String> = fs::read_dir(format!("/proc/{pid}/fd"))
        .ok()?
        .flatten()
        .filter_map(|fd| fs::read_link(fd.path()).ok())
        .filter_map(|target| {
            let inode = target
                .to_str()?
                .strip_prefix("socket:[")?
                .strip_suffix(']')?;
            Some(inode.to_owned())
        })
        .collect();
    x11_display_in(&fs::read_to_string("/proc/net/unix").ok()?, &held)
}

/// Finds in the `/proc/net/unix` table an X11 socket whose inode is in `held`.
fn x11_display_in(unix_table: &str, held: &[String]) -> Option<String> {
    unix_table.lines().find_map(|line| {
        // Columns: Num RefCount Protocol Flags Type St Inode Path
        let mut columns = line.split_whitespace().skip(6);
        let inode = columns.next()?;
        let number = columns
            .next()?
            .trim_start_matches('@')
            .strip_prefix("/tmp/.X11-unix/X")?;
        (number.parse::<u32>().is_ok() && held.iter().any(|h| h == inode))
            .then(|| format!(":{number}"))
    })
}

/// Finds a program: the path in `env_var`, then `name` on `search_path`, then
/// the packaged copy. A path in `env_var` that is not executable is an error.
fn find_tool(
    env_var: &str,
    name: &str,
    search_path: &OsStr,
    compiled_fallback: Option<&'static str>,
) -> anyhow::Result<Option<PathBuf>> {
    if let Some(custom) = std::env::var_os(env_var).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(custom);
        if is_executable(&p) {
            return Ok(Some(p));
        }
        bail!("{env_var}={} is not executable", p.display());
    }
    Ok(
        sketch_core::env::find_program_in(name, search_path).or_else(|| {
            compiled_fallback
                .map(PathBuf::from)
                .filter(|p| is_executable(p))
        }),
    )
}

fn resolve_tool(
    env_var: &str,
    name: &str,
    search_path: &OsStr,
    compiled_fallback: Option<&'static str>,
) -> anyhow::Result<PathBuf> {
    find_tool(env_var, name, search_path, compiled_fallback)?.with_context(|| {
        format!("required program `{name}` was not found (session PATH, `{env_var}`)")
    })
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
}

fn is_socket(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs.iter().map(|(k, v)| (k.into(), v.into())).collect()
    }

    #[test]
    fn generated_nested_kdl_omits_host_binds_and_hides_pill_from_screencast() {
        let kdl = generate_nested_niri_kdl(None);
        assert!(kdl.contains("skip-at-startup"));
        assert!(kdl.contains("vblank_mode null"));
        assert!(kdl.contains("block-out-from \"screencast\""));
        assert!(kdl.contains("xwayland-satellite {\n    off\n}"));
        assert!(!kdl.contains("wpctl"));
        assert!(!kdl.contains("brightnessctl"));
    }

    #[test]
    fn named_browser_profiles_are_sanitized() -> anyhow::Result<()> {
        assert_eq!(named_profile_dir(&BrowserProfileMode::Ephemeral)?, None);
        let bad = named_profile_dir(&BrowserProfileMode::Named {
            name: "../...///".into(),
        });
        assert!(bad.is_err());
        Ok(())
    }

    #[test]
    fn nested_programs_get_the_session_environment_without_wrapper_entries() {
        // A service start: minimal unit PATH with the wrapper tools and libraries in front.
        let own = env_of(&[
            (
                "PATH",
                "/wrap/python/bin:/wrap/ffmpeg/bin:/unit/coreutils/bin",
            ),
            ("SKETCH_WRAPPER_PATH", "/wrap/python/bin:/wrap/ffmpeg/bin"),
            ("LD_LIBRARY_PATH", "/wrap/libGL/lib"),
            ("SKETCH_WRAPPER_LD_LIBRARY_PATH", "/wrap/libGL/lib"),
            ("NIRI_SOCKET", "/run/user/1000/niri.host.sock"),
            ("INVOCATION_ID", "abc"),
            ("HOME", "/home/u"),
        ]);
        let session = vec![
            (
                "PATH".to_owned(),
                "/home/u/.nix-profile/bin:/run/current-system/sw/bin".to_owned(),
            ),
            (
                "XDG_DATA_DIRS".to_owned(),
                "/run/current-system/sw/share".to_owned(),
            ),
            ("WAYLAND_DISPLAY".to_owned(), "wayland-1".to_owned()),
        ];
        let env = program_environment(own, Some(session));
        let get = |key: &str| env.get(OsStr::new(key)).and_then(|v| v.to_str());

        assert_eq!(
            get("PATH"),
            Some("/home/u/.nix-profile/bin:/run/current-system/sw/bin:/unit/coreutils/bin")
        );
        assert_eq!(get("LD_LIBRARY_PATH"), None);
        assert_eq!(get("XDG_DATA_DIRS"), Some("/run/current-system/sw/share"));
        assert_eq!(get("HOME"), Some("/home/u"));
        for gone in [
            "NIRI_SOCKET",
            "WAYLAND_DISPLAY",
            "INVOCATION_ID",
            "SKETCH_WRAPPER_PATH",
        ] {
            assert_eq!(get(gone), None, "{gone}");
        }
    }

    #[test]
    fn without_session_manager_the_own_environment_is_used() {
        let own = env_of(&[
            ("PATH", "/wrap/bin:/usr/bin"),
            ("SKETCH_WRAPPER_PATH", "/wrap/bin"),
            ("LD_LIBRARY_PATH", "/wrap/lib:/opt/lib"),
            ("SKETCH_WRAPPER_LD_LIBRARY_PATH", "/wrap/lib"),
        ]);
        let env = program_environment(own, None);
        assert_eq!(
            env.get(OsStr::new("PATH")),
            Some(&OsString::from("/usr/bin"))
        );
        assert_eq!(
            env.get(OsStr::new("LD_LIBRARY_PATH")),
            Some(&OsString::from("/opt/lib"))
        );
    }

    #[test]
    fn x11_display_is_the_x11_socket_that_the_compositor_holds() {
        let table = "\
Num       RefCount Protocol Flags    Type St Inode Path
0000000000000000: 00000002 00000000 00010000 0001 01 21001 /tmp/.X11-unix/X0
0000000000000000: 00000002 00000000 00010000 0001 01 31007 @/tmp/.X11-unix/X3
0000000000000000: 00000002 00000000 00010000 0001 01 31008 /run/user/1000/nested-1/wayland-1
0000000000000000: 00000003 00000000 00000000 0001 03 31009
";
        let held = vec!["31008".to_owned(), "31007".to_owned()];
        assert_eq!(x11_display_in(table, &held), Some(":3".to_owned()));
        assert_eq!(x11_display_in(table, &["31008".to_owned()]), None);
    }

    #[tokio::test]
    async fn ids_are_never_reused_while_their_directory_exists() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let runtime_base = tmp.path().join("run");
        let cache_base = tmp.path().join("cache");
        let supervisor = NestedWorkspaceSupervisor::new();

        // `nested-1` belongs to another supervisor that still runs (this test process).
        let foreign = runtime_base.join("nested-1");
        fs::create_dir_all(&foreign)?;
        fs::write(
            foreign.join(SUPERVISOR_PID_FILE),
            std::process::id().to_string(),
        )?;
        // `nested-2` was left behind by a supervisor that does not run any more.
        let orphan = runtime_base.join("nested-2");
        fs::create_dir_all(&orphan)?;
        fs::write(orphan.join(SUPERVISOR_PID_FILE), "0")?;
        fs::create_dir_all(cache_base.join("nested-2"))?;

        supervisor.reap_orphans_in(&runtime_base, &cache_base).await;
        assert!(foreign.exists());
        assert!(!orphan.exists());
        assert!(!cache_base.join("nested-2").exists());

        let (first, first_dirs) = supervisor.claim(&runtime_base, &cache_base, None).await?;
        let (second, _second_dirs) = supervisor.claim(&runtime_base, &cache_base, None).await?;
        assert_eq!((first.as_str(), second.as_str()), ("nested-2", "nested-3"));

        // A start in progress has no daemon yet; the reaper must keep its directory.
        supervisor.reap_orphans_in(&runtime_base, &cache_base).await;
        assert!(first_dirs.runtime.exists());
        assert!(first_dirs.cache.exists());
        Ok(())
    }

    #[tokio::test]
    async fn a_named_browser_profile_has_one_user() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let runtime_base = tmp.path().join("run");
        let cache_base = tmp.path().join("cache");
        let supervisor = NestedWorkspaceSupervisor::new();
        let profile = Some(tmp.path().join("profiles").join("qa"));

        supervisor
            .claim(&runtime_base, &cache_base, profile.clone())
            .await?;
        let Err(err) = supervisor.claim(&runtime_base, &cache_base, profile).await else {
            anyhow::bail!("the second workspace must not get the same named profile");
        };
        assert!(err.to_string().contains("nested-1"));
        Ok(())
    }
}
