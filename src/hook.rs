//! Low-level mouse and keyboard hooks.
//!
//! Design rules (see `CONTRIBUTING.md`, "win32-safe-hooking"):
//! * The `WH_MOUSE_LL` / `WH_KEYBOARD_LL` callbacks only evaluate rules that
//!   are already in memory and push a [`WorkerCmd`] onto a bounded channel.
//!   No I/O, no sleeps, no `SendInput`, no heap allocation on the hot path.
//! * Input we inject carries [`RUSTMOUSE_MAGIC`] in `dwExtraInfo` and is
//!   ignored immediately, so remaps can never loop.
//! * The foreground window is cached; its `.exe` is only looked up when the
//!   `HWND` changes (from a `EVENT_SYSTEM_FOREGROUND` WinEvent, which runs
//!   outside the low-level callbacks).
//! * Pausing or detecting an excluded game calls `UnhookWindowsHookEx` on
//!   both hooks; nothing stays attached.
//!
//! The rule matching itself ([`Ruleset`], [`RuleEngine`]) is pure Rust and
//! unit-tested on any host.

use std::sync::Arc;

use crate::actions::{RuntimeAction, WorkerCmd};
use crate::config::{Binding, Config, MouseButton, Profile, Trigger, WheelDir};
use crate::keys::{is_modifier_vk, KeyCombo, ModKeys};

/// Marker written to `dwExtraInfo` of every event RustMouse injects ("RMOU").
pub const RUSTMOUSE_MAGIC: usize = 0x524D_4F55;

/// One wheel notch.
pub const WHEEL_DELTA: u16 = 120;

#[derive(Debug, Clone)]
pub struct CompiledBinding {
    pub trigger: Trigger,
    pub action: Arc<RuntimeAction>,
}

#[derive(Debug, Clone)]
pub struct CompiledMode {
    pub hold: Trigger,
    pub bindings: Vec<CompiledBinding>,
}

/// A profile with the active general profile already merged in underneath it, so the
/// hot path only ever looks at one profile.
#[derive(Debug, Clone)]
pub struct CompiledProfile {
    pub exe: Option<String>,
    pub base: Vec<CompiledBinding>,
    pub modes: Vec<CompiledMode>,
}

#[derive(Debug, Clone)]
pub struct Ruleset {
    pub profiles: Vec<CompiledProfile>,
    pub global: usize,
}

fn compile_bindings(bindings: &[Binding], cfg: &Config) -> Vec<CompiledBinding> {
    bindings
        .iter()
        .map(|b| CompiledBinding {
            trigger: b.trigger,
            action: Arc::new(RuntimeAction::compile(&b.action, b.trigger, cfg)),
        })
        .collect()
}

fn compile_profile(p: &Profile, cfg: &Config) -> CompiledProfile {
    CompiledProfile {
        exe: p.exe.as_ref().map(|e| e.trim().to_string()),
        base: compile_bindings(&p.bindings, cfg),
        modes: p
            .modes
            .iter()
            .map(|m| CompiledMode {
                hold: m.hold,
                bindings: compile_bindings(&m.bindings, cfg),
            })
            .collect(),
    }
}

impl Ruleset {
    /// `cfg` must be validated.
    pub fn compile(cfg: &Config) -> Ruleset {
        let global_idx = cfg.active_profile_index().unwrap_or(0);
        let global = cfg
            .profiles
            .get(global_idx)
            .map(|p| compile_profile(p, cfg))
            .unwrap_or_else(|| compile_profile(&Profile::general(""), cfg));

        let mut profiles = Vec::with_capacity(cfg.profiles.len());
        for (i, p) in cfg.profiles.iter().enumerate() {
            if i == global_idx {
                profiles.push(global.clone());
                continue;
            }
            let mut c = compile_profile(p, cfg);
            // App bindings and app modes win; Global fills the gaps.
            let app_holds: Vec<Trigger> = c.modes.iter().map(|m| m.hold).collect();
            for gb in &global.base {
                let taken = c.base.iter().any(|b| b.trigger == gb.trigger)
                    || app_holds.contains(&gb.trigger);
                if !taken {
                    c.base.push(gb.clone());
                }
            }
            for gm in &global.modes {
                let taken =
                    app_holds.contains(&gm.hold) || c.base.iter().any(|b| b.trigger == gm.hold);
                if !taken {
                    c.modes.push(gm.clone());
                }
            }
            profiles.push(c);
        }
        if profiles.is_empty() {
            profiles.push(global);
        }
        Ruleset {
            profiles,
            global: global_idx.min(cfg.profiles.len().saturating_sub(1)),
        }
    }

    pub fn profile_for_exe(&self, exe: Option<&str>) -> usize {
        let Some(exe) = exe else { return self.global };
        self.profiles
            .iter()
            .position(|p| {
                p.exe
                    .as_deref()
                    .is_some_and(|e| e.eq_ignore_ascii_case(exe))
            })
            .unwrap_or(self.global)
    }
}

/// Raw input, already decoded from the hook structs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    ButtonDown(MouseButton),
    ButtonUp(MouseButton),
    Wheel {
        dir: WheelDir,
        delta: u16,
    },
    /// Left button down (used by "Capturar ventana"; never blocked).
    PrimaryDown {
        x: i32,
        y: i32,
    },
    KeyDown {
        vk: u8,
        time: u32,
    },
    KeyUp {
        vk: u8,
        time: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Call the next hook: the input reaches the system unchanged.
    Pass,
    /// Return 1: the input is swallowed.
    Swallow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    Pass,
    Swallow,
    /// A mouse button used as a mode key.
    ModeKey,
    Action(u32),
}

