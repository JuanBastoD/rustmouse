//! RustMouse — lightweight mouse & keyboard remapper for Windows.
//!
//! Threads:
//! * **main**: tray icon + (only while open) the eframe window. When the
//!   window closes, eframe tears down its GL context and we trim the working
//!   set, so in the background only the engine and the tray remain.
//! * **rustmouse-hooks**: owns `WH_MOUSE_LL` / `WH_KEYBOARD_LL`, a foreground
//!   WinEvent hook and the `Ctrl+Alt+Esc` panic hotkey (see `hook.rs`).
//! * **rustmouse-actions**: the only thread that calls `SendInput`.
//! * **rustmouse-process-monitor**: anti-cheat auto-unhook (every 2 s).
//! * **rustmouse-config-watch**: hot reload of `config.toml`.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// Off Windows only the pure logic is compiled (for `cargo test`), so most
// of the Win32-facing API looks unused there.
#![cfg_attr(not(windows), allow(dead_code, unused_imports))]

mod actions;
mod config;
mod hook;
mod keys;
mod macro_recorder;
mod process_monitor;

#[cfg(windows)]
mod gui;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod tray;

use std::sync::Arc;

use crossbeam_channel::Sender;

use crate::config::{Config, Trigger};
use crate::process_monitor::HookStatus;

/// Everything background threads tell the UI / tray.
#[derive(Debug, Clone)]
pub enum UiEvent {
    Status(HookStatus),
    Captured(Result<String, String>),
    Recorded {
        vk: u8,
        down: bool,
        time_ms: u32,
    },
    /// A trigger was used while the settings window is open.
    Seen {
        trigger: Trigger,
        down: bool,
    },
    ConfigReloaded(Config),
    ConfigRejected(String),
    Error(String),
}

