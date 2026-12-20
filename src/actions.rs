//! Actions and the worker that performs them.
//!
//! The low-level hook callbacks never inject input themselves: they push a
//! [`WorkerCmd`] onto a channel and return. The worker thread owns an
//! [`ActionRunner`], which decides *what* to press and *when* (combos,
//! macros with delays, hold-to-repeat, toggle), and an [`Output`] that does
//! the actual `SendInput` on Windows. The runner is pure logic and is fully
//! unit-tested with a fake output and a fake clock.

use std::sync::Arc;

use crate::config::{Action, Config, MacroMode, MacroStep, MouseButton};
use crate::keys::{vk, KeyCombo, ModKeys, Mods};

/// An action ready to run: macros are resolved and shared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeAction {
    Default,
    Disabled,
    KeyCombo(KeyCombo),
    Macro(RuntimeMacro),
    Media(u8),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeMacro {
    pub name: String,
    pub steps: Arc<[MacroStep]>,
    pub mode: MacroMode,
    pub ignore_delays: bool,
    pub repeat_delay_ms: u32,
}

impl RuntimeAction {
    /// `cfg` must already be validated; an unknown macro becomes `Disabled`.
    pub fn compile(action: &Action, cfg: &Config) -> RuntimeAction {
        match action {
            Action::Default => RuntimeAction::Default,
            Action::Disabled => RuntimeAction::Disabled,
            Action::KeyCombo { keys } => RuntimeAction::KeyCombo(keys.0),
            Action::Media { key } => RuntimeAction::Media(key.vk()),
            Action::Macro {
                name,
                mode,
                ignore_delays,
                repeat_delay_ms,
            } => match cfg.find_macro(name) {
                Some(def) => RuntimeAction::Macro(RuntimeMacro {
                    name: name.clone(),
                    steps: def.steps.clone().into(),
                    mode: *mode,
                    ignore_delays: *ignore_delays,
                    repeat_delay_ms: *repeat_delay_ms,
                }),
                None => RuntimeAction::Disabled,
            },
        }
    }
}

/// Messages from the hook thread (and UI) to the action worker.
#[derive(Clone, Debug)]
pub enum WorkerCmd {
    /// A held trigger went down. `id` identifies the binding.
    Press {
        id: u32,
        action: Arc<RuntimeAction>,
        mods: ModKeys,
    },
    /// The same trigger went up.
    Release {
        id: u32,
        mods: ModKeys,
    },
    /// A trigger without a "held" phase (wheel notch).
    Tap {
        id: u32,
        action: Arc<RuntimeAction>,
        mods: ModKeys,
    },
    /// Re-send a mode button's own click (pressed and released without
    /// using the mode).
    ReplayButton(MouseButton),
    /// "Capturar ventana": the user clicked at this screen point.
    Capture {
        x: i32,
        y: i32,
    },
    /// Macro recorder: a physical key event.
    Record {
        vk: u8,
        down: bool,
        time_ms: u32,
    },
    /// Hooks were removed or the config changed: let go of everything.
    ReleaseAll,
    Shutdown,
}

/// Where the runner sends input. On Windows this is `SendInput`.
pub trait Output {
    fn key(&mut self, vk: u8, down: bool);
    fn button(&mut self, button: MouseButton, down: bool);
}

#[derive(Debug)]
struct HeldCombo {
    id: u32,
    key: Option<u8>,
    /// Modifiers we pressed for the combo (and must release).
    pressed_mods: Vec<u8>,
    /// Physical modifiers we temporarily released (to restore if still held).
    released: ModKeys,
}

#[derive(Debug)]
struct Running {
    id: u32,
    steps: Arc<[MacroStep]>,
    idx: usize,
    next_at: u64,
    repeat: bool,
    /// Toggle macros keep running when the trigger is released.
    toggle: bool,
    ignore_delays: bool,
    repeat_delay_ms: u32,
    /// Keys this macro currently holds down, released on stop.
    pressed: Vec<u8>,
}

/// Decides what to inject and when. Time is passed in as milliseconds from
/// any monotonic origin.
#[derive(Debug, Default)]
pub struct ActionRunner {
    held: Vec<HeldCombo>,
    running: Vec<Running>,
}

