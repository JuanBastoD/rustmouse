//! Actions and the worker that performs them.
//!
//! The low-level hook callbacks never inject input themselves: they push a
//! [`WorkerCmd`] onto a channel and return. The worker thread owns an
//! [`ActionRunner`], which decides *what* to press and *when* (combos,
//! macros with delays, hold-to-repeat, toggle), and an [`Output`] that does
//! the actual `SendInput` on Windows. The runner is pure logic and is fully
//! unit-tested with a fake output and a fake clock.

use std::sync::Arc;

use crate::config::{
    Action, ClickButton, Config, KeyString, MacroMode, MacroStep, MouseButton, SendMode, Trigger,
    WheelDir,
};
use crate::keys::{vk, Key, KeyCombo, ModKeys, Mods};

/// Pointer speeds `CycleCursorSpeed` steps through before going back to the
/// user's own setting.
const CYCLE_SPEEDS: [u8; 4] = [4, 7, 13, 17];

/// An action ready to run: macros are resolved and shared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeAction {
    Default,
    Disabled,
    /// Never `Repeat` / `StickyRepeat`: those compile to macros.
    KeyCombo(KeyCombo, SendMode),
    Macro(RuntimeMacro),
    Media(u8),
    Click(ClickButton),
    DoubleClick(ClickButton),
    Wheel(WheelDir),
    HoldButton {
        button: ClickButton,
        sticky: bool,
    },
    CursorSpeed {
        speed: u8,
        sticky: bool,
    },
    CycleCursorSpeed,
    Timed(Arc<RuntimeTimed>),
}