fn pack_id(profile: usize, mode: usize, binding: usize) -> u32 {
    ((profile as u32 & 0xFF) << 24) | ((mode as u32 & 0xFF) << 16) | (binding as u32 & 0xFFFF)
}

/// Per-hook-thread state machine. All methods are allocation-free.
#[derive(Debug)]
pub struct RuleEngine {
    rules: Arc<Ruleset>,
    profile: usize,
    mods: ModKeys,
    held_keys: [u64; 4],
    pending_button: [Option<Pending>; 3],
    pending_key: [Option<Pending>; 256],
    mode_button_held: [bool; 3],
    mode_button_used: [bool; 3],
    wheel_acc: [u16; 4],
    /// "Capturar ventana" is waiting for the next left click.
    pub capture_armed: bool,
    /// The macro recorder wants raw key events.
    pub recording: bool,
    /// The settings window is open and wants to know which trigger is used.
    pub watching: bool,
    /// The foreground window belongs to RustMouse.
    pub own_window: bool,
}

impl RuleEngine {
    pub fn new(rules: Arc<Ruleset>) -> Self {
        let profile = rules.global;
        RuleEngine {
            rules,
            profile,
            mods: ModKeys::default(),
            held_keys: [0; 4],
            pending_button: [None; 3],
            pending_key: [None; 256],
            mode_button_held: [false; 3],
            mode_button_used: [false; 3],
            wheel_acc: [0; 4],
            capture_armed: false,
            recording: false,
            watching: false,
            own_window: false,
        }
    }

    /// With the settings window in front, triggers only light up their row:
    /// running them could paste into a field or switch to another window.
    fn identifying(&self) -> bool {
        self.watching && self.own_window
    }

    pub fn set_rules(&mut self, rules: Arc<Ruleset>, exe: Option<&str>) {
        self.rules = rules;
        self.profile = self.rules.profile_for_exe(exe);
    }

    pub fn set_foreground(&mut self, exe: Option<&str>) {
        self.profile = self.rules.profile_for_exe(exe);
    }

    #[cfg(test)]
    pub fn profile_exe(&self) -> Option<&str> {
        self.rules.profiles[self.profile].exe.as_deref()
    }

    /// Forget everything held (hooks were removed, so ups will never come).
    pub fn reset(&mut self) {
        self.mods = ModKeys::default();
        self.held_keys = [0; 4];
        self.pending_button = [None; 3];
        self.pending_key = [None; 256];
        self.mode_button_held = [false; 3];
        self.mode_button_used = [false; 3];
        self.wheel_acc = [0; 4];
    }

    /// Drop in-flight presses but keep what is physically held (used on
    /// config reload, where the hooks stay installed).
    pub fn reset_pending(&mut self) {
        self.pending_button = [None; 3];
        self.pending_key = [None; 256];
        self.mode_button_held = [false; 3];
        self.mode_button_used = [false; 3];
        self.wheel_acc = [0; 4];
    }

    fn key_held(&self, vk: u8) -> bool {
        self.held_keys[(vk >> 6) as usize] & (1u64 << (vk & 63)) != 0
    }
    fn set_key_held(&mut self, vk: u8, down: bool) {
        let w = &mut self.held_keys[(vk >> 6) as usize];
        if down {
            *w |= 1u64 << (vk & 63);
        } else {
            *w &= !(1u64 << (vk & 63));
        }
    }

    fn profile(&self) -> &CompiledProfile {
        &self.rules.profiles[self.profile]
    }

    fn hold_active(&self, hold: &Trigger) -> bool {
        match hold {
            Trigger::Mouse(b) => self.mode_button_held[b.index()],
            Trigger::Key(KeyCombo { mods, key }) => {
                self.mods.mods().contains(*mods) && key.is_none_or(|k| self.key_held(k.0))
            }
            Trigger::Wheel(_) => false,
        }
    }

    /// Index of the active modifier mode, if any (first match wins).
    pub fn active_mode(&self) -> Option<usize> {
        self.profile()
            .modes
            .iter()
            .position(|m| self.hold_active(&m.hold))
    }

    fn is_mode_button(&self, b: MouseButton) -> bool {
        self.profile()
            .modes
            .iter()
            .any(|m| m.hold == Trigger::Mouse(b))
    }

    fn lookup(&self, t: Trigger) -> Option<(u32, &Arc<RuntimeAction>)> {
        let p = self.profile();
        if let Some(mi) = self.active_mode() {
            if let Some(bi) = p.modes[mi].bindings.iter().position(|b| b.trigger == t) {
                return Some((
                    pack_id(self.profile, mi + 1, bi),
                    &p.modes[mi].bindings[bi].action,
                ));
            }
        }
        p.base
            .iter()
            .position(|b| b.trigger == t)
            .map(|bi| (pack_id(self.profile, 0, bi), &p.base[bi].action))
    }

    fn mark_modes_used(&mut self) {
        for (i, held) in self.mode_button_held.iter().enumerate() {
            if *held {
                self.mode_button_used[i] = true;
            }
        }
    }

