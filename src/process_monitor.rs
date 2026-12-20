//! Anti-cheat auto-unhook: a light process monitor.
//!
//! Every `process_poll_ms` (2 s by default) it takes one
//! `CreateToolhelp32Snapshot` and checks whether any process from
//! `excluded_processes` is running. When one is, the hook thread removes both
//! low-level hooks with `UnhookWindowsHookEx` (it does not just ignore events),
//! and reinstalls them once the game has exited.
//!
//! The decision logic ([`EngineState`], [`find_excluded`]) is pure and tested
//! on any host.

use std::fmt;

/// What the tray and the UI show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookStatus {
    /// Hooks installed, remapping works.
    Active,
    /// The user paused (tray menu or `Ctrl+Alt+Esc`): hooks removed.
    Paused,
    /// An excluded game is running: hooks removed.
    SuspendedByGame(String),
}

impl HookStatus {
    pub fn label(&self) -> String {
        match self {
            HookStatus::Active => "Activo".into(),
            HookStatus::Paused => "Pausado".into(),
            HookStatus::SuspendedByGame(g) => format!("Suspendido por juego ({g})"),
        }
    }
    pub fn hooks_installed(&self) -> bool {
        matches!(self, HookStatus::Active)
    }
}

impl fmt::Display for HookStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

/// The single source of truth for whether hooks should be installed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EngineState {
    pub manual_pause: bool,
    pub game: Option<String>,
}

impl EngineState {
    pub fn status(&self) -> HookStatus {
        match (&self.game, self.manual_pause) {
            (Some(g), _) => HookStatus::SuspendedByGame(g.clone()),
            (None, true) => HookStatus::Paused,
            (None, false) => HookStatus::Active,
        }
    }
    pub fn hooks_wanted(&self) -> bool {
        self.status().hooks_installed()
    }
}

/// Returns the first running process (as the user wrote it in the config)
/// that is in the exclusion list. Comparison ignores ASCII case.
pub fn find_excluded<I, S>(running: I, excluded: &[String]) -> Option<&str>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    if excluded.is_empty() {
        return None;
    }
    for p in running {
        let p = p.as_ref();
        if let Some(hit) = excluded.iter().find(|e| e.trim().eq_ignore_ascii_case(p)) {
            return Some(hit.trim());
        }
    }
    None
}

#[cfg(windows)]
pub use win::{exe_name_for_pid, running_process_names, spawn_monitor, MonitorSettings};

#[cfg(windows)]
mod win {
    use super::find_excluded;
    use crossbeam_channel::{Receiver, RecvTimeoutError};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    fn wide_to_string(buf: &[u16]) -> String {
        let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    /// Executable file names of all running processes.
    pub fn running_process_names() -> Vec<String> {
        let mut names = Vec::with_capacity(256);
        unsafe {
            let snap = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
                Ok(h) if h != INVALID_HANDLE_VALUE => h,
                _ => return names,
            };
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snap, &mut entry).is_ok() {
                loop {
                    names.push(wide_to_string(&entry.szExeFile));
                    if Process32NextW(snap, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
        names
    }

    /// `chrome.exe` for a process id, or `None` if it cannot be opened.
    pub fn exe_name_for_pid(pid: u32) -> Option<String> {
        if pid == 0 {
            return None;
        }
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            );
            let _ = CloseHandle(handle);
            ok.ok()?;
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            full.rsplit(['\\', '/']).next().map(str::to_string)
        }
    }

    /// Updated by the config watcher on hot reload.
    #[derive(Clone, Default)]
    pub struct MonitorSettings {
        pub excluded: Arc<Mutex<Vec<String>>>,
        pub poll_ms: Arc<std::sync::atomic::AtomicU64>,
    }

    /// Calls `on_change(Some(game))` when an excluded process appears and
    /// `on_change(None)` when it is gone. Stops when `stop` is dropped.
    pub fn spawn_monitor<F>(
        settings: MonitorSettings,
        stop: Receiver<()>,
        on_change: F,
    ) -> std::thread::JoinHandle<()>
    where
        F: Fn(Option<String>) + Send + 'static,
    {
        std::thread::Builder::new()
            .name("rustmouse-process-monitor".into())
            .spawn(move || {
                let mut current: Option<String> = None;
                loop {
                    let excluded = settings
                        .excluded
                        .lock()
                        .map(|v| v.clone())
                        .unwrap_or_default();
                    let found = if excluded.is_empty() {
                        None
                    } else {
                        let names = running_process_names();
                        find_excluded(names.iter(), &excluded).map(str::to_string)
                    };
                    if found != current {
                        current = found.clone();
                        on_change(found);
                    }
                    let poll = settings
                        .poll_ms
                        .load(std::sync::atomic::Ordering::Relaxed)
                        .clamp(500, 10_000);
                    match stop.recv_timeout(Duration::from_millis(poll)) {
                        Err(RecvTimeoutError::Timeout) => {}
                        _ => return,
                    }
                }
            })
            .expect("spawn process monitor")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_priority() {
        let mut s = EngineState::default();
        assert_eq!(s.status(), HookStatus::Active);
        assert!(s.hooks_wanted());
        s.manual_pause = true;
        assert_eq!(s.status(), HookStatus::Paused);
        assert!(!s.hooks_wanted());
        s.game = Some("cs2.exe".into());
        assert_eq!(s.status(), HookStatus::SuspendedByGame("cs2.exe".into()));
        s.manual_pause = false;
        assert!(!s.hooks_wanted(), "a running game always wins");
        s.game = None;
        assert!(s.hooks_wanted(), "hooks come back when the game exits");
    }

    #[test]
    fn excluded_matching_ignores_case() {
        let excluded: Vec<String> = crate::config::DEFAULT_EXCLUDED_PROCESSES
            .iter()
            .map(|s| s.to_string())
            .collect();
        let running = ["explorer.exe", "valorant-win64-shipping.exe", "chrome.exe"];
        assert_eq!(
            find_excluded(running, &excluded),
            Some("VALORANT-Win64-Shipping.exe")
        );
        assert_eq!(find_excluded(["explorer.exe"], &excluded), None);
        assert_eq!(find_excluded(["cs2.exe"], &[]), None);
    }
}