fn press_combo(combo: &KeyCombo, phys: ModKeys, out: &mut dyn Output) -> (Vec<u8>, ModKeys) {
    // Physical modifiers the combo does not want (e.g. the user holds Alt
    // as a mode key but the combo is Ctrl+Tab) are released first.
    let mut released = ModKeys::default();
    for (i, (_, generic)) in crate::keys::MOD_KEY_TABLE.iter().enumerate() {
        if phys.0 & (1 << i) != 0 && !combo.mods.contains(*generic) {
            released.0 |= 1 << i;
        }
    }
    let rel_mods = released.mods();
    if rel_mods.contains(Mods::ALT) || rel_mods.contains(Mods::WIN) {
        // Stops a lone Alt/Win release from opening a menu.
        out.key(vk::MENU_MASK, true);
        out.key(vk::MENU_MASK, false);
    }
    for k in released.keys() {
        out.key(k, false);
    }
    let held_mods = phys.mods();
    let mut pressed_mods = Vec::new();
    for (generic, k) in [
        (Mods::CTRL, vk::LCONTROL),
        (Mods::SHIFT, vk::LSHIFT),
        (Mods::ALT, vk::LMENU),
        (Mods::WIN, vk::LWIN),
    ] {
        if combo.mods.contains(generic) && !held_mods.contains(generic) {
            out.key(k, true);
            pressed_mods.push(k);
        }
    }
    if let Some(key) = combo.key {
        out.key(key.0, true);
    }
    (pressed_mods, released)
}

fn release_combo(h: &HeldCombo, still_held: Option<ModKeys>, out: &mut dyn Output) {
    if let Some(k) = h.key {
        out.key(k, false);
    }
    for k in h.pressed_mods.iter().rev() {
        out.key(*k, false);
    }
    if let Some(still) = still_held {
        for k in h.released.intersect(still).keys() {
            out.key(k, true);
        }
    }
}

impl ActionRunner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_running(&self, id: u32) -> bool {
        self.running.iter().any(|r| r.id == id)
    }

    pub fn press(
        &mut self,
        id: u32,
        action: &RuntimeAction,
        mods: ModKeys,
        now: u64,
        out: &mut dyn Output,
    ) {
        match action {
            RuntimeAction::Default | RuntimeAction::Disabled => {}
            RuntimeAction::KeyCombo(c) => {
                if self.held.iter().any(|h| h.id == id) {
                    return;
                }
                let (pressed_mods, released) = press_combo(c, mods, out);
                self.held.push(HeldCombo {
                    id,
                    key: c.key.map(|k| k.0),
                    pressed_mods,
                    released,
                });
            }
            RuntimeAction::Media(v) => {
                out.key(*v, true);
                out.key(*v, false);
            }
            RuntimeAction::Macro(m) => match m.mode {
                MacroMode::OneShot => self.start(id, m, false, now, out),
                MacroMode::HoldToRepeat => self.start(id, m, true, now, out),
                MacroMode::Toggle => {
                    if self.is_running(id) {
                        self.stop(id, out);
                    } else {
                        self.start(id, m, true, now, out);
                    }
                }
            },
        }
    }

    pub fn release(&mut self, id: u32, mods: ModKeys, _now: u64, out: &mut dyn Output) {
        if let Some(pos) = self.held.iter().position(|h| h.id == id) {
            let h = self.held.remove(pos);
            release_combo(&h, Some(mods), out);
        }
        // Only hold-to-repeat stops on release; one-shot finishes, toggle waits.
        if self
            .running
            .iter()
            .any(|r| r.id == id && r.repeat && !r.toggle)
        {
            self.stop(id, out);
        }
    }

    /// Wheel notches: press and release at once. Hold-to-repeat behaves
    /// like one-shot; toggle still toggles.
    pub fn tap(
        &mut self,
        id: u32,
        action: &RuntimeAction,
        mods: ModKeys,
        now: u64,
        out: &mut dyn Output,
    ) {
        match action {
            RuntimeAction::Macro(m) if m.mode == MacroMode::Toggle => {
                self.press(id, action, mods, now, out)
            }
            RuntimeAction::Macro(m) => self.start(id, m, false, now, out),
            RuntimeAction::KeyCombo(_) => {
                self.press(id, action, mods, now, out);
                self.release(id, mods, now, out);
            }
            other => self.press(id, other, mods, now, out),
        }
    }

    fn start(&mut self, id: u32, m: &RuntimeMacro, repeat: bool, now: u64, out: &mut dyn Output) {
        if self.is_running(id) {
            return;
        }
        let mut r = Running {
            id,
            steps: m.steps.clone(),
            idx: 0,
            next_at: now,
            repeat,
            toggle: m.mode == MacroMode::Toggle,
            ignore_delays: m.ignore_delays,
            repeat_delay_ms: m.repeat_delay_ms.max(crate::config::MIN_REPEAT_DELAY_MS),
            pressed: Vec::new(),
        };
        let alive = advance(&mut r, now, out);
        if alive {
            self.running.push(r);
        }
    }

    fn stop(&mut self, id: u32, out: &mut dyn Output) {
        if let Some(pos) = self.running.iter().position(|r| r.id == id) {
            let r = self.running.remove(pos);
            for k in r.pressed.iter().rev() {
                out.key(*k, false);
            }
        }
    }

    /// Runs whatever is due. Returns when it next needs to be called.
    pub fn tick(&mut self, now: u64, out: &mut dyn Output) -> Option<u64> {
        self.running.retain_mut(|r| advance(r, now, out));
        self.next_deadline()
    }

    pub fn next_deadline(&self) -> Option<u64> {
        self.running.iter().map(|r| r.next_at).min()
    }

    /// Releases every key we hold and stops every macro. Physical modifiers
    /// we released are *not* re-pressed: after an unhook we cannot know
    /// whether the user still holds them.
    pub fn release_all(&mut self, out: &mut dyn Output) {
        for h in std::mem::take(&mut self.held).iter().rev() {
            release_combo(h, None, out);
        }
        let ids: Vec<u32> = self.running.iter().map(|r| r.id).collect();
        for id in ids {
            self.stop(id, out);
        }
    }

    #[cfg(test)]
    pub fn is_idle(&self) -> bool {
        self.held.is_empty() && self.running.is_empty()
    }
}