/// Sends a [`UiEvent`] and wakes whoever is listening (the main thread's
/// message loop, or the egui window when it is open).
#[derive(Clone)]
pub struct Notifier {
    tx: Sender<UiEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Notifier {
    pub fn new(tx: Sender<UiEvent>, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Notifier { tx, wake }
    }
    pub fn send(&self, ev: UiEvent) {
        let _ = self.tx.send(ev);
        (self.wake)();
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "RustMouse only runs on Windows (x86_64-pc-windows-msvc). \
         On this platform you can run the test-suite with `cargo test`."
    );
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    if let Err(e) = app::run() {
        app::fatal(&e);
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod app {
    use super::*;
    use crate::actions::WorkerCmd;
    use crate::config::{ReloadEvent, CONFIG_FILE_NAME};
    use crate::hook::{HookController, Ruleset};
    use crate::process_monitor::MonitorSettings;
    use crate::tray::{Tray, TrayCommand, TrayMsg};
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;
    use windows::core::{w, HSTRING};
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, LPARAM, WPARAM};
    use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MessageBoxW, PostThreadMessageW, TranslateMessage,
        MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MSG, WM_APP,
    };

    const WM_WAKE: u32 = WM_APP + 0x40;

    pub fn fatal(msg: &str) {
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(msg),
                w!("RustMouse"),
                MB_OK | MB_ICONERROR,
            );
        }
    }

    /// Applies a validated config to the running engine. Shared by the hot
    /// reload watcher and the UI's "Guardar".
    pub struct Runtime {
        pub path: PathBuf,
        pub hooks: HookController,
        monitor: MonitorSettings,
        applied: Mutex<Config>,
    }

    impl Runtime {
        /// Returns `false` if `cfg` equals what is already running.
        pub fn apply(&self, cfg: &Config) -> bool {
            {
                let mut cur = self.applied.lock().unwrap();
                if *cur == *cfg {
                    return false;
                }
                *cur = cfg.clone();
            }
            *self.monitor.excluded.lock().unwrap() = cfg.general.excluded_processes.clone();
            self.monitor
                .poll_ms
                .store(cfg.general.process_poll_ms, Ordering::Relaxed);
            self.hooks.reload(Arc::new(Ruleset::compile(cfg)));
            true
        }

        /// Switches to another general profile and remembers it. Starts from
        /// the file, not from memory, so that a broken file being edited by
        /// hand is never overwritten.
        pub fn activate(&self, name: &str) -> Result<Config, String> {
            let mut cfg = config::load(&self.path).map_err(|e| e.to_string())?;
            cfg.general.active_profile = Some(name.to_string());
            config::save_atomic(&self.path, &cfg).map_err(|e| e.to_string())?;
            self.apply(&cfg);
            Ok(cfg)
        }

        pub fn current(&self) -> Config {
            self.applied.lock().unwrap().clone()
        }
    }

    struct Args {
        config: Option<PathBuf>,
        show: bool,
    }

    fn parse_args() -> Args {
        let mut a = Args {
            config: None,
            show: false,
        };
        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--show" => a.show = true,
                "--config" => a.config = it.next().map(PathBuf::from),
                _ => {}
            }
        }
        a
    }

    /// Frees the RAM the window used once it is closed.
    fn trim_memory() {
        unsafe {
            let _ = EmptyWorkingSet(GetCurrentProcess());
        }
    }

    pub fn run() -> Result<(), String> {
        // One instance only: a second copy would install a second pair of hooks.
        let _instance = unsafe { CreateMutexW(None, true, w!("Local\\RustMouse.SingleInstance")) }
            .map_err(|e| e.to_string())?;
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                MessageBoxW(
                    None,
                    w!("RustMouse ya se está ejecutando. Búscalo en la bandeja del sistema."),
                    w!("RustMouse"),
                    MB_OK | MB_ICONINFORMATION,
                );
            }
            return Ok(());
        }

        let args = parse_args();
        let path = args.config.unwrap_or_else(config::default_config_path);
        let loaded = config::load_or_create(&path);
        let cfg = loaded.config.clone();

        // Wake-up plumbing for the main thread.
        let main_tid = unsafe { GetCurrentThreadId() };
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            unsafe {
                let _ = PostThreadMessageW(main_tid, WM_WAKE, WPARAM(0), LPARAM(0));
            }
            gui::request_repaint();
        });
        let (ui_tx, ui_rx) = crossbeam_channel::unbounded();
        let notifier = Notifier::new(ui_tx, wake.clone());

        // Engine.
        let (cmd_tx, cmd_rx) = crossbeam_channel::bounded::<WorkerCmd>(1024);
        let worker = actions::spawn_worker(cmd_rx, notifier.clone());
        let (hooks, hook_join) = HookController::spawn(
            Arc::new(Ruleset::compile(&cfg)),
            cmd_tx.clone(),
            notifier.clone(),
        );

        let monitor = MonitorSettings::default();
        *monitor.excluded.lock().unwrap() = cfg.general.excluded_processes.clone();
        monitor
            .poll_ms
            .store(cfg.general.process_poll_ms, Ordering::Relaxed);
        let (stop_tx, stop_rx) = crossbeam_channel::bounded::<()>(0);
        let hooks_for_monitor = hooks.clone();
        let monitor_join =
            process_monitor::spawn_monitor(monitor.clone(), stop_rx.clone(), move |game| {
                hooks_for_monitor.set_game(game)
            });

        let runtime = Arc::new(Runtime {
            path: path.clone(),
            hooks: hooks.clone(),
            monitor,
            applied: Mutex::new(cfg.clone()),
        });

        let rt = runtime.clone();
        let n = notifier.clone();
        let watcher_join = config::spawn_watcher(path.clone(), stop_rx, move |ev| match ev {
            ReloadEvent::Reloaded(c) => {
                if rt.apply(&c) {
                    n.send(UiEvent::ConfigReloaded(c));
                }
            }
            ReloadEvent::Rejected(e) => n.send(UiEvent::ConfigRejected(e.to_string())),
        });

        // Tray (main thread only).
        let (tray_tx, tray_rx) = crossbeam_channel::unbounded::<TrayMsg>();
        let wake_tray = wake.clone();
        Tray::forward_events(tray_tx, move || wake_tray());
        let mut tray = Tray::new(&hooks.status(), &cfg)?;

        let mut startup_messages = Vec::new();
        if let Some(e) = &loaded.error {
            startup_messages.push(format!(
                "{e}\n\nSe está usando la configuración por defecto; tu {CONFIG_FILE_NAME} no se ha modificado."
            ));
        }

        let mut open_gui =
            args.show || loaded.created || !cfg.general.start_hidden || loaded.error.is_some();
        let mut quit = false;
        let mut status = hooks.status();

        while !quit {
            if open_gui {
                open_gui = false;
                let outcome = gui::run(gui::GuiDeps {
                    runtime: runtime.clone(),
                    tray: &mut tray,
                    tray_rx: &tray_rx,
                    ui_rx: &ui_rx,
                    status: status.clone(),
                    messages: std::mem::take(&mut startup_messages),
                });
                status = outcome.status;
                quit = outcome.quit;
                trim_memory();
                continue;
            }

            // Background: block until something wakes us.
            let mut msg = MSG::default();
            let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if r.0 <= 0 {
                break;
            }
            if !msg.hwnd.is_invalid() {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            while let Ok(m) = tray_rx.try_recv() {
                match tray.command_for(&m) {
                    Some(TrayCommand::Open) => open_gui = true,
                    Some(TrayCommand::TogglePause) => hooks.toggle_pause(),
                    Some(TrayCommand::Activate(name)) => {
                        if let Err(e) = runtime.activate(&name) {
                            startup_messages.push(format!("No se pudo cambiar de perfil: {e}"));
                            open_gui = true;
                        }
                        tray.set_profiles(&runtime.current());
                    }
                    Some(TrayCommand::Quit) => quit = true,
                    None => {}
                }
            }
            while let Ok(ev) = ui_rx.try_recv() {
                match ev {
                    UiEvent::Status(s) => {
                        tray.set_status(&s);
                        status = s;
                    }
                    UiEvent::ConfigReloaded(c) => tray.set_profiles(&c),
                    UiEvent::Error(e) | UiEvent::ConfigRejected(e) => startup_messages.push(e),
                    _ => {}
                }
            }
        }

        // Orderly shutdown: hooks first, so nothing is left attached.
        hooks.shutdown();
        let _ = hook_join.join();
        let _ = cmd_tx.send(WorkerCmd::Shutdown);
        let _ = worker.join();
        drop(stop_tx);
        let _ = monitor_join.join();
        let _ = watcher_join.join();
        drop(tray);
        Ok(())
    }
}