    /// Decide what happens to a held trigger going down.
    fn trigger_down(&mut self, t: Trigger, emit: &mut impl FnMut(WorkerCmd)) -> Pending {
        let Some((id, action)) = self.lookup(t) else {
            return Pending::Pass;
        };
        let pending = match **action {
            RuntimeAction::Default => Pending::Pass,
            RuntimeAction::Disabled => Pending::Swallow,
            _ if self.identifying() => Pending::Swallow,
            _ => {
                emit(WorkerCmd::Press {
                    id,
                    action: action.clone(),
                    mods: self.mods,
                });
                Pending::Action(id)
            }
        };
        self.mark_modes_used();
        pending
    }

    fn finish_up(
        &mut self,
        pending: Option<Pending>,
        button: Option<MouseButton>,
        emit: &mut impl FnMut(WorkerCmd),
    ) -> Verdict {
        match pending {
            None | Some(Pending::Pass) => Verdict::Pass,
            Some(Pending::Swallow) => Verdict::Swallow,
            Some(Pending::Action(id)) => {
                emit(WorkerCmd::Release {
                    id,
                    mods: self.mods,
                });
                Verdict::Swallow
            }
            Some(Pending::ModeKey) => {
                if let Some(b) = button {
                    self.mode_button_held[b.index()] = false;
                    if !self.mode_button_used[b.index()] {
                        // Tapped without using the mode: behave like the button.
                        emit(WorkerCmd::ReplayButton(b));
                    }
                }
                Verdict::Swallow
            }
        }
    }

    fn verdict(p: Pending) -> Verdict {
        match p {
            Pending::Pass => Verdict::Pass,
            _ => Verdict::Swallow,
        }
    }