/// Actions chosen by how long the trigger was held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeTimed {
    pub click: RuntimeAction,
    /// `(milliseconds, action)`, ascending.
    pub steps: Vec<(u64, RuntimeAction)>,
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
    /// What the trigger does on its own, for actions that swallowed it.
    fn original(trigger: Trigger) -> RuntimeAction {
        match trigger {
            Trigger::Mouse(b) => RuntimeAction::Click(b.into()),
            Trigger::Wheel(d) => RuntimeAction::Wheel(d),
            Trigger::Key(k) => RuntimeAction::KeyCombo(k, SendMode::OnPress),
        }
    }

    /// A combo that taps itself over and over, as a macro.
    fn repeating(combo: &KeyCombo, mode: MacroMode, repeat_delay_ms: u32) -> RuntimeAction {
        let keys: Vec<KeyString> = combo
            .modifier_vks()
            .map(Key)
            .chain(combo.key)
            .map(KeyString)
            .collect();
        let steps: Vec<MacroStep> = keys
            .iter()
            .map(|k| MacroStep::KeyDown(*k))
            .chain(keys.iter().rev().map(|k| MacroStep::KeyUp(*k)))
            .collect();
        RuntimeAction::Macro(RuntimeMacro {
            name: combo.to_string(),
            steps: steps.into(),
            mode,
            ignore_delays: false,
            repeat_delay_ms,
        })
    }

    /// `cfg` must already be validated; an unknown macro becomes `Disabled`.
    pub fn compile(action: &Action, trigger: Trigger, cfg: &Config) -> RuntimeAction {
        match action {
            Action::Default => RuntimeAction::Default,
            Action::Disabled => RuntimeAction::Disabled,
            Action::KeyCombo {
                keys,
                send,
                repeat_delay_ms,
            } => match send {
                SendMode::Repeat => {
                    Self::repeating(&keys.0, MacroMode::HoldToRepeat, *repeat_delay_ms)
                }
                SendMode::StickyRepeat => {
                    Self::repeating(&keys.0, MacroMode::Toggle, *repeat_delay_ms)
                }
                _ => RuntimeAction::KeyCombo(keys.0, *send),
            },
            Action::Media { key } => RuntimeAction::Media(key.vk()),
            Action::Click { button } => RuntimeAction::Click(*button),
            Action::DoubleClick { button } => RuntimeAction::DoubleClick(*button),
            Action::Wheel { dir } => RuntimeAction::Wheel(*dir),
            Action::HoldButton { button, sticky } => RuntimeAction::HoldButton {
                button: *button,
                sticky: *sticky,
            },
            Action::CursorSpeed { speed, sticky } => RuntimeAction::CursorSpeed {
                speed: *speed,
                sticky: *sticky,
            },
            Action::CycleCursorSpeed => RuntimeAction::CycleCursorSpeed,
            Action::Timed { click, steps } => {
                let nested = |a: &Action| match a {
                    Action::Default => Self::original(trigger),
                    a => Self::compile(a, trigger, cfg),
                };
                RuntimeAction::Timed(Arc::new(RuntimeTimed {
                    click: nested(click),
                    steps: steps
                        .iter()
                        .map(|s| (u64::from(s.after_ms), nested(&s.action)))
                        .collect(),
                }))
            }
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
    /// The settings window is open and this trigger was used.
    Seen {
        trigger: Trigger,
        down: bool,
    },
    /// Hooks were removed or the config changed: let go of everything.
    ReleaseAll,
    Shutdown,
}

/// Where the runner sends input. On Windows this is `SendInput`.
pub trait Output {
    fn key(&mut self, vk: u8, down: bool);
    fn button(&mut self, button: ClickButton, down: bool);
    /// One wheel notch.
    fn wheel(&mut self, dir: WheelDir);
    /// Pointer speed 1..=20; `None` restores the user's own setting.
    fn cursor_speed(&mut self, speed: Option<u8>);
}

#[derive(Debug)]
struct HeldCombo {
    id: u32,
    sticky: bool,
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

#[derive(Debug)]
struct HeldButton {
    id: u32,
    button: ClickButton,
    sticky: bool,
}

#[derive(Debug)]
struct SlowCursor {
    id: u32,
    speed: u8,
    sticky: bool,
}

/// A trigger with a [`RuntimeAction::Timed`] that is still down.
#[derive(Debug)]
struct TimedPress {
    id: u32,
    timed: Arc<RuntimeTimed>,
    mods: ModKeys,
    since: u64,
    /// The last step has started and must be released with the trigger.
    fired: bool,
}

impl TimedPress {
    fn last_at(&self) -> Option<u64> {
        self.timed.steps.last().map(|(ms, _)| self.since + ms)
    }
}

/// Binding ids use at most 8 of their low 16 bits (see `hook::pack_id`), so
/// each action nested in a `Timed` gets its own id: a sticky one must not be
/// confused with its siblings.
fn nested_id(id: u32, n: usize) -> u32 {
    id | ((n as u32 + 1) << 8)
}

/// Decides what to inject and when. Time is passed in as milliseconds from
/// any monotonic origin.
#[derive(Debug, Default)]
pub struct ActionRunner {
    held: Vec<HeldCombo>,
    held_buttons: Vec<HeldButton>,
    /// Combos to tap when their trigger is released.
    on_release: Vec<(u32, KeyCombo)>,
    timed: Vec<TimedPress>,
    slow: Vec<SlowCursor>,
    /// Position in [`CYCLE_SPEEDS`]; `None` = the user's own speed.
    cycle: Option<usize>,
    cursor: Option<u8>,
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

fn hold_combo(
    id: u32,
    combo: &KeyCombo,
    sticky: bool,
    phys: ModKeys,
    out: &mut dyn Output,
) -> HeldCombo {
    let (pressed_mods, released) = press_combo(combo, phys, out);
    HeldCombo {
        id,
        sticky,
        key: combo.key.map(|k| k.0),
        pressed_mods,
        released,
    }
}

fn tap_combo(combo: &KeyCombo, phys: ModKeys, out: &mut dyn Output) {
    let h = hold_combo(0, combo, false, phys, out);
    release_combo(&h, Some(phys), out);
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
            RuntimeAction::KeyCombo(c, send) => {
                if let Some(pos) = self.held.iter().position(|h| h.id == id) {
                    if self.held[pos].sticky {
                        let h = self.held.remove(pos);
                        release_combo(&h, Some(mods), out);
                    }
                    return;
                }
                if matches!(send, SendMode::OnRelease | SendMode::PressAndRelease) {
                    self.on_release.push((id, *c));
                }
                match send {
                    SendMode::OnRelease => {}
                    SendMode::During | SendMode::StickyHold => {
                        self.held
                            .push(hold_combo(id, c, *send == SendMode::StickyHold, mods, out));
                    }
                    _ => tap_combo(c, mods, out),
                }
            }
            RuntimeAction::Media(v) => {
                out.key(*v, true);
                out.key(*v, false);
            }
            RuntimeAction::Click(b) => {
                out.button(*b, true);
                out.button(*b, false);
            }
            RuntimeAction::DoubleClick(b) => {
                for _ in 0..2 {
                    out.button(*b, true);
                    out.button(*b, false);
                }
            }
            RuntimeAction::Wheel(d) => out.wheel(*d),
            RuntimeAction::HoldButton { button, sticky } => {
                match self.held_buttons.iter().position(|h| h.id == id) {
                    Some(pos) if self.held_buttons[pos].sticky => {
                        let h = self.held_buttons.remove(pos);
                        out.button(h.button, false);
                    }
                    Some(_) => {}
                    None => {
                        self.held_buttons.push(HeldButton {
                            id,
                            button: *button,
                            sticky: *sticky,
                        });
                        out.button(*button, true);
                    }
                }
            }
            RuntimeAction::CursorSpeed { speed, sticky } => {
                match self.slow.iter().position(|s| s.id == id) {
                    Some(pos) if self.slow[pos].sticky => {
                        self.slow.remove(pos);
                    }
                    Some(_) => {}
                    None => self.slow.push(SlowCursor {
                        id,
                        speed: *speed,
                        sticky: *sticky,
                    }),
                }
                self.update_cursor(out);
            }
            RuntimeAction::CycleCursorSpeed => {
                let next = self.cycle.map_or(0, |i| i + 1);
                self.cycle = (next < CYCLE_SPEEDS.len()).then_some(next);
                self.update_cursor(out);
            }
            RuntimeAction::Timed(t) => {
                if !self.timed.iter().any(|p| p.id == id) {
                    self.timed.push(TimedPress {
                        id,
                        timed: t.clone(),
                        mods,
                        since: now,
                        fired: false,
                    });
                }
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

    /// Sets the pointer speed that the active actions add up to.
    fn update_cursor(&mut self, out: &mut dyn Output) {
        let want = self
            .slow
            .last()
            .map(|s| s.speed)
            .or(self.cycle.map(|i| CYCLE_SPEEDS[i]));
        if want != self.cursor {
            self.cursor = want;
            out.cursor_speed(want);
        }
    }

    pub fn release(&mut self, id: u32, mods: ModKeys, now: u64, out: &mut dyn Output) {
        if let Some(pos) = self.timed.iter().position(|p| p.id == id) {
            let p = self.timed.remove(pos);
            let last = p.timed.steps.len().saturating_sub(1);
            if p.fired {
                self.release(nested_id(id, last), mods, now, out);
            } else {
                let held = now.saturating_sub(p.since);
                match p.timed.steps.iter().rposition(|(ms, _)| *ms <= held) {
                    Some(i) => self.tap(nested_id(id, i), &p.timed.steps[i].1, mods, now, out),
                    None => self.tap(
                        nested_id(id, p.timed.steps.len()),
                        &p.timed.click,
                        mods,
                        now,
                        out,
                    ),
                }
            }
            return;
        }
        if let Some(pos) = self.on_release.iter().position(|(i, _)| *i == id) {
            let (_, c) = self.on_release.remove(pos);
            tap_combo(&c, mods, out);
        }
        if let Some(pos) = self.slow.iter().position(|s| s.id == id && !s.sticky) {
            self.slow.remove(pos);
            self.update_cursor(out);
        }
        if let Some(pos) = self.held.iter().position(|h| h.id == id && !h.sticky) {
            let h = self.held.remove(pos);
            release_combo(&h, Some(mods), out);
        }
        if let Some(pos) = self
            .held_buttons
            .iter()
            .position(|h| h.id == id && !h.sticky)
        {
            let h = self.held_buttons.remove(pos);
            out.button(h.button, false);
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
            // A single notch is not "press" and "release": send it once.
            RuntimeAction::KeyCombo(c, send) if *send != SendMode::StickyHold => {
                tap_combo(c, mods, out)
            }
            // Nothing to hold: slowing down for zero time does nothing.
            RuntimeAction::CursorSpeed { sticky: false, .. } => {}
            RuntimeAction::Timed(t) => {
                self.tap(nested_id(id, t.steps.len()), &t.click, mods, now, out)
            }
            other => {
                self.press(id, other, mods, now, out);
                self.release(id, mods, now, out);
            }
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
        // The last step of a timed action starts while still held.
        while let Some(p) = self
            .timed
            .iter_mut()
            .find(|p| !p.fired && p.last_at().is_some_and(|at| at <= now))
        {
            p.fired = true;
            let (id, mods, timed) = (p.id, p.mods, p.timed.clone());
            if let Some((i, (_, action))) = timed.steps.iter().enumerate().next_back() {
                self.press(nested_id(id, i), action, mods, now, out);
            }
        }
        self.next_deadline()
    }

    pub fn next_deadline(&self) -> Option<u64> {
        let timed = self.timed.iter().filter(|p| !p.fired);
        self.running
            .iter()
            .map(|r| r.next_at)
            .chain(timed.filter_map(TimedPress::last_at))
            .min()
    }

    /// Releases every key we hold and stops every macro. Physical modifiers
    /// we released are *not* re-pressed: after an unhook we cannot know
    /// whether the user still holds them.
    pub fn release_all(&mut self, out: &mut dyn Output) {
        for h in std::mem::take(&mut self.held).iter().rev() {
            release_combo(h, None, out);
        }
        for h in std::mem::take(&mut self.held_buttons) {
            out.button(h.button, false);
        }
        self.on_release.clear();
        self.timed.clear();
        self.slow.clear();
        self.cycle = None;
        self.update_cursor(out);
        let ids: Vec<u32> = self.running.iter().map(|r| r.id).collect();
        for id in ids {
            self.stop(id, out);
        }
    }

    #[cfg(test)]
    pub fn is_idle(&self) -> bool {
        self.held.is_empty()
            && self.held_buttons.is_empty()
            && self.running.is_empty()
            && self.on_release.is_empty()
            && self.timed.is_empty()
            && self.cursor.is_none()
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
        MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
        MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL,
        MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetWindowThreadProcessId, SystemParametersInfoW, WindowFromPoint, GA_ROOT,
        SPI_GETMOUSESPEED, SPI_SETMOUSESPEED, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };

    const XBUTTON1: u32 = 1;
    const XBUTTON2: u32 = 2;

    /// Injects input with `dwExtraInfo = RUSTMOUSE_MAGIC` so our own hooks
    /// ignore it (no feedback loops).
    #[derive(Default)]
    pub struct SendInputOutput {
        /// The user's pointer speed, remembered while we override it.
        own_speed: Option<u32>,
    }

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

        fn button(&mut self, button: ClickButton, down: bool) {
            let (flags, data) = match (button, down) {
                (ClickButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                (ClickButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
                (ClickButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                (ClickButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
                (ClickButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                (ClickButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                (ClickButton::X1, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
                (ClickButton::X1, false) => (MOUSEEVENTF_XUP, XBUTTON1),
                (ClickButton::X2, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
                (ClickButton::X2, false) => (MOUSEEVENTF_XUP, XBUTTON2),
            };
            send_mouse(flags, data);
        }

        fn wheel(&mut self, dir: WheelDir) {
            let notch = crate::hook::WHEEL_DELTA as i32;
            // Vertical wheel: positive = away from the user. Horizontal: positive = right.
            let (flags, delta) = match dir {
                WheelDir::Up => (MOUSEEVENTF_WHEEL, notch),
                WheelDir::Down => (MOUSEEVENTF_WHEEL, -notch),
                WheelDir::Right => (MOUSEEVENTF_HWHEEL, notch),
                WheelDir::Left => (MOUSEEVENTF_HWHEEL, -notch),
            };
            send_mouse(flags, delta as u32);
        }

        fn cursor_speed(&mut self, speed: Option<u8>) {
            // Not written to the user's profile: if RustMouse ever dies
            // midway, signing in again brings back the real speed.
            match speed {
                Some(s) => {
                    if self.own_speed.is_none() {
                        self.own_speed = get_cursor_speed();
                    }
                    if self.own_speed.is_some() {
                        set_cursor_speed(u32::from(s));
                    }
                }
                None => {
                    if let Some(s) = self.own_speed.take() {
                        set_cursor_speed(s);
                    }
                }
            }
        }
    }

    fn get_cursor_speed() -> Option<u32> {
        let mut speed = 0u32;
        unsafe {
            SystemParametersInfoW(
                SPI_GETMOUSESPEED,
                0,
                Some(std::ptr::from_mut(&mut speed).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        }
        .ok()?;
        Some(speed)
    }

    fn set_cursor_speed(speed: u32) {
        // This call takes the value itself in the pointer argument.
        let value = std::ptr::without_provenance_mut(speed as usize);
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_SETMOUSESPEED,
                0,
                Some(value),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
    }

    fn send_mouse(flags: MOUSE_EVENT_FLAGS, data: u32) {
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
                let mut out = SendInputOutput::default();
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
                                out.button(b.into(), true);
                                out.button(b.into(), false);
                            }
                            WorkerCmd::Capture { x, y } => {
                                let res = exe_at_point(x, y)
                                    .ok_or_else(|| "no se pudo identificar la ventana".to_string());
                                notifier.send(UiEvent::Captured(res));
                            }
                            WorkerCmd::Record { vk, down, time_ms } => {
                                notifier.send(UiEvent::Recorded { vk, down, time_ms })
                            }
                            WorkerCmd::Seen { trigger, down } => {
                                notifier.send(UiEvent::Seen { trigger, down })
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
    struct Rec {
        keys: Vec<(u8, bool)>,
        buttons: Vec<(ClickButton, bool)>,
        wheels: Vec<WheelDir>,
        speeds: Vec<Option<u8>>,
    }
    impl Output for Rec {
        fn key(&mut self, vk: u8, down: bool) {
            self.keys.push((vk, down));
        }
        fn button(&mut self, b: ClickButton, down: bool) {
            self.buttons.push((b, down));
        }
        fn wheel(&mut self, dir: WheelDir) {
            self.wheels.push(dir);
        }
        fn cursor_speed(&mut self, speed: Option<u8>) {
            self.speeds.push(speed);
        }
    }

    fn combo(s: &str) -> RuntimeAction {
        combo_as(s, SendMode::During)
    }
    fn combo_as(s: &str, send: SendMode) -> RuntimeAction {
        RuntimeAction::KeyCombo(s.parse().unwrap(), send)
    }
    fn hold(button: ClickButton, sticky: bool) -> RuntimeAction {
        RuntimeAction::HoldButton { button, sticky }
    }
    const NONE: ModKeys = ModKeys(0);
    const A_TAP: [(u8, bool); 2] = [(b'A', true), (b'A', false)];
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
            o.keys,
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
            o.keys,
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
        o.keys.clear();
        // The user let go of Alt before releasing the trigger.
        r.release(1, ModKeys::default(), 0, &mut o);
        assert!(!o.keys.contains(&(vk::LMENU, true)), "{:?}", o.keys);
    }

    #[test]
    fn combo_reuses_held_modifier() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        let mut ctrl = ModKeys::default();
        ctrl.set(vk::RCONTROL, true);
        r.tap(1, &combo("Ctrl+Tab"), ctrl, 0, &mut o);
        assert_eq!(o.keys, vec![(vk::TAB, true), (vk::TAB, false)]);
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
        assert_eq!(o.keys, vec![(b'A', true), (b'A', false)]);
        assert_eq!(r.tick(50, &mut o), Some(100));
        r.tick(100, &mut o);
        assert_eq!(o.keys.len(), 4);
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
        assert_eq!(o.keys, vec![(b'A', true), (b'A', false)]);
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
        assert_eq!(o.keys, vec![(b'A', true), (b'A', false), (b'A', true)]);
        r.release(1, ModKeys::default(), 61, &mut o);
        assert_eq!(
            o.keys.last(),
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
        assert_eq!(o.keys.len(), 6);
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
            o.keys.iter().filter(|e| e.1).map(|e| e.0).collect();
        for k in downs {
            let last = o.keys.iter().rev().find(|e| e.0 == k).unwrap();
            assert!(!last.1, "key {k:#x} left down");
        }
    }

    #[test]
    fn hold_button_lasts_while_trigger_is_held() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        let a = hold(ClickButton::Left, false);
        r.press(1, &a, ModKeys::default(), 0, &mut o);
        assert_eq!(o.buttons, vec![(ClickButton::Left, true)]);
        r.release(1, ModKeys::default(), 0, &mut o);
        assert_eq!(
            o.buttons,
            vec![(ClickButton::Left, true), (ClickButton::Left, false)]
        );
        assert!(r.is_idle());
    }

    #[test]
    fn hold_button_on_a_wheel_tap_clicks_once() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        r.tap(
            1,
            &hold(ClickButton::Right, false),
            ModKeys::default(),
            0,
            &mut o,
        );
        assert_eq!(
            o.buttons,
            vec![(ClickButton::Right, true), (ClickButton::Right, false)]
        );
        assert!(r.is_idle());
    }

    #[test]
    fn hold_button_is_released_by_release_all() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        r.press(
            1,
            &hold(ClickButton::X2, false),
            ModKeys::default(),
            0,
            &mut o,
        );
        r.release_all(&mut o);
        assert_eq!(o.buttons.last(), Some(&(ClickButton::X2, false)));
        assert!(r.is_idle());
    }

    #[test]
    fn click_double_click_and_wheel() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        r.tap(
            1,
            &RuntimeAction::Click(ClickButton::Left),
            ModKeys::default(),
            0,
            &mut o,
        );
        assert_eq!(
            o.buttons,
            vec![(ClickButton::Left, true), (ClickButton::Left, false)]
        );
        o.buttons.clear();
        r.tap(
            2,
            &RuntimeAction::DoubleClick(ClickButton::Middle),
            ModKeys::default(),
            0,
            &mut o,
        );
        assert_eq!(o.buttons.len(), 4);
        r.tap(
            3,
            &RuntimeAction::Wheel(WheelDir::Left),
            ModKeys::default(),
            0,
            &mut o,
        );
        assert_eq!(o.wheels, vec![WheelDir::Left]);
        assert!(r.is_idle());
    }

    #[test]
    fn alt_tab_stays_open_until_the_button_is_released() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        r.press(1, &combo("Alt+Tab"), NONE, 0, &mut o);
        r.tick(5000, &mut o);
        assert_eq!(o.keys, vec![(vk::LMENU, true), (vk::TAB, true)]);
        r.release(1, NONE, 5000, &mut o);
        assert_eq!(o.keys[2..], [(vk::TAB, false), (vk::LMENU, false)]);
    }

    #[test]
    fn send_modes_on_press_and_on_release() {
        for (send, on_press, on_release) in [
            (SendMode::OnPress, 1, 0),
            (SendMode::OnRelease, 0, 1),
            (SendMode::PressAndRelease, 1, 1),
        ] {
            let mut r = ActionRunner::new();
            let mut o = Rec::default();
            r.press(1, &combo_as("A", send), NONE, 0, &mut o);
            assert_eq!(o.keys, A_TAP.repeat(on_press), "{send:?}");
            r.release(1, NONE, 0, &mut o);
            assert_eq!(o.keys, A_TAP.repeat(on_press + on_release), "{send:?}");
            assert!(r.is_idle());

            // One wheel notch sends it exactly once in every mode.
            o.keys.clear();
            r.tap(1, &combo_as("A", send), NONE, 0, &mut o);
            assert_eq!(o.keys, A_TAP, "{send:?}");
            assert!(r.is_idle());
        }
    }

    #[test]
    fn sticky_combo_and_button_toggle() {
        for wheel in [false, true] {
            let mut r = ActionRunner::new();
            let mut o = Rec::default();
            let actions = [
                combo_as("A", SendMode::StickyHold),
                hold(ClickButton::Left, true),
            ];
            for round in 1..=2 {
                for (id, a) in actions.iter().enumerate() {
                    if wheel {
                        r.tap(id as u32, a, NONE, 0, &mut o);
                    } else {
                        r.press(id as u32, a, NONE, 0, &mut o);
                        r.release(id as u32, NONE, 0, &mut o);
                    }
                }
                assert_eq!(o.keys, A_TAP[..round]);
                assert_eq!(o.buttons.len(), round);
            }
            assert_eq!(o.buttons[1], (ClickButton::Left, false));
            assert!(r.is_idle());
        }
    }

    fn compile(action: &str, trigger: &str) -> RuntimeAction {
        let cfg = Config::from_toml_str(&format!(
            "[[profiles]]\nname = 'Global'\nbindings = [{{ trigger = '{trigger}', action = {action} }}]"
        ))
        .unwrap();
        let b = &cfg.profiles[0].bindings[0];
        RuntimeAction::compile(&b.action, b.trigger, &cfg)
    }

    #[test]
    fn repeating_combos() {
        let a = |send| {
            compile(
                &format!("{{ type = 'KeyCombo', keys = 'Ctrl+A', send = '{send}', repeat_delay_ms = 50 }}"),
                "MButton",
            )
        };
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        r.press(1, &a("Repeat"), NONE, 0, &mut o);
        assert_eq!(
            o.keys,
            vec![
                (vk::LCONTROL, true),
                (b'A', true),
                (b'A', false),
                (vk::LCONTROL, false)
            ]
        );
        r.tick(50, &mut o);
        assert_eq!(o.keys.len(), 8);
        r.release(1, NONE, 60, &mut o);
        assert!(r.is_idle());

        r.press(1, &a("StickyRepeat"), NONE, 100, &mut o);
        r.release(1, NONE, 100, &mut o);
        assert!(r.is_running(1));
        r.press(1, &a("StickyRepeat"), NONE, 120, &mut o);
        assert!(r.is_idle());
    }

    #[test]
    fn cursor_speed_is_always_restored() {
        let mut r = ActionRunner::new();
        let mut o = Rec::default();
        let slow = |sticky| RuntimeAction::CursorSpeed { speed: 3, sticky };
        r.press(1, &slow(false), NONE, 0, &mut o);
        r.release(1, NONE, 0, &mut o);
        assert_eq!(o.speeds, vec![Some(3), None]);

        o.speeds.clear();
        r.press(2, &slow(true), NONE, 0, &mut o);
        r.release(2, NONE, 0, &mut o);
        assert_eq!(o.speeds, vec![Some(3)]);
        r.release_all(&mut o);
        assert_eq!(o.speeds, vec![Some(3), None]);

        o.speeds.clear();
        for _ in 0..=CYCLE_SPEEDS.len() {
            r.tap(3, &RuntimeAction::CycleCursorSpeed, NONE, 0, &mut o);
        }
        assert_eq!(o.speeds, vec![Some(4), Some(7), Some(13), Some(17), None]);
        assert!(r.is_idle());
    }

    #[test]
    fn timed_action_depends_on_how_long_it_was_held() {
        let a = compile(
            "{ type = 'Timed', click = { type = 'Default' }, steps = [ \
             { after_ms = 500, action = { type = 'KeyCombo', keys = 'A' } }, \
             { after_ms = 1000, action = { type = 'KeyCombo', keys = 'B' } } ] }",
            "MButton",
        );
        let mut r = ActionRunner::new();
        let mut o = Rec::default();

        // Short: the button's own click, and only on release.
        r.press(1, &a, NONE, 0, &mut o);
        assert_eq!(r.tick(100, &mut o), Some(1000));
        assert!(o.buttons.is_empty());
        r.release(1, NONE, 499, &mut o);
        assert_eq!(
            o.buttons,
            vec![(ClickButton::Middle, true), (ClickButton::Middle, false)]
        );
        assert!(o.keys.is_empty() && r.is_idle());

        // Medium: first step, on release.
        r.press(1, &a, NONE, 0, &mut o);
        r.tick(600, &mut o);
        assert!(o.keys.is_empty());
        r.release(1, NONE, 600, &mut o);
        assert_eq!(o.keys, A_TAP);

        // Long: the last step starts on time and lasts until release.
        o.keys.clear();
        r.press(1, &a, NONE, 0, &mut o);
        assert_eq!(r.tick(1000, &mut o), None);
        assert_eq!(o.keys, vec![(b'B', true)]);
        r.release(1, NONE, 3000, &mut o);
        assert_eq!(o.keys, vec![(b'B', true), (b'B', false)]);
        assert_eq!(o.buttons.len(), 2, "no extra click");
        assert!(r.is_idle());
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
        assert_eq!(o.keys, vec![(vk::VOLUME_UP, true), (vk::VOLUME_UP, false)]);
    }
}