/// Executes due steps. Returns `false` when the macro has finished.
fn advance(r: &mut Running, now: u64, out: &mut dyn Output) -> bool {
    // Bound the work per call so a broken macro can never spin forever.
    let mut budget = crate::config::MAX_MACRO_STEPS * 2;
    while r.next_at <= now && budget > 0 {
        budget -= 1;
        if r.idx >= r.steps.len() {
            // End of one run: never leave keys stuck between runs.
            for k in r.pressed.drain(..).rev() {
                out.key(k, false);
            }
            if !r.repeat {
                return false;
            }
            r.idx = 0;
            r.next_at = now + u64::from(r.repeat_delay_ms);
            continue;
        }
        let step = r.steps[r.idx];
        r.idx += 1;
        match step {
            MacroStep::KeyDown(k) => {
                out.key(k.0 .0, true);
                if !r.pressed.contains(&k.0 .0) {
                    r.pressed.push(k.0 .0);
                }
            }
            MacroStep::KeyUp(k) => {
                out.key(k.0 .0, false);
                r.pressed.retain(|p| *p != k.0 .0);
            }
            MacroStep::DelayMs(d) => {
                if !r.ignore_delays && d > 0 {
                    r.next_at = now + u64::from(d);
                }
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Windows worker
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub use win::spawn_worker;

#[cfg(windows)]
mod win {
    use super::*;
    use crate::hook::RUSTMOUSE_MAGIC;
    use crate::{Notifier, UiEvent};
    use crossbeam_channel::{Receiver, RecvTimeoutError};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
        KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC,
        MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP,
        MOUSEINPUT, VIRTUAL_KEY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetWindowThreadProcessId, WindowFromPoint, GA_ROOT,
    };

    const XBUTTON1: u32 = 1;
    const XBUTTON2: u32 = 2;

    /// Injects input with `dwExtraInfo = RUSTMOUSE_MAGIC` so our own hooks
    /// ignore it (no feedback loops).
    pub struct SendInputOutput;

    impl Output for SendInputOutput {
        fn key(&mut self, vk_code: u8, down: bool) {
            let scan = unsafe { MapVirtualKeyW(u32::from(vk_code), MAPVK_VK_TO_VSC) } as u16;
            let mut flags = KEYBD_EVENT_FLAGS(0);
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }
            if crate::keys::is_extended_vk(vk_code) {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            let input = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(u16::from(vk_code)),
                        wScan: scan,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: RUSTMOUSE_MAGIC,
                    },
                },
            };
            unsafe {
                SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
            }
        }

        fn button(&mut self, button: MouseButton, down: bool) {
            let (flags, data) = match (button, down) {
                (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                (MouseButton::X1, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
                (MouseButton::X1, false) => (MOUSEEVENTF_XUP, XBUTTON1),
                (MouseButton::X2, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
                (MouseButton::X2, false) => (MOUSEEVENTF_XUP, XBUTTON2),
            };
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: data,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: RUSTMOUSE_MAGIC,
                    },
                },
            };
            unsafe {
                SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
            }
        }
    }

    fn exe_at_point(x: i32, y: i32) -> Option<String> {
        unsafe {
            let hwnd = WindowFromPoint(POINT { x, y });
            if hwnd.is_invalid() {
                return None;
            }
            let root = GetAncestor(hwnd, GA_ROOT);
            let target = if root.is_invalid() { hwnd } else { root };
            let mut pid = 0u32;
            GetWindowThreadProcessId(target, Some(&mut pid));
            crate::process_monitor::exe_name_for_pid(pid)
        }
    }

    /// The action worker: the only thread that calls `SendInput`.
    pub fn spawn_worker(
        rx: Receiver<WorkerCmd>,
        notifier: Notifier,
    ) -> std::thread::JoinHandle<()> {
        std::thread::Builder::new()
            .name("rustmouse-actions".into())
            .spawn(move || {
                let origin = Instant::now();
                let now = || origin.elapsed().as_millis() as u64;
                let mut runner = ActionRunner::new();
                let mut out = SendInputOutput;
                loop {
                    let msg = match runner.next_deadline() {
                        Some(at) => {
                            let wait = at.saturating_sub(now());
                            match rx.recv_timeout(Duration::from_millis(wait)) {
                                Ok(m) => Some(m),
                                Err(RecvTimeoutError::Timeout) => None,
                                Err(RecvTimeoutError::Disconnected) => break,
                            }
                        }
                        None => match rx.recv() {
                            Ok(m) => Some(m),
                            Err(_) => break,
                        },
                    };
                    if let Some(msg) = msg {
                        let t = now();
                        match msg {
                            WorkerCmd::Press { id, action, mods } => {
                                runner.press(id, &action, mods, t, &mut out)
                            }
                            WorkerCmd::Release { id, mods } => {
                                runner.release(id, mods, t, &mut out)
                            }
                            WorkerCmd::Tap { id, action, mods } => {
                                runner.tap(id, &action, mods, t, &mut out)
                            }
                            WorkerCmd::ReplayButton(b) => {
                                out.button(b, true);
                                out.button(b, false);
                            }
                            WorkerCmd::Capture { x, y } => {
                                let res = exe_at_point(x, y)
                                    .ok_or_else(|| "no se pudo identificar la ventana".to_string());
                                notifier.send(UiEvent::Captured(res));
                            }
                            WorkerCmd::Record { vk, down, time_ms } => {
                                notifier.send(UiEvent::Recorded { vk, down, time_ms })
                            }
                            WorkerCmd::ReleaseAll => runner.release_all(&mut out),
                            WorkerCmd::Shutdown => break,
                        }
                    }
                    runner.tick(now(), &mut out);
                }
                runner.release_all(&mut out);
            })
            .expect("spawn action worker")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::KeyString;
    use crate::keys::Key;

    #[derive(Default)]
    struct Rec(Vec<(u8, bool)>);
    impl Output for Rec {
        fn key(&mut self, vk: u8, down: bool) {
            self.0.push((vk, down));
        }
        fn button(&mut self, _b: MouseButton, _down: bool) {}
    }

    fn combo(s: &str) -> RuntimeAction {
        RuntimeAction::KeyCombo(s.parse().unwrap())
    }
    fn mac(mode: MacroMode, steps: Vec<MacroStep>) -> RuntimeAction {
        RuntimeAction::Macro(RuntimeMacro {
            name: "m".into(),
            steps: steps.into(),
            mode,
            ignore_delays: false,
            repeat_delay_ms: 50,
        })
    }
    fn down(c: char) -> MacroStep {
        MacroStep::KeyDown(KeyString(Key(c as u8)))
    }
    fn up(c: char) -> MacroStep {
        MacroStep::KeyUp(KeyString(Key(c as u8)))
    }

    #[test]
    fn combo_press_and_release() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        r.press(1, &combo("Ctrl+C"), ModKeys::default(), 0, &mut o);
        r.release(1, ModKeys::default(), 0, &mut o);
        assert_eq!(
            o.0,
            vec![
                (vk::LCONTROL, true),
                (b'C', true),
                (b'C', false),
                (vk::LCONTROL, false)
            ]
        );
        assert!(r.is_idle());
    }

    #[test]
    fn combo_masks_held_alt_and_restores_it() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        let mut alt = ModKeys::default();
        alt.set(vk::LMENU, true);
        r.tap(7, &combo("Ctrl+Tab"), alt, 0, &mut o);
        assert_eq!(
            o.0,
            vec![
                (vk::MENU_MASK, true),
                (vk::MENU_MASK, false),
                (vk::LMENU, false),
                (vk::LCONTROL, true),
                (vk::TAB, true),
                (vk::TAB, false),
                (vk::LCONTROL, false),
                (vk::LMENU, true),
            ]
        );
    }

    #[test]
    fn combo_does_not_restore_released_modifier() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        let mut alt = ModKeys::default();
        alt.set(vk::LMENU, true);
        r.press(1, &combo("Ctrl+W"), alt, 0, &mut o);
        o.0.clear();
        // The user let go of Alt before releasing the trigger.
        r.release(1, ModKeys::default(), 0, &mut o);
        assert!(!o.0.contains(&(vk::LMENU, true)), "{:?}", o.0);
    }

    #[test]
    fn combo_reuses_held_modifier() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        let mut ctrl = ModKeys::default();
        ctrl.set(vk::RCONTROL, true);
        r.tap(1, &combo("Ctrl+Tab"), ctrl, 0, &mut o);
        assert_eq!(o.0, vec![(vk::TAB, true), (vk::TAB, false)]);
    }

    #[test]
    fn oneshot_macro_respects_delays() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        let m = mac(
            MacroMode::OneShot,
            vec![
                down('A'),
                up('A'),
                MacroStep::DelayMs(100),
                down('B'),
                up('B'),
            ],
        );
        r.press(1, &m, ModKeys::default(), 0, &mut o);
        r.release(1, ModKeys::default(), 0, &mut o);
        assert_eq!(o.0, vec![(b'A', true), (b'A', false)]);
        assert_eq!(r.tick(50, &mut o), Some(100));
        r.tick(100, &mut o);
        assert_eq!(o.0.len(), 4);
        assert!(r.is_idle());
    }

    #[test]
    fn ignore_delays_runs_at_once() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        let RuntimeAction::Macro(mut m) = mac(
            MacroMode::OneShot,
            vec![down('A'), MacroStep::DelayMs(500), up('A')],
        ) else {
            unreachable!()
        };
        m.ignore_delays = true;
        r.press(1, &RuntimeAction::Macro(m), ModKeys::default(), 0, &mut o);
        assert_eq!(o.0, vec![(b'A', true), (b'A', false)]);
        assert!(r.is_idle());
    }

    #[test]
    fn hold_to_repeat_stops_on_release_and_releases_keys() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        let m = mac(
            MacroMode::HoldToRepeat,
            vec![down('A'), MacroStep::DelayMs(10), up('A')],
        );
        r.press(1, &m, ModKeys::default(), 0, &mut o);
        r.tick(10, &mut o); // A up, then waits repeat delay (50)
        r.tick(60, &mut o); // second run: A down
        assert_eq!(o.0, vec![(b'A', true), (b'A', false), (b'A', true)]);
        r.release(1, ModKeys::default(), 61, &mut o);
        assert_eq!(
            o.0.last(),
            Some(&(b'A', false)),
            "key held by the macro is released"
        );
        assert!(r.is_idle());
    }

    #[test]
    fn toggle_runs_until_second_press() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        let m = mac(MacroMode::Toggle, vec![down('A'), up('A')]);
        r.press(1, &m, ModKeys::default(), 0, &mut o);
        r.release(1, ModKeys::default(), 0, &mut o);
        assert!(r.is_running(1), "toggle keeps running after release");
        r.tick(50, &mut o);
        r.tick(100, &mut o);
        assert_eq!(o.0.len(), 6);
        r.press(1, &m, ModKeys::default(), 120, &mut o);
        assert!(r.is_idle());
    }

    #[test]
    fn release_all_lets_go_of_everything() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        r.press(1, &combo("Shift+F13"), ModKeys::default(), 0, &mut o);
        r.press(
            2,
            &mac(
                MacroMode::HoldToRepeat,
                vec![down('X'), MacroStep::DelayMs(1000)],
            ),
            ModKeys::default(),
            0,
            &mut o,
        );
        r.release_all(&mut o);
        assert!(r.is_idle());
        let downs: std::collections::HashSet<u8> =
            o.0.iter().filter(|e| e.1).map(|e| e.0).collect();
        for k in downs {
            let last = o.0.iter().rev().find(|e| e.0 == k).unwrap();
            assert!(!last.1, "key {k:#x} left down");
        }
    }

    #[test]
    fn media_taps() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        r.press(
            1,
            &RuntimeAction::Media(vk::VOLUME_UP),
            ModKeys::default(),
            0,
            &mut o,
        );
        assert_eq!(o.0, vec![(vk::VOLUME_UP, true), (vk::VOLUME_UP, false)]);
    }
}