    pub fn handle(&mut self, ev: InputEvent, emit: &mut impl FnMut(WorkerCmd)) -> Verdict {
        match ev {
            InputEvent::PrimaryDown { x, y } => {
                if self.capture_armed {
                    self.capture_armed = false;
                    emit(WorkerCmd::Capture { x, y });
                }
                Verdict::Pass
            }
            InputEvent::ButtonDown(b) => {
                if let Some(p) = self.pending_button[b.index()] {
                    return Self::verdict(p);
                }
                if self.watching {
                    emit(WorkerCmd::Seen {
                        trigger: Trigger::Mouse(b),
                        down: true,
                    });
                }
                let p = if self.is_mode_button(b) {
                    self.mode_button_held[b.index()] = true;
                    self.mode_button_used[b.index()] = false;
                    Pending::ModeKey
                } else {
                    self.trigger_down(Trigger::Mouse(b), emit)
                };
                self.pending_button[b.index()] = Some(p);
                Self::verdict(p)
            }
            InputEvent::ButtonUp(b) => {
                if self.watching {
                    emit(WorkerCmd::Seen {
                        trigger: Trigger::Mouse(b),
                        down: false,
                    });
                }
                let p = self.pending_button[b.index()].take();
                self.finish_up(p, Some(b), emit)
            }
            InputEvent::Wheel { dir, delta } => {
                let t = Trigger::Wheel(dir);
                if self.watching {
                    emit(WorkerCmd::Seen {
                        trigger: t,
                        down: true,
                    });
                }
                if self.identifying() {
                    // The wheel must still scroll the settings window.
                    return Verdict::Pass;
                }
                let Some((id, action)) = self.lookup(t) else {
                    return Verdict::Pass;
                };
                let action = action.clone();
                self.mark_modes_used();
                match *action {
                    RuntimeAction::Default => Verdict::Pass,
                    RuntimeAction::Disabled => Verdict::Swallow,
                    _ => {
                        let d = dir as usize;
                        for (i, acc) in self.wheel_acc.iter_mut().enumerate() {
                            if i != d {
                                *acc = 0;
                            }
                        }
                        // High-resolution wheels send fractions of a notch.
                        let acc = &mut self.wheel_acc[d];
                        *acc = acc.saturating_add(delta.max(1));
                        while *acc >= WHEEL_DELTA {
                            *acc -= WHEEL_DELTA;
                            emit(WorkerCmd::Tap {
                                id,
                                action: action.clone(),
                                mods: self.mods,
                            });
                        }
                        Verdict::Swallow
                    }
                }
            }
            InputEvent::KeyDown { vk, time } => {
                if self.recording {
                    emit(WorkerCmd::Record {
                        vk,
                        down: true,
                        time_ms: time,
                    });
                }
                if is_modifier_vk(vk) {
                    self.mods.set(vk, true);
                    self.set_key_held(vk, true);
                    return Verdict::Pass;
                }
                self.set_key_held(vk, true);
                if let Some(p) = self.pending_key[vk as usize] {
                    // Auto-repeat while held: never re-trigger.
                    return Self::verdict(p);
                }
                let combo = KeyCombo {
                    mods: self.mods.mods(),
                    key: Some(crate::keys::Key(vk)),
                };
                if self.identifying() {
                    // Keys are only reported while typed into our own window.
                    emit(WorkerCmd::Seen {
                        trigger: Trigger::Key(combo),
                        down: true,
                    });
                }
                let p = self.trigger_down(Trigger::Key(combo), emit);
                self.pending_key[vk as usize] = Some(p);
                Self::verdict(p)
            }
            InputEvent::KeyUp { vk, time } => {
                if self.recording {
                    emit(WorkerCmd::Record {
                        vk,
                        down: false,
                        time_ms: time,
                    });
                }
                self.set_key_held(vk, false);
                if is_modifier_vk(vk) {
                    self.mods.set(vk, false);
                    return Verdict::Pass;
                }
                let p = self.pending_key[vk as usize].take();
                self.finish_up(p, None, emit)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Windows hook thread
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub use win::HookController;

#[cfg(windows)]
mod win {
    use super::*;
    use crate::process_monitor::{EngineState, HookStatus};
    use crate::{Notifier, UiEvent};
    use crossbeam_channel::Sender;
    use std::cell::RefCell;
    use std::sync::Mutex;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_ESCAPE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, PeekMessageW,
        PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, EVENT_SYSTEM_FOREGROUND, HHOOK,
        KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE,
        WH_KEYBOARD_LL, WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT, WM_APP, WM_HOTKEY, WM_KEYDOWN,
        WM_KEYUP, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEWHEEL,
        WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
    };

    const WM_RM_RELOAD: u32 = WM_APP + 1;
    const WM_RM_TOGGLE_PAUSE: u32 = WM_APP + 2;
    const WM_RM_GAME: u32 = WM_APP + 3;
    const WM_RM_CAPTURE: u32 = WM_APP + 4;
    const WM_RM_RECORD: u32 = WM_APP + 5;
    const WM_RM_WATCH: u32 = WM_APP + 6;
    const PANIC_HOTKEY_ID: i32 = 0x524D;

    /// State shared between the controller (any thread) and the hook thread.
    struct Shared {
        next_rules: Mutex<Option<Arc<Ruleset>>>,
        game: Mutex<Option<String>>,
        status: Mutex<HookStatus>,
    }

    struct HookCtx {
        engine: RuleEngine,
        tx: Sender<WorkerCmd>,
        last_fg: isize,
        fg_exe: Option<String>,
    }

    thread_local! {
        static CTX: RefCell<Option<HookCtx>> = const { RefCell::new(None) };
    }

    /// Handle to the dedicated hook thread. Cheap to clone; all methods post
    /// a message and return immediately.
    #[derive(Clone)]
    pub struct HookController {
        thread_id: u32,
        shared: Arc<Shared>,
    }

    impl HookController {
        pub fn spawn(
            rules: Arc<Ruleset>,
            tx: Sender<WorkerCmd>,
            notifier: Notifier,
        ) -> (HookController, std::thread::JoinHandle<()>) {
            let shared = Arc::new(Shared {
                next_rules: Mutex::new(None),
                game: Mutex::new(None),
                status: Mutex::new(HookStatus::Paused),
            });
            let (id_tx, id_rx) = crossbeam_channel::bounded(1);
            let sh = shared.clone();
            let join = std::thread::Builder::new()
                .name("rustmouse-hooks".into())
                .spawn(move || hook_thread(rules, tx, notifier, sh, id_tx))
                .expect("spawn hook thread");
            let thread_id = id_rx.recv().expect("hook thread started");
            (HookController { thread_id, shared }, join)
        }

        fn post(&self, msg: u32, w: usize) {
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, msg, WPARAM(w), LPARAM(0));
            }
        }

        pub fn reload(&self, rules: Arc<Ruleset>) {
            *self.shared.next_rules.lock().unwrap() = Some(rules);
            self.post(WM_RM_RELOAD, 0);
        }
        pub fn toggle_pause(&self) {
            self.post(WM_RM_TOGGLE_PAUSE, 0);
        }
        pub fn set_game(&self, game: Option<String>) {
            *self.shared.game.lock().unwrap() = game;
            self.post(WM_RM_GAME, 0);
        }
        pub fn arm_capture(&self) {
            self.post(WM_RM_CAPTURE, 1);
        }
        pub fn cancel_capture(&self) {
            self.post(WM_RM_CAPTURE, 0);
        }
        pub fn set_recording(&self, on: bool) {
            self.post(WM_RM_RECORD, on as usize);
        }
        /// Report every trigger used, for the settings window.
        pub fn set_watching(&self, on: bool) {
            self.post(WM_RM_WATCH, on as usize);
        }
        pub fn status(&self) -> HookStatus {
            self.shared.status.lock().unwrap().clone()
        }
        pub fn shutdown(&self) {
            self.post(WM_QUIT, 0);
        }
    }

    fn with_ctx<R>(f: impl FnOnce(&mut HookCtx) -> R) -> Option<R> {
        CTX.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
    }

    fn update_foreground(ctx: &mut HookCtx, hwnd: HWND) {
        let raw = hwnd.0 as isize;
        if raw == ctx.last_fg {
            return;
        }
        ctx.last_fg = raw;
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        ctx.fg_exe = crate::process_monitor::exe_name_for_pid(pid);
        ctx.engine.own_window = pid == std::process::id();
        ctx.engine.set_foreground(ctx.fg_exe.as_deref());
    }

    unsafe extern "system" fn win_event_proc(
        _hook: HWINEVENTHOOK,
        _event: u32,
        hwnd: HWND,
        _id_object: i32,
        _id_child: i32,
        _thread: u32,
        _time: u32,
    ) {
        with_ctx(|ctx| update_foreground(ctx, hwnd));
    }

    /// Cached-foreground check used inside the callbacks: one cheap
    /// `GetForegroundWindow` compare; the `.exe` lookup only runs if the
    /// window changed and the WinEvent has not caught up yet.
    fn refresh_foreground(ctx: &mut HookCtx) {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0 as isize != ctx.last_fg {
            update_foreground(ctx, hwnd);
        }
    }

    fn dispatch(ev: InputEvent) -> Verdict {
        with_ctx(|ctx| {
            refresh_foreground(ctx);
            let tx = &ctx.tx;
            let mut send_failed = false;
            let v = ctx.engine.handle(ev, &mut |cmd| {
                if tx.try_send(cmd).is_err() {
                    send_failed = true;
                }
            });
            if send_failed {
                // Worker is jammed: never eat input we cannot act on.
                Verdict::Pass
            } else {
                v
            }
        })
        .unwrap_or(Verdict::Pass)
    }

    unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 {
            let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            let ours = info.dwExtraInfo == RUSTMOUSE_MAGIC;
            let injected_by_others = info.flags & LLMHF_INJECTED != 0;
            if !ours && !injected_by_others {
                let hi = (info.mouseData >> 16) as u16;
                let ev = match wparam.0 as u32 {
                    WM_LBUTTONDOWN => Some(InputEvent::PrimaryDown {
                        x: info.pt.x,
                        y: info.pt.y,
                    }),
                    WM_MBUTTONDOWN => Some(InputEvent::ButtonDown(MouseButton::Middle)),
                    WM_MBUTTONUP => Some(InputEvent::ButtonUp(MouseButton::Middle)),
                    WM_XBUTTONDOWN | WM_XBUTTONUP => {
                        let b = if hi == 1 {
                            MouseButton::X1
                        } else {
                            MouseButton::X2
                        };
                        Some(if wparam.0 as u32 == WM_XBUTTONDOWN {
                            InputEvent::ButtonDown(b)
                        } else {
                            InputEvent::ButtonUp(b)
                        })
                    }
                    WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                        let delta = hi as i16;
                        let vertical = wparam.0 as u32 == WM_MOUSEWHEEL;
                        let dir = match (vertical, delta > 0) {
                            (true, true) => WheelDir::Up,
                            (true, false) => WheelDir::Down,
                            (false, true) => WheelDir::Right,
                            (false, false) => WheelDir::Left,
                        };
                        Some(InputEvent::Wheel {
                            dir,
                            delta: delta.unsigned_abs(),
                        })
                    }
                    _ => None,
                };
                if let Some(ev) = ev {
                    if dispatch(ev) == Verdict::Swallow {
                        return LRESULT(1);
                    }
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 {
            let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let ours = info.dwExtraInfo == RUSTMOUSE_MAGIC;
            let injected_by_others = info.flags.0 & LLKHF_INJECTED.0 != 0;
            if !ours && !injected_by_others && info.vkCode < 255 {
                let vk = info.vkCode as u8;
                let ev = match wparam.0 as u32 {
                    WM_KEYDOWN | WM_SYSKEYDOWN => Some(InputEvent::KeyDown {
                        vk,
                        time: info.time,
                    }),
                    WM_KEYUP | WM_SYSKEYUP => Some(InputEvent::KeyUp {
                        vk,
                        time: info.time,
                    }),
                    _ => None,
                };
                if let Some(ev) = ev {
                    if dispatch(ev) == Verdict::Swallow {
                        return LRESULT(1);
                    }
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    #[derive(Default)]
    struct Hooks {
        mouse: Option<HHOOK>,
        keyboard: Option<HHOOK>,
    }

    impl Hooks {
        fn install(&mut self) -> Result<(), String> {
            unsafe {
                let module = GetModuleHandleW(None).map_err(|e| e.to_string())?;
                if self.mouse.is_none() {
                    self.mouse = Some(
                        SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(module.into()), 0)
                            .map_err(|e| format!("WH_MOUSE_LL: {e}"))?,
                    );
                }
                if self.keyboard.is_none() {
                    match SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(keyboard_proc),
                        Some(module.into()),
                        0,
                    ) {
                        Ok(h) => self.keyboard = Some(h),
                        Err(e) => {
                            self.uninstall();
                            return Err(format!("WH_KEYBOARD_LL: {e}"));
                        }
                    }
                }
            }
            Ok(())
        }

        /// Real removal: after this RustMouse has no hook attached at all.
        fn uninstall(&mut self) {
            unsafe {
                if let Some(h) = self.mouse.take() {
                    let _ = UnhookWindowsHookEx(h);
                }
                if let Some(h) = self.keyboard.take() {
                    let _ = UnhookWindowsHookEx(h);
                }
            }
        }

        fn installed(&self) -> bool {
            self.mouse.is_some() && self.keyboard.is_some()
        }
    }

    fn hook_thread(
        rules: Arc<Ruleset>,
        tx: Sender<WorkerCmd>,
        notifier: Notifier,
        shared: Arc<Shared>,
        id_tx: Sender<u32>,
    ) {
        unsafe {
            // Make sure this thread has a message queue before anyone posts.
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        }
        let _ = id_tx.send(unsafe { GetCurrentThreadId() });

        CTX.with(|c| {
            *c.borrow_mut() = Some(HookCtx {
                engine: RuleEngine::new(rules),
                tx: tx.clone(),
                last_fg: 0,
                fg_exe: None,
            })
        });

        let win_event = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        let hotkey_ok = unsafe {
            RegisterHotKey(
                None,
                PANIC_HOTKEY_ID,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                u32::from(VK_ESCAPE.0),
            )
            .is_ok()
        };
        if !hotkey_ok {
            notifier.send(UiEvent::Error(
                "No se pudo registrar Ctrl+Alt+Esc (¿lo usa otra app?). Usa el menú de la bandeja para pausar.".into(),
            ));
        }

        let mut state = EngineState::default();
        let mut hooks = Hooks::default();

        let apply = |state: &EngineState, hooks: &mut Hooks| {
            if state.hooks_wanted() {
                if let Err(e) = hooks.install() {
                    notifier.send(UiEvent::Error(format!(
                        "No se pudieron instalar los hooks: {e}"
                    )));
                }
            } else if hooks.installed() || hooks.mouse.is_some() || hooks.keyboard.is_some() {
                hooks.uninstall();
                with_ctx(|ctx| {
                    ctx.engine.reset();
                    ctx.engine.capture_armed = false;
                });
                let _ = tx.try_send(WorkerCmd::ReleaseAll);
            }
            let status = if hooks.installed() || !state.hooks_wanted() {
                state.status()
            } else {
                HookStatus::Paused
            };
            let changed = {
                let mut s = shared.status.lock().unwrap();
                let changed = *s != status;
                *s = status.clone();
                changed
            };
            if changed {
                notifier.send(UiEvent::Status(status));
            }
        };
        apply(&state, &mut hooks);

        let mut msg = MSG::default();
        loop {
            let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if r.0 <= 0 {
                break; // WM_QUIT or error
            }
            match msg.message {
                WM_RM_RELOAD => {
                    if let Some(rules) = shared.next_rules.lock().unwrap().take() {
                        with_ctx(|ctx| {
                            let exe = ctx.fg_exe.clone();
                            ctx.engine.set_rules(rules, exe.as_deref());
                            ctx.engine.reset_pending();
                        });
                        let _ = tx.try_send(WorkerCmd::ReleaseAll);
                    }
                }
                WM_RM_TOGGLE_PAUSE => {
                    state.manual_pause = !state.manual_pause;
                    apply(&state, &mut hooks);
                }
                WM_HOTKEY if msg.wParam.0 as i32 == PANIC_HOTKEY_ID => {
                    state.manual_pause = !state.manual_pause;
                    apply(&state, &mut hooks);
                }
                WM_RM_GAME => {
                    state.game = shared.game.lock().unwrap().clone();
                    apply(&state, &mut hooks);
                }
                WM_RM_CAPTURE => {
                    let on = msg.wParam.0 != 0 && hooks.installed();
                    with_ctx(|ctx| ctx.engine.capture_armed = on);
                    if msg.wParam.0 != 0 && !on {
                        notifier.send(UiEvent::Captured(Err("los hooks están pausados".into())));
                    }
                }
                WM_RM_RECORD => {
                    with_ctx(|ctx| ctx.engine.recording = msg.wParam.0 != 0);
                }
                WM_RM_WATCH => {
                    with_ctx(|ctx| ctx.engine.watching = msg.wParam.0 != 0);
                }
                _ => {}
            }
        }

        hooks.uninstall();
        unsafe {
            if !win_event.is_invalid() {
                let _ = UnhookWinEvent(win_event);
            }
            if hotkey_ok {
                let _ = UnregisterHotKey(None, PANIC_HOTKEY_ID);
            }
        }
        let _ = tx.try_send(WorkerCmd::ReleaseAll);
        CTX.with(|c| c.borrow_mut().take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::keys::vk;

    const CFG: &str = r#"
[[macros]]
name = "M"
steps = [ { KeyDown = "A" }, { KeyUp = "A" } ]

[[profiles]]
name = "Global"
bindings = [
  { trigger = "XButton1", action = { type = "KeyCombo", keys = "Alt+Left" } },
  { trigger = "MButton", action = { type = "Disabled" } },
  { trigger = "WheelUp", action = { type = "Default" } },
  { trigger = "F13", action = { type = "Macro", name = "M" } },
  { trigger = "Ctrl+F14", action = { type = "Media", key = "Mute" } },
]
[[profiles.modes]]
name = "Navegación"
hold = "XButton2"
bindings = [
  { trigger = "WheelUp", action = { type = "KeyCombo", keys = "Ctrl+Shift+Tab" } },
  { trigger = "WheelDown", action = { type = "KeyCombo", keys = "Ctrl+Tab" } },
]

[[profiles]]
name = "Chrome"
exe = "chrome.exe"
bindings = [
  { trigger = "XButton1", action = { type = "Default" } },
]
[[profiles.modes]]
name = "Alt"
hold = "Alt"
bindings = [ { trigger = "WheelDown", action = { type = "Media", key = "VolumeDown" } } ]
"#;

    fn engine() -> RuleEngine {
        let cfg = Config::from_toml_str(CFG).unwrap();
        RuleEngine::new(Arc::new(Ruleset::compile(&cfg)))
    }

    fn run(e: &mut RuleEngine, ev: InputEvent) -> (Verdict, Vec<WorkerCmd>) {
        let mut out = Vec::new();
        let v = e.handle(ev, &mut |c| out.push(c));
        (v, out)
    }

    #[test]
    fn unmapped_and_primary_always_pass() {
        let mut e = engine();
        assert_eq!(
            run(&mut e, InputEvent::PrimaryDown { x: 0, y: 0 }).0,
            Verdict::Pass
        );
        assert_eq!(
            run(
                &mut e,
                InputEvent::Wheel {
                    dir: WheelDir::Left,
                    delta: 120
                }
            )
            .0,
            Verdict::Pass
        );
        assert_eq!(
            run(&mut e, InputEvent::KeyDown { vk: b'Q', time: 0 }).0,
            Verdict::Pass
        );
        assert_eq!(
            run(&mut e, InputEvent::KeyUp { vk: b'Q', time: 0 }).0,
            Verdict::Pass
        );
    }

    #[test]
    fn button_press_release_pairs() {
        let mut e = engine();
        let (v, cmds) = run(&mut e, InputEvent::ButtonDown(MouseButton::X1));
        assert_eq!(v, Verdict::Swallow);
        let id = match &cmds[..] {
            [WorkerCmd::Press { id, .. }] => *id,
            other => panic!("{other:?}"),
        };
        let (v, cmds) = run(&mut e, InputEvent::ButtonUp(MouseButton::X1));
        assert_eq!(v, Verdict::Swallow);
        assert!(matches!(&cmds[..], [WorkerCmd::Release { id: r, .. }] if *r == id));
        // Disabled swallows without commands
        assert_eq!(
            run(&mut e, InputEvent::ButtonDown(MouseButton::Middle)),
            (Verdict::Swallow, vec![])
        );
    }

    impl PartialEq for WorkerCmd {
        fn eq(&self, other: &Self) -> bool {
            format!("{self:?}") == format!("{other:?}")
        }
    }

    #[test]
    fn modifier_mode_with_button() {
        let mut e = engine();
        // Base: WheelUp = Default → passes.
        assert_eq!(
            run(
                &mut e,
                InputEvent::Wheel {
                    dir: WheelDir::Up,
                    delta: 120
                }
            )
            .0,
            Verdict::Pass
        );
        // Hold XButton2 → Navegación.
        assert_eq!(
            run(&mut e, InputEvent::ButtonDown(MouseButton::X2)),
            (Verdict::Swallow, vec![])
        );
        assert_eq!(e.active_mode(), Some(0));
        let (v, cmds) = run(
            &mut e,
            InputEvent::Wheel {
                dir: WheelDir::Up,
                delta: 120,
            },
        );
        assert_eq!(v, Verdict::Swallow);
        assert!(matches!(&cmds[..], [WorkerCmd::Tap { .. }]));
        // Modes fall back to base bindings for what they don't define.
        let (_, cmds) = run(&mut e, InputEvent::ButtonDown(MouseButton::X1));
        assert!(matches!(&cmds[..], [WorkerCmd::Press { .. }]));
        run(&mut e, InputEvent::ButtonUp(MouseButton::X1));
        // Release the mode key: used, so no replay.
        assert_eq!(
            run(&mut e, InputEvent::ButtonUp(MouseButton::X2)),
            (Verdict::Swallow, vec![])
        );
        assert_eq!(e.active_mode(), None);
    }

    #[test]
    fn tapped_mode_button_replays_click() {
        let mut e = engine();
        run(&mut e, InputEvent::ButtonDown(MouseButton::X2));
        let (_, cmds) = run(&mut e, InputEvent::ButtonUp(MouseButton::X2));
        assert!(matches!(
            &cmds[..],
            [WorkerCmd::ReplayButton(MouseButton::X2)]
        ));
    }

    #[test]
    fn hires_wheel_accumulates_to_notches() {
        let mut e = engine();
        run(&mut e, InputEvent::ButtonDown(MouseButton::X2));
        let mut taps = 0;
        for _ in 0..8 {
            let (v, cmds) = run(
                &mut e,
                InputEvent::Wheel {
                    dir: WheelDir::Down,
                    delta: 30,
                },
            );
            assert_eq!(v, Verdict::Swallow);
            taps += cmds.len();
        }
        assert_eq!(taps, 2);
    }

    #[test]
    fn keyboard_combos_need_exact_modifiers_and_ignore_autorepeat() {
        let mut e = engine();
        let (v, cmds) = run(
            &mut e,
            InputEvent::KeyDown {
                vk: vk::F13,
                time: 0,
            },
        );
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(cmds.len(), 1);
        // auto-repeat
        let (v, cmds) = run(
            &mut e,
            InputEvent::KeyDown {
                vk: vk::F13,
                time: 30,
            },
        );
        assert_eq!((v, cmds.len()), (Verdict::Swallow, 0));
        let (_, cmds) = run(
            &mut e,
            InputEvent::KeyUp {
                vk: vk::F13,
                time: 60,
            },
        );
        assert!(matches!(&cmds[..], [WorkerCmd::Release { .. }]));

        // F14 alone is not bound; Ctrl+F14 is.
        assert_eq!(
            run(&mut e, InputEvent::KeyDown { vk: 0x7D, time: 0 }).0,
            Verdict::Pass
        );
        run(&mut e, InputEvent::KeyUp { vk: 0x7D, time: 0 });
        assert_eq!(
            run(
                &mut e,
                InputEvent::KeyDown {
                    vk: vk::LCONTROL,
                    time: 0
                }
            )
            .0,
            Verdict::Pass
        );
        assert_eq!(
            run(&mut e, InputEvent::KeyDown { vk: 0x7D, time: 0 }).0,
            Verdict::Swallow
        );
        assert_eq!(
            run(&mut e, InputEvent::KeyUp { vk: 0x7D, time: 0 }).0,
            Verdict::Swallow
        );
        // Ctrl itself always passes, also on release.
        assert_eq!(
            run(
                &mut e,
                InputEvent::KeyUp {
                    vk: vk::LCONTROL,
                    time: 0
                }
            )
            .0,
            Verdict::Pass
        );
    }

    #[test]
    fn per_app_profile_overrides_and_inherits_global() {
        let mut e = engine();
        e.set_foreground(Some("CHROME.EXE"));
        assert_eq!(e.profile_exe(), Some("chrome.exe"));
        // Overridden to Default.
        assert_eq!(
            run(&mut e, InputEvent::ButtonDown(MouseButton::X1)).0,
            Verdict::Pass
        );
        assert_eq!(
            run(&mut e, InputEvent::ButtonUp(MouseButton::X1)).0,
            Verdict::Pass
        );
        // Inherited from Global.
        assert_eq!(
            run(&mut e, InputEvent::ButtonDown(MouseButton::Middle)).0,
            Verdict::Swallow
        );
        // App mode held via Alt (keyboard modifier passes through).
        assert_eq!(
            run(
                &mut e,
                InputEvent::KeyDown {
                    vk: vk::LMENU,
                    time: 0
                }
            )
            .0,
            Verdict::Pass
        );
        assert_eq!(e.active_mode(), Some(0));
        let (v, cmds) = run(
            &mut e,
            InputEvent::Wheel {
                dir: WheelDir::Down,
                delta: 120,
            },
        );
        assert_eq!(v, Verdict::Swallow);
        match &cmds[..] {
            [WorkerCmd::Tap { mods, .. }] => assert!(mods.mods().contains(crate::keys::Mods::ALT)),
            other => panic!("{other:?}"),
        }
        // Global's XButton2 mode is still available in Chrome.
        run(
            &mut e,
            InputEvent::KeyUp {
                vk: vk::LMENU,
                time: 0,
            },
        );
        run(&mut e, InputEvent::ButtonDown(MouseButton::X2));
        assert!(e.active_mode().is_some());

        e.set_foreground(Some("notepad.exe"));
        assert_eq!(e.profile_exe(), None);
    }

    #[test]
    fn only_the_active_general_profile_applies() {
        let mut cfg = Config::default();
        let x2 = InputEvent::ButtonDown(MouseButton::X2);
        let mut e = RuleEngine::new(Arc::new(Ruleset::compile(&cfg)));
        assert_eq!(run(&mut e, x2), (Verdict::Pass, vec![]));

        cfg.general.active_profile = Some("Trabajo".into());
        cfg.profiles.push(Profile {
            exe: Some("chrome.exe".into()),
            ..Profile::general("Chrome")
        });
        for exe in [None, Some("chrome.exe"), Some("otra.exe")] {
            let mut e = RuleEngine::new(Arc::new(Ruleset::compile(&cfg)));
            e.set_foreground(exe);
            let (v, cmds) = run(&mut e, x2);
            assert_eq!(v, Verdict::Swallow, "{exe:?}");
            assert!(matches!(&cmds[..], [WorkerCmd::Press { .. }]), "{exe:?}");
        }
    }

    #[test]
    fn settings_window_identifies_triggers() {
        let mut e = engine();
        e.watching = true;
        let seen = |trigger, down| WorkerCmd::Seen { trigger, down };
        let x1 = Trigger::Mouse(MouseButton::X1);

        // Another app in front: reported, and the action still runs.
        let (_, cmds) = run(&mut e, InputEvent::ButtonDown(MouseButton::X1));
        assert_eq!(cmds[0], seen(x1, true));
        assert!(matches!(cmds[1], WorkerCmd::Press { .. }));
        // The window comes to the front before the release: still released.
        e.own_window = true;
        let (_, cmds) = run(&mut e, InputEvent::ButtonUp(MouseButton::X1));
        assert_eq!(cmds[0], seen(x1, false));
        assert!(matches!(cmds[1], WorkerCmd::Release { .. }));

        // Our window in front: only reported.
        assert_eq!(
            run(&mut e, InputEvent::ButtonDown(MouseButton::X1)),
            (Verdict::Swallow, vec![seen(x1, true)])
        );
        assert_eq!(
            run(&mut e, InputEvent::ButtonUp(MouseButton::X1)),
            (Verdict::Swallow, vec![seen(x1, false)])
        );
        let wheel = InputEvent::Wheel {
            dir: WheelDir::Up,
            delta: 120,
        };
        let up = Trigger::Wheel(WheelDir::Up);
        assert_eq!(run(&mut e, wheel), (Verdict::Pass, vec![seen(up, true)]));
        let (v, cmds) = run(
            &mut e,
            InputEvent::KeyDown {
                vk: vk::F13,
                time: 0,
            },
        );
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(cmds, vec![seen("F13".parse().unwrap(), true)]);

        // Window closed: nothing is reported.
        e.watching = false;
        let (_, cmds) = run(&mut e, InputEvent::ButtonDown(MouseButton::X2));
        assert!(cmds.is_empty());
    }

    #[test]
    fn capture_and_recording() {
        let mut e = engine();
        e.capture_armed = true;
        let (v, cmds) = run(&mut e, InputEvent::PrimaryDown { x: 5, y: 6 });
        assert_eq!(v, Verdict::Pass, "the capture click is never blocked");
        assert!(matches!(&cmds[..], [WorkerCmd::Capture { x: 5, y: 6 }]));
        assert!(!e.capture_armed);

        e.recording = true;
        let (_, cmds) = run(&mut e, InputEvent::KeyDown { vk: b'Z', time: 10 });
        assert!(matches!(
            &cmds[..],
            [WorkerCmd::Record {
                vk: b'Z',
                down: true,
                time_ms: 10
            }]
        ));
    }

    #[test]
    fn reset_forgets_pending() {
        let mut e = engine();
        run(&mut e, InputEvent::ButtonDown(MouseButton::X1));
        e.reset();
        assert_eq!(
            run(&mut e, InputEvent::ButtonUp(MouseButton::X1)),
            (Verdict::Pass, vec![])
        );
    }

    #[test]
    fn magic_is_rmou() {
        assert_eq!(&RUSTMOUSE_MAGIC.to_be_bytes()[4..], b"RMOU");
    }
}
