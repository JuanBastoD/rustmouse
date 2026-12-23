//! Configuration window (eframe / egui).
//!
//! Layout:
//! * left sidebar: engine status, profiles (general ones + one per `.exe`),
//!   "Capturar ventana";
//! * main panel: Asignaciones (mode tabs + mouse / keyboard cards),
//!   Macros (editor + recorder), Exclusiones de juegos (auto-unhook), Ajustes;
//! * footer: validation errors, Descartar / Guardar.
//!
//! The window only exists while it is open: closing it returns from
//! `eframe::run_native` (`run_and_return`), which drops the GL context and
//! all UI state; `main.rs` then trims the working set.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use eframe::egui::{self, Align, Color32, ComboBox, DragValue, Layout, RichText, TextEdit};

use crate::app::Runtime;
use crate::config::{
    self, Action, Binding, ClickButton, Config, KeyString, MacroDef, MacroMode, MacroStep,
    MediaKey, ModifierMode, MouseButton, Profile, SendMode, TimedStep, Trigger, WheelDir,
};
use crate::keys::{Key, KeyCombo, Mods};
use crate::macro_recorder::{strip_delays, RecordOptions, Recorder};
use crate::process_monitor::HookStatus;
use crate::theme;
use crate::tray::{Tray, TrayCommand, TrayMsg};
use crate::UiEvent;

static REPAINT: Mutex<Option<egui::Context>> = Mutex::new(None);

/// Called from any thread when there is news for the UI.
pub fn request_repaint() {
    if let Ok(g) = REPAINT.lock() {
        if let Some(ctx) = g.as_ref() {
            ctx.request_repaint();
        }
    }
}

pub struct GuiDeps<'a> {
    pub runtime: Arc<Runtime>,
    pub tray: &'a mut Tray,
    pub tray_rx: &'a Receiver<TrayMsg>,
    pub ui_rx: &'a Receiver<UiEvent>,
    pub status: HookStatus,
    pub messages: Vec<String>,
}

pub struct GuiOutcome {
    pub status: HookStatus,
    pub quit: bool,
}

/// Opens the window and blocks until it is closed.
pub fn run(deps: GuiDeps<'_>) -> GuiOutcome {
    let outcome = Rc::new(RefCell::new(GuiOutcome {
        status: deps.status.clone(),
        quit: false,
    }));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RustMouse")
            .with_inner_size([1160.0, 680.0])
            .with_min_inner_size([860.0, 540.0])
            .with_icon(Arc::new(theme::window_icon())),
        run_and_return: true,
        ..Default::default()
    };
    let out = outcome.clone();
    let hooks = deps.runtime.hooks.clone();
    let result = eframe::run_native(
        "RustMouse",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            *REPAINT.lock().unwrap() = Some(cc.egui_ctx.clone());
            Ok(Box::new(App::new(deps, out)))
        }),
    );
    *REPAINT.lock().unwrap() = None;
    hooks.set_watching(false);
    if let Err(e) = result {
        crate::app::fatal(&format!("No se pudo abrir la ventana: {e}"));
    }
    let o = outcome.borrow();
    GuiOutcome {
        status: o.status.clone(),
        quit: o.quit,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Bindings,
    Macros,
    Exclusions,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Info,
    Ok,
    Error,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingClose {
    Close,
    Quit,
}

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(15);

struct App<'a> {
    deps: GuiDeps<'a>,
    outcome: Rc<RefCell<GuiOutcome>>,
    status: HookStatus,
    saved: Config,
    draft: Config,
    errors: Vec<String>,
    validated_for: Option<Config>,
    profile: usize,
    mode: usize,
    section: Section,
    macro_sel: usize,
    capture_since: Option<Instant>,
    recorder: Option<Recorder>,
    record_opts: RecordOptions,
    messages: Vec<(Level, String)>,
    disk_changed: bool,
    buffers: HashMap<String, String>,
    lit: HashMap<Trigger, Lit>,
    new_key: String,
    new_exclusion: String,
    running_procs: Vec<String>,
    pending_close: Option<PendingClose>,
    allow_close: bool,
}

impl<'a> App<'a> {
    fn new(mut deps: GuiDeps<'a>, outcome: Rc<RefCell<GuiOutcome>>) -> Self {
        let saved = deps.runtime.current();
        deps.runtime.hooks.set_watching(true);
        let messages = std::mem::take(&mut deps.messages)
            .into_iter()
            .map(|m| (Level::Error, m))
            .collect();
        let profile = saved.active_profile_index().unwrap_or(0);
        App {
            status: deps.status.clone(),
            deps,
            outcome,
            draft: saved.clone(),
            saved,
            errors: Vec::new(),
            validated_for: None,
            profile,
            mode: 0,
            section: Section::Bindings,
            macro_sel: 0,
            capture_since: None,
            recorder: None,
            record_opts: RecordOptions::default(),
            messages,
            disk_changed: false,
            buffers: HashMap::new(),
            lit: HashMap::new(),
            new_key: String::new(),
            new_exclusion: String::new(),
            running_procs: Vec::new(),
            pending_close: None,
            allow_close: false,
        }
    }

    fn dirty(&self) -> bool {
        self.draft != self.saved
    }

    fn msg(&mut self, level: Level, text: impl Into<String>) {
        self.messages.push((level, text.into()));
        if self.messages.len() > 4 {
            self.messages.remove(0);
        }
    }

    // ----- events -----------------------------------------------------------

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.deps.tray_rx.try_recv() {
            match self.deps.tray.command_for(&m) {
                Some(TrayCommand::Open) => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                Some(TrayCommand::TogglePause) => self.deps.runtime.hooks.toggle_pause(),
                Some(TrayCommand::Activate(name)) => self.activate(&name),
                Some(TrayCommand::Quit) => self.request_close(ctx, PendingClose::Quit),
                None => {}
            }
        }
        while let Ok(ev) = self.deps.ui_rx.try_recv() {
            match ev {
                UiEvent::Status(s) => {
                    self.deps.tray.set_status(&s);
                    if !s.hooks_installed() {
                        self.capture_since = None;
                    }
                    // Releases are not reported across a pause.
                    self.lit.clear();
                    self.status = s;
                }
                UiEvent::Captured(r) => self.on_captured(r),
                UiEvent::Recorded { vk, down, time_ms } => {
                    if let Some(rec) = &mut self.recorder {
                        rec.push(vk, down, time_ms);
                        if rec.is_full() {
                            self.stop_recording();
                            self.msg(
                                Level::Info,
                                "La grabación llegó al máximo de pasos y se detuvo.",
                            );
                        }
                    }
                }
                UiEvent::ConfigReloaded(c) => {
                    let was_dirty = self.dirty();
                    self.deps.tray.set_profiles(&c);
                    self.saved = c.clone();
                    if was_dirty {
                        self.disk_changed = true;
                    } else {
                        self.draft = c;
                        self.clamp_selection();
                        self.msg(Level::Info, "config.toml cambió en disco y se recargó.");
                    }
                }
                UiEvent::ConfigRejected(e) => self.msg(
                    Level::Error,
                    format!("{e}\nSe mantiene la configuración anterior."),
                ),
                UiEvent::Error(e) => self.msg(Level::Error, e),
                UiEvent::Seen { trigger, down } => self.light(trigger, down),
            }
        }
        if !self.status.hooks_installed() {
            // Paused: the hooks see nothing, but the window itself still does.
            for (e, b) in [
                (egui::PointerButton::Middle, MouseButton::Middle),
                (egui::PointerButton::Extra1, MouseButton::X1),
                (egui::PointerButton::Extra2, MouseButton::X2),
            ] {
                let (down, up) =
                    ctx.input(|i| (i.pointer.button_pressed(e), i.pointer.button_released(e)));
                if down {
                    self.light(Trigger::Mouse(b), true);
                }
                if up {
                    self.light(Trigger::Mouse(b), false);
                }
            }
        }
        self.lit.retain(|_, l| l.strength() > 0.0);
        if self.lit.values().any(|l| !l.held) {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        if let Some(t) = self.capture_since {
            if t.elapsed() > CAPTURE_TIMEOUT {
                self.cancel_capture();
                self.msg(Level::Info, "Captura cancelada (tiempo agotado).");
            } else {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        }
    }

    /// Lights up the row of a trigger. Only mouse buttons report their
    /// release; wheel notches and keys just flash.
    fn light(&mut self, trigger: Trigger, down: bool) {
        let is_button = matches!(trigger, Trigger::Mouse(_));
        self.lit.insert(
            trigger,
            Lit {
                at: Instant::now(),
                held: down && is_button,
                fresh: down && !matches!(trigger, Trigger::Wheel(_)),
            },
        );
    }

    /// How brightly to draw a trigger's row; scrolls it into view once.
    fn glow(&mut self, ui: &egui::Ui, trigger: Trigger) -> f32 {
        let Some(l) = self.lit.get_mut(&trigger) else {
            return 0.0;
        };
        if std::mem::take(&mut l.fresh) {
            let row = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(1.0, 40.0));
            ui.scroll_to_rect(row, None);
        }
        l.strength()
    }

    fn on_captured(&mut self, r: Result<String, String>) {
        self.capture_since = None;
        match r {
            Ok(exe) if exe.eq_ignore_ascii_case("rustmouse.exe") => self.msg(
                Level::Info,
                "Esa es la ventana de RustMouse: pulsa Capturar y haz clic en otra aplicación.",
            ),
            Ok(exe) => {
                if let Some(i) = self.draft.profiles.iter().position(|p| {
                    p.exe
                        .as_deref()
                        .is_some_and(|e| e.eq_ignore_ascii_case(&exe))
                }) {
                    self.select_profile(i);
                    self.msg(Level::Info, format!("Ya tenías un perfil para {exe}."));
                } else {
                    let name = exe
                        .trim_end_matches(".exe")
                        .trim_end_matches(".EXE")
                        .to_string();
                    self.draft.profiles.push(Profile {
                        name,
                        exe: Some(exe.clone()),
                        bindings: Vec::new(),
                        modes: Vec::new(),
                    });
                    self.select_profile(self.draft.profiles.len() - 1);
                    self.msg(
                        Level::Ok,
                        format!("Perfil creado para {exe}. Pulsa Guardar para aplicarlo."),
                    );
                }
            }
            Err(e) => self.msg(Level::Error, format!("No se pudo capturar la ventana: {e}")),
        }
    }

    fn cancel_capture(&mut self) {
        self.capture_since = None;
        self.deps.runtime.hooks.cancel_capture();
    }

    fn stop_recording(&mut self) {
        self.deps.runtime.hooks.set_recording(false);
        if let Some(rec) = self.recorder.take() {
            let steps = rec.to_steps(self.record_opts);
            if rec.is_empty() || steps.is_empty() {
                self.msg(Level::Info, "No se grabó ninguna tecla.");
            } else if let Some(m) = self.draft.macros.get_mut(self.macro_sel) {
                m.steps = steps;
            }
        }
    }

    fn request_close(&mut self, ctx: &egui::Context, kind: PendingClose) {
        if kind == PendingClose::Quit {
            self.outcome.borrow_mut().quit = true;
        }
        if self.dirty() {
            self.pending_close = Some(kind);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        } else {
            self.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    // ----- state helpers ----------------------------------------------------

    fn clamp_selection(&mut self) {
        self.profile = self
            .profile
            .min(self.draft.profiles.len().saturating_sub(1));
        let modes = self
            .draft
            .profiles
            .get(self.profile)
            .map_or(0, |p| p.modes.len());
        if self.mode > modes {
            self.mode = 0;
        }
        self.macro_sel = self
            .macro_sel
            .min(self.draft.macros.len().saturating_sub(1));
    }

    fn select_profile(&mut self, i: usize) {
        self.profile = i;
        self.mode = 0;
        self.section = Section::Bindings;
        self.buffers.clear();
    }

    /// Switches the general profile right away, without saving other edits.
    fn activate(&mut self, name: &str) {
        let was_dirty = self.dirty();
        let in_draft = self
            .draft
            .profiles
            .iter()
            .position(|p| p.is_general() && p.name == name);
        if in_draft.is_some() {
            self.draft.general.active_profile = Some(name.to_string());
        }
        if self.saved.general_profiles().any(|p| p == name) {
            match self.deps.runtime.activate(name) {
                Ok(c) => {
                    if !was_dirty {
                        self.draft = c.clone();
                        self.clamp_selection();
                    }
                    self.saved = c;
                    self.msg(Level::Ok, format!("Perfil activo: {name}."));
                }
                Err(e) => self.msg(Level::Error, format!("No se pudo cambiar de perfil: {e}")),
            }
        } else {
            self.msg(Level::Info, "Pulsa Guardar para empezar a usarlo.");
        }
        self.deps.tray.set_profiles(&self.saved);
        if let Some(i) = in_draft.filter(|i| *i < self.draft.profiles.len()) {
            self.select_profile(i);
        }
    }

    fn cur_profile(&self) -> &Profile {
        &self.draft.profiles[self.profile]
    }

    fn bindings(&self) -> &Vec<Binding> {
        let p = self.cur_profile();
        if self.mode == 0 {
            &p.bindings
        } else {
            &p.modes[self.mode - 1].bindings
        }
    }

    fn bindings_mut(&mut self) -> &mut Vec<Binding> {
        let mode = self.mode;
        let p = &mut self.draft.profiles[self.profile];
        if mode == 0 {
            &mut p.bindings
        } else {
            &mut p.modes[mode - 1].bindings
        }
    }

    fn set_binding(&mut self, trigger: Trigger, action: Option<Action>) {
        let b = self.bindings_mut();
        let pos = b.iter().position(|x| x.trigger == trigger);
        match (pos, action) {
            (Some(i), Some(a)) => b[i].action = a,
            (None, Some(a)) => b.push(Binding { trigger, action: a }),
            (Some(i), None) => {
                b.remove(i);
            }
            (None, None) => {}
        }
    }

    fn revalidate(&mut self) {
        if self.validated_for.as_ref() == Some(&self.draft) {
            return;
        }
        self.errors = match self.draft.validate() {
            Ok(()) => Vec::new(),
            Err(config::ConfigError::Invalid(e)) => e,
            Err(e) => vec![e.to_string()],
        };
        self.validated_for = Some(self.draft.clone());
    }

    fn save(&mut self) {
        match config::save_atomic(&self.deps.runtime.path, &self.draft) {
            Ok(()) => {
                self.deps.runtime.apply(&self.draft);
                self.deps.tray.set_profiles(&self.draft);
                self.saved = self.draft.clone();
                self.disk_changed = false;
                self.msg(Level::Ok, "Guardado y aplicado.");
            }
            Err(e) => self.msg(Level::Error, e.to_string()),
        }
    }

    // ----- UI ---------------------------------------------------------------

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("RustMouse")
                    .size(22.0)
                    .strong()
                    .color(theme::ACCENT),
            );
            ui.label(
                RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                    .color(theme::MUTED)
                    .small(),
            );
        });
        ui.add_space(6.0);

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let (color, text) = match &self.status {
                HookStatus::Active => (theme::OK, "Motor activo".to_string()),
                HookStatus::Paused => (theme::MUTED, "Motor pausado".to_string()),
                HookStatus::SuspendedByGame(g) => (theme::INFO, format!("Suspendido: {g}")),
            };
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().circle_filled(rect.center(), 5.0, color);
                ui.label(RichText::new(text).strong());
            });
            if matches!(self.status, HookStatus::SuspendedByGame(_)) {
                ui.label(
                    RichText::new("Hooks desinstalados mientras el juego esté abierto.")
                        .small()
                        .color(theme::MUTED),
                );
            }
            let label = if self.status == HookStatus::Active {
                "Pausar hooks"
            } else {
                "Reanudar hooks"
            };
            if ui.button(label).clicked() {
                self.deps.runtime.hooks.toggle_pause();
            }
        });

        ui.add_space(10.0);
        ui.label(
            RichText::new("PERFILES")
                .small()
                .strong()
                .color(theme::MUTED),
        );
        let mut select = None;
        egui::ScrollArea::vertical()
            .max_height((ui.available_height() - 190.0).max(80.0))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let active = self.draft.active_profile_index();
                for (i, p) in self.draft.profiles.iter().enumerate() {
                    let sel = i == self.profile;
                    let text = match &p.exe {
                        None if active == Some(i) => {
                            RichText::new(format!("🌐  {} (activo)", p.name)).strong()
                        }
                        None => RichText::new(format!("🌐  {}", p.name)).color(theme::MUTED),
                        Some(exe) => RichText::new(format!("{}\n{}", p.name, exe)),
                    };
                    let resp = ui.add_sized(
                        [
                            ui.available_width(),
                            if p.exe.is_some() { 38.0 } else { 28.0 },
                        ],
                        egui::Button::selectable(sel, text),
                    );
                    if resp.clicked() {
                        select = Some(i);
                    }
                }
            });
        if let Some(i) = select {
            self.select_profile(i);
        }

        ui.add_space(6.0);
        if ui
            .add_sized(
                [ui.available_width(), 28.0],
                egui::Button::new("+  Perfil general"),
            )
            .on_hover_text("Otro juego de asignaciones para todas las aplicaciones; eliges cuál está activo aquí o en la bandeja")
            .clicked()
        {
            let mut n = 1;
            while self
                .draft
                .general_profiles()
                .any(|p| p == format!("Perfil {n}"))
            {
                n += 1;
            }
            self.draft
                .profiles
                .push(Profile::general(&format!("Perfil {n}")));
            self.select_profile(self.draft.profiles.len() - 1);
        }
        if ui
            .add_sized(
                [ui.available_width(), 28.0],
                egui::Button::new("+  Perfil de aplicación"),
            )
            .clicked()
        {
            let mut n = 1;
            while self
                .draft
                .profiles
                .iter()
                .any(|p| p.exe.as_deref() == Some(&format!("app{n}.exe")))
            {
                n += 1;
            }
            self.draft.profiles.push(Profile {
                name: format!("Nuevo perfil {n}"),
                exe: Some(format!("app{n}.exe")),
                bindings: Vec::new(),
                modes: Vec::new(),
            });
            self.select_profile(self.draft.profiles.len() - 1);
        }
        if let Some(t) = self.capture_since {
            let left = CAPTURE_TIMEOUT.saturating_sub(t.elapsed()).as_secs();
            ui.label(
                RichText::new(format!("Haz clic en la ventana que quieras… ({left} s)"))
                    .color(theme::ACCENT),
            );
            if ui.button("Cancelar captura").clicked()
                || ui.input(|i| i.key_pressed(egui::Key::Escape))
            {
                self.cancel_capture();
            }
        } else {
            let enabled = self.status.hooks_installed();
            let resp = ui
                .add_enabled(
                    enabled,
                    egui::Button::new(RichText::new("🎯  Capturar ventana").color(theme::ACCENT))
                        .stroke(egui::Stroke::new(1.0, theme::ACCENT))
                        .min_size(egui::vec2(ui.available_width(), 30.0)),
                )
                .on_hover_text(
                    "Espera tu siguiente clic en cualquier ventana y crea un perfil para su .exe",
                )
                .on_disabled_hover_text("Reanuda los hooks para poder capturar");
            if resp.clicked() {
                self.capture_since = Some(Instant::now());
                self.deps.runtime.hooks.arm_capture();
            }
        }

        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.label(
                RichText::new("Ctrl+Alt+Esc pausa o reanuda los hooks en cualquier momento.")
                    .small()
                    .color(theme::MUTED),
            );
        });
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let idx = self.profile;
        let is_general = self.cur_profile().is_general();
        let is_active = self.draft.active_profile_index() == Some(idx);
        let can_delete = !is_general || self.draft.general_profiles().count() > 1;
        let mut delete = false;
        let mut activate = false;
        ui.horizontal(|ui| {
            let p = &mut self.draft.profiles[idx];
            let name = ui.add(
                TextEdit::singleline(&mut p.name)
                    .desired_width(200.0)
                    .hint_text("Nombre"),
            );
            if is_general {
                if name.changed() && is_active {
                    self.draft.general.active_profile = Some(p.name.clone());
                }
                if is_active {
                    ui.label(RichText::new("activo en todas las aplicaciones").color(theme::OK));
                } else if ui.add(theme::accent_button("Activar")).clicked() {
                    activate = true;
                }
            } else {
                ui.label(RichText::new("ejecutable").color(theme::MUTED));
                let exe = p.exe.get_or_insert_with(String::new);
                ui.add(
                    TextEdit::singleline(exe)
                        .desired_width(220.0)
                        .hint_text("app.exe"),
                );
            }
            if can_delete {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .button(RichText::new("Eliminar perfil").color(theme::DANGER))
                        .clicked()
                    {
                        delete = true;
                    }
                });
            }
        });
        if delete {
            self.draft.profiles.remove(idx);
            if is_active {
                self.draft.general.active_profile = None;
            }
            self.select_profile(self.draft.active_profile_index().unwrap_or(0));
        }
        if activate {
            let name = self.cur_profile().name.clone();
            self.activate(&name);
        }
        if !is_general {
            ui.label(
                RichText::new("Lo que no definas aquí se hereda del perfil general activo.")
                    .small()
                    .color(theme::MUTED),
            );
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            for (s, label) in [
                (Section::Bindings, "Asignaciones"),
                (Section::Macros, "Macros"),
                (Section::Exclusions, "Exclusiones de juegos"),
                (Section::Settings, "Ajustes"),
            ] {
                let sel = self.section == s;
                let text = if sel {
                    RichText::new(label).strong().color(theme::ACCENT)
                } else {
                    RichText::new(label)
                };
                if ui.add(egui::Button::selectable(sel, text)).clicked() {
                    self.section = s;
                }
            }
        });
        ui.separator();
    }

    fn bindings_section(&mut self, ui: &mut egui::Ui) {
        // Mode tabs.
        let mut add_mode = false;
        ui.horizontal_wrapped(|ui| {
            let names: Vec<String> = std::iter::once("Modo base".to_string())
                .chain(self.cur_profile().modes.iter().map(|m| m.name.clone()))
                .collect();
            for (i, n) in names.iter().enumerate() {
                let sel = self.mode == i;
                let text = if sel {
                    RichText::new(n).strong().color(theme::ACCENT)
                } else {
                    RichText::new(n)
                };
                if ui.add(egui::Button::selectable(sel, text)).clicked() {
                    self.mode = i;
                    self.buffers.clear();
                }
            }
            if self.cur_profile().modes.len() < config::MAX_MODES_PER_PROFILE
                && ui.button("+ Modo modificador").clicked()
            {
                add_mode = true;
            }
        });
        if add_mode {
            let p = &mut self.draft.profiles[self.profile];
            let used: Vec<Trigger> = p
                .modes
                .iter()
                .map(|m| m.hold)
                .chain(p.bindings.iter().map(|b| b.trigger))
                .collect();
            let hold = [
                Trigger::Mouse(MouseButton::X2),
                Trigger::Mouse(MouseButton::X1),
                Trigger::Key(KeyCombo {
                    mods: Mods::ALT,
                    key: None,
                }),
                Trigger::Key(KeyCombo {
                    mods: Mods::CTRL,
                    key: None,
                }),
                Trigger::Key(KeyCombo {
                    mods: Mods::SHIFT,
                    key: None,
                }),
            ]
            .into_iter()
            .find(|t| !used.contains(t))
            .unwrap_or(Trigger::Key(KeyCombo {
                mods: Mods::WIN,
                key: None,
            }));
            p.modes.push(ModifierMode {
                name: format!("Modo {}", p.modes.len() + 1),
                hold,
                bindings: Vec::new(),
            });
            self.mode = p.modes.len();
        }
        ui.add_space(6.0);

        if self.mode > 0 {
            self.mode_card(ui);
            ui.add_space(8.0);
        }

        let macro_names: Vec<String> = self.draft.macros.iter().map(|m| m.name.clone()).collect();
        let in_mode = self.mode > 0;
        let holds: Vec<(Trigger, String)> = self
            .cur_profile()
            .modes
            .iter()
            .map(|m| (m.hold, m.name.clone()))
            .collect();

        // Mouse card.
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("🖱  Ratón").size(16.0).strong());
            ui.label(
                RichText::new("Pulsa un botón o gira la rueda y se iluminará su fila; con esta ventana en primer plano no ejecutan su acción. El izquierdo y el derecho nunca se reasignan.")
                    .small()
                    .color(theme::MUTED),
            );
            ui.add_space(4.0);
                    let triggers = MouseButton::ALL
                        .iter()
                        .map(|b| Trigger::Mouse(*b))
                        .chain(WheelDir::ALL.iter().map(|d| Trigger::Wheel(*d)));
                    for t in triggers {
                        let glow = self.glow(ui, t);
                        ui.horizontal_top(|ui| {
                        row_label(ui, 215.0, RichText::new(t.label()).color(theme::TEXT.lerp_to_gamma(theme::ACCENT, glow)));
                        if let Some((_, mode_name)) = holds.iter().find(|(h, _)| *h == t) {
                            glow_frame(ui, glow, |ui| ui.label(
                                RichText::new(format!("Tecla del modo «{mode_name}» (si lo pulsas sin usar el modo, hace su clic normal)"))
                                    .color(theme::MUTED),
                            ));
                        } else {
                            let current = self.bindings().iter().find(|b| b.trigger == t).map(|b| b.action.clone());
                            let cx = EditorCtx {
                                in_mode,
                                nested: false,
                                can_hold: matches!(t, Trigger::Mouse(_)),
                                macros: &macro_names,
                            };
                            let id = format!("m-{}-{}-{t}", self.profile, self.mode);
                            if let Some(change) = glow_frame(ui, glow, |ui| {
                                action_editor(ui, &mut self.buffers, &id, current.as_ref(), cx)
                            }) {
                                self.set_binding(t, change);
                            }
                        }
                        });
                    }
        });
        ui.add_space(8.0);

        // Keyboard card.
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("⌨  Teclado").size(16.0).strong());
            ui.label(
                RichText::new("Teclas o combinaciones como F13–F24, Ctrl+F13, Alt+Shift+K. Las modificadoras solas y Ctrl+Alt+Esc no se pueden reasignar.")
                    .small()
                    .color(theme::MUTED),
            );
            ui.add_space(4.0);
            let keyboard: Vec<(Trigger, Action)> = self
                .bindings()
                .iter()
                .filter(|b| matches!(b.trigger, Trigger::Key(_)))
                .map(|b| (b.trigger, b.action.clone()))
                .collect();
            let mut remove = None;
            let mut changes = Vec::new();
                    for (t, a) in &keyboard {
                        let glow = self.glow(ui, *t);
                        ui.horizontal_top(|ui| {
                        row_label(ui, 150.0, RichText::new(t.to_string()).monospace().strong());
                        if ui.button("✕").on_hover_text("Quitar").clicked() {
                            remove = Some(*t);
                        }
                        let cx = EditorCtx {
                            in_mode,
                            nested: false,
                            can_hold: true,
                            macros: &macro_names,
                        };
                        let id = format!("k-{}-{}-{t}", self.profile, self.mode);
                        if let Some(change) = glow_frame(ui, glow, |ui| {
                            action_editor(ui, &mut self.buffers, &id, Some(a), cx)
                        }) {
                            changes.push((*t, change));
                        }
                        });
                    }
            for (t, c) in changes {
                self.set_binding(t, c);
            }
            if let Some(t) = remove {
                self.set_binding(t, None);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add(TextEdit::singleline(&mut self.new_key).desired_width(180.0).hint_text("p. ej. F13 o Ctrl+F14"));
                let parsed = self.new_key.parse::<Trigger>();
                let ok = matches!(parsed, Ok(Trigger::Key(KeyCombo { key: Some(_), .. })));
                if ui.add_enabled(ok, egui::Button::new("Añadir tecla")).clicked() {
                    if let Ok(t) = parsed {
                        if !self.bindings().iter().any(|b| b.trigger == t) {
                            let a = Action::Disabled;
                            self.set_binding(t, Some(a));
                        }
                        self.new_key.clear();
                    }
                }
                if !self.new_key.is_empty() {
                    match parsed {
                        Ok(Trigger::Key(KeyCombo { key: Some(_), .. })) => {}
                        Ok(_) => {
                            ui.colored_label(theme::WARN, "usa la sección Ratón para botones y rueda");
                        }
                        Err(e) => {
                            ui.colored_label(theme::WARN, e.to_string());
                        }
                    }
                }
            });
        });
    }

    fn mode_card(&mut self, ui: &mut egui::Ui) {
        let pi = self.profile;
        let mi = self.mode - 1;
        let mut delete = false;
        let key = format!("hold-{pi}-{mi}");
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let m = &mut self.draft.profiles[pi].modes[mi];
            ui.horizontal(|ui| {
                ui.label("Nombre");
                ui.add(TextEdit::singleline(&mut m.name).desired_width(200.0));
                ui.label("se activa mientras mantienes");
                let presets = [
                    Trigger::Mouse(MouseButton::X2),
                    Trigger::Mouse(MouseButton::X1),
                    Trigger::Mouse(MouseButton::Middle),
                    Trigger::Key(KeyCombo { mods: Mods::ALT, key: None }),
                    Trigger::Key(KeyCombo { mods: Mods::CTRL, key: None }),
                    Trigger::Key(KeyCombo { mods: Mods::SHIFT, key: None }),
                    Trigger::Key(KeyCombo { mods: Mods::WIN, key: None }),
                    Trigger::Key(KeyCombo { mods: Mods::CTRL.union(Mods::SHIFT), key: None }),
                ];
                ComboBox::from_id_salt(("hold", pi, mi))
                    .selected_text(m.hold.to_string())
                    .width(150.0)
                    .show_ui(ui, |ui| {
                        for t in presets {
                            let label = match t {
                                Trigger::Mouse(_) => t.label(),
                                _ => t.to_string(),
                            };
                            ui.selectable_value(&mut m.hold, t, label);
                        }
                    });
                ui.label("u otra:");
                let buf = self.buffers.entry(key.clone()).or_default();
                let resp = ui.add(TextEdit::singleline(buf).desired_width(90.0).hint_text("F13"));
                if resp.lost_focus() {
                    if let Ok(t) = buf.parse::<Trigger>() {
                        if !matches!(t, Trigger::Wheel(_)) {
                            m.hold = t;
                        }
                    }
                    buf.clear();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(RichText::new("Eliminar modo").color(theme::DANGER)).clicked() {
                        delete = true;
                    }
                });
            });
            ui.label(
                RichText::new("Mientras mantienes esa tecla o botón, estas asignaciones sustituyen a las del modo base. Lo que no definas aquí se hereda.")
                    .small()
                    .color(theme::MUTED),
            );
        });
        if delete {
            self.draft.profiles[pi].modes.remove(mi);
            self.mode = 0;
        }
    }

    fn macros_section(&mut self, ui: &mut egui::Ui) {
        ui.columns(2, |cols| {
            // List.
            let ui = &mut cols[0];
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Macros").size(16.0).strong());
                let mut sel = None;
                for (i, m) in self.draft.macros.iter().enumerate() {
                    let text = format!("{}  ·  {} pasos", m.name, m.steps.len());
                    if ui
                        .add_sized(
                            [ui.available_width(), 26.0],
                            egui::Button::selectable(i == self.macro_sel, text),
                        )
                        .clicked()
                    {
                        sel = Some(i);
                    }
                }
                if let Some(i) = sel {
                    if self.recorder.is_some() {
                        self.stop_recording();
                    }
                    self.macro_sel = i;
                    self.buffers.clear();
                }
                if self.draft.macros.is_empty() {
                    ui.label(RichText::new("Aún no hay macros.").color(theme::MUTED));
                }
                ui.add_space(6.0);
                if ui.button("+ Nueva macro").clicked() {
                    let mut n = self.draft.macros.len() + 1;
                    while self.draft.find_macro(&format!("Macro {n}")).is_some() {
                        n += 1;
                    }
                    self.draft.macros.push(MacroDef {
                        name: format!("Macro {n}"),
                        steps: vec![
                            MacroStep::KeyDown(KeyString(Key(b'A'))),
                            MacroStep::KeyUp(KeyString(Key(b'A'))),
                        ],
                    });
                    self.macro_sel = self.draft.macros.len() - 1;
                }
            });

            // Editor.
            let ui = &mut cols[1];
            if self.draft.macros.is_empty() {
                return;
            }
            let mi = self.macro_sel.min(self.draft.macros.len() - 1);
            let used_by = macro_users(&self.draft, &self.draft.macros[mi].name);
            let mut rename: Option<(String, String)> = None;
            let mut delete = false;
            let mut start_rec = false;
            let mut stop_rec = false;
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                let m = &mut self.draft.macros[mi];
                ui.horizontal(|ui| {
                    ui.label("Nombre");
                    let old = m.name.clone();
                    if ui
                        .add(TextEdit::singleline(&mut m.name).desired_width(180.0))
                        .changed()
                    {
                        rename = Some((old, m.name.clone()));
                    }
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if self.recorder.is_some() {
                        let n = self.recorder.as_ref().map_or(0, |r| r.len());
                        if ui
                            .add(theme::accent_button(&format!("■ Detener ({n} eventos)")))
                            .clicked()
                        {
                            stop_rec = true;
                        }
                    } else if ui
                        .add_enabled(self.status.hooks_installed(), egui::Button::new("● Grabar"))
                        .on_hover_text(
                            "Graba lo que teclees en cualquier ventana (sustituye los pasos)",
                        )
                        .on_disabled_hover_text("Reanuda los hooks para grabar")
                        .clicked()
                    {
                        start_rec = true;
                    }
                    ui.checkbox(
                        &mut self.record_opts.ignore_delays,
                        "Ignorar pausas al grabar",
                    );
                    if ui.button("Quitar todas las pausas").clicked() {
                        m.steps = strip_delays(&m.steps);
                    }
                });
                if self.recorder.is_some() {
                    ui.colored_label(
                        theme::ACCENT,
                        "Grabando… escribe la secuencia. Los clics no se graban.",
                    );
                }
                ui.separator();

                let mut action: Option<(usize, i32)> = None; // (index, -1 up / 1 down / 0 delete)
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        egui::Grid::new(("steps", mi))
                            .num_columns(4)
                            .spacing([10.0, 6.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for (i, step) in m.steps.iter_mut().enumerate() {
                                    ui.label(
                                        RichText::new(format!("{}", i + 1)).color(theme::MUTED),
                                    );
                                    let kind = match step {
                                        MacroStep::KeyDown(_) => 0,
                                        MacroStep::KeyUp(_) => 1,
                                        MacroStep::DelayMs(_) => 2,
                                    };
                                    let mut new_kind = kind;
                                    ComboBox::from_id_salt(("kind", mi, i))
                                        .width(110.0)
                                        .selected_text(["Pulsar", "Soltar", "Pausa"][kind])
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(&mut new_kind, 0, "Pulsar");
                                            ui.selectable_value(&mut new_kind, 1, "Soltar");
                                            ui.selectable_value(&mut new_kind, 2, "Pausa");
                                        });
                                    if new_kind != kind {
                                        let key = match step {
                                            MacroStep::KeyDown(k) | MacroStep::KeyUp(k) => *k,
                                            MacroStep::DelayMs(_) => KeyString(Key(b'A')),
                                        };
                                        *step = match new_kind {
                                            0 => MacroStep::KeyDown(key),
                                            1 => MacroStep::KeyUp(key),
                                            _ => MacroStep::DelayMs(50),
                                        };
                                    }
                                    match step {
                                        MacroStep::KeyDown(k) | MacroStep::KeyUp(k) => {
                                            let id = format!("step-{mi}-{i}");
                                            let buf = self
                                                .buffers
                                                .entry(id)
                                                .or_insert_with(|| k.0.name());
                                            let resp = ui.add(
                                                TextEdit::singleline(buf).desired_width(110.0),
                                            );
                                            match buf.parse::<Key>() {
                                                Ok(key) => {
                                                    if resp.changed() {
                                                        *k = KeyString(key);
                                                    }
                                                }
                                                Err(_) => {
                                                    resp.on_hover_text("Tecla desconocida");
                                                }
                                            }
                                        }
                                        MacroStep::DelayMs(ms) => {
                                            ui.add(
                                                DragValue::new(ms)
                                                    .range(0..=config::MAX_DELAY_MS)
                                                    .suffix(" ms"),
                                            );
                                        }
                                    }
                                    ui.horizontal(|ui| {
                                        if ui.small_button("↑").clicked() {
                                            action = Some((i, -1));
                                        }
                                        if ui.small_button("↓").clicked() {
                                            action = Some((i, 1));
                                        }
                                        if ui.small_button("✕").clicked() {
                                            action = Some((i, 0));
                                        }
                                    });
                                    ui.end_row();
                                }
                            });
                    });
                if let Some((i, op)) = action {
                    match op {
                        0 => {
                            m.steps.remove(i);
                        }
                        -1 if i > 0 => m.steps.swap(i, i - 1),
                        1 if i + 1 < m.steps.len() => m.steps.swap(i, i + 1),
                        _ => {}
                    }
                    self.buffers
                        .retain(|k, _| !k.starts_with(&format!("step-{mi}-")));
                }
                ui.horizontal(|ui| {
                    if ui.button("+ Pulsar").clicked() {
                        m.steps.push(MacroStep::KeyDown(KeyString(Key(b'A'))));
                    }
                    if ui.button("+ Soltar").clicked() {
                        m.steps.push(MacroStep::KeyUp(KeyString(Key(b'A'))));
                    }
                    if ui.button("+ Pausa").clicked() {
                        m.steps.push(MacroStep::DelayMs(50));
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if used_by.is_empty() {
                        if ui
                            .button(RichText::new("Eliminar macro").color(theme::DANGER))
                            .clicked()
                        {
                            delete = true;
                        }
                    } else {
                        ui.label(
                            RichText::new(format!("Usada en: {}", used_by.join(", ")))
                                .small()
                                .color(theme::MUTED),
                        );
                    }
                });
            });
            if let Some((old, new)) = rename {
                rename_macro(&mut self.draft, &old, &new);
            }
            if start_rec {
                self.recorder = Some(Recorder::new());
                self.deps.runtime.hooks.set_recording(true);
            }
            if stop_rec {
                self.stop_recording();
                self.buffers.clear();
            }
            if delete {
                self.draft.macros.remove(mi);
                self.macro_sel = mi.saturating_sub(1);
                self.buffers.clear();
            }
        });
    }

    fn exclusions_section(&mut self, ui: &mut egui::Ui) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("🛡  Exclusiones de juegos (Auto-Unhook)").size(16.0).strong());
            ui.label(format!(
                "Cada {:.1} s RustMouse revisa los procesos. Si alguno de esta lista está abierto, desinstala por completo sus hooks de ratón y teclado (UnhookWindowsHookEx) y los vuelve a instalar cuando el juego se cierra.",
                self.draft.general.process_poll_ms as f32 / 1000.0
            ));
            ui.label(
                RichText::new("Pensado para juegos con anti-cheat como Riot Vanguard o VAC. Aun así, revisa siempre las reglas de cada juego.")
                    .small()
                    .color(theme::MUTED),
            );
            if let HookStatus::SuspendedByGame(g) = &self.status {
                ui.colored_label(theme::INFO, format!("Ahora mismo: suspendido porque {g} está en ejecución."));
            }
            ui.add_space(6.0);
            let mut remove = None;
            for (i, p) in self.draft.general.excluded_processes.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(p).monospace());
                    if ui.small_button("✕").clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                self.draft.general.excluded_processes.remove(i);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add(TextEdit::singleline(&mut self.new_exclusion).desired_width(240.0).hint_text("juego.exe"));
                let name = self.new_exclusion.trim().to_string();
                let ok = name.to_ascii_lowercase().ends_with(".exe") && !name.contains(['\\', '/']);
                if ui.add_enabled(ok, egui::Button::new("Añadir")).clicked() {
                    if !self.draft.general.excluded_processes.iter().any(|e| e.eq_ignore_ascii_case(&name)) {
                        self.draft.general.excluded_processes.push(name);
                    }
                    self.new_exclusion.clear();
                }
                if ui.button("Restaurar lista por defecto").clicked() {
                    self.draft.general.excluded_processes =
                        config::DEFAULT_EXCLUDED_PROCESSES.iter().map(|s| s.to_string()).collect();
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("Elegir de los procesos abiertos").clicked() {
                    let mut names = crate::process_monitor::running_process_names();
                    names.sort_by_key(|n| n.to_ascii_lowercase());
                    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
                    self.running_procs = names;
                }
                if !self.running_procs.is_empty() {
                    let mut picked: Option<String> = None;
                    ComboBox::from_id_salt("procs")
                        .selected_text("Selecciona…")
                        .width(260.0)
                        .show_ui(ui, |ui| {
                            for n in &self.running_procs {
                                if ui.selectable_label(false, n).clicked() {
                                    picked = Some(n.clone());
                                }
                            }
                        });
                    if let Some(n) = picked {
                        if !self.draft.general.excluded_processes.iter().any(|e| e.eq_ignore_ascii_case(&n)) {
                            self.draft.general.excluded_processes.push(n);
                        }
                    }
                }
            });
        });
    }

    fn settings_section(&mut self, ui: &mut egui::Ui) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Ajustes").size(16.0).strong());
            ui.checkbox(&mut self.draft.general.start_hidden, "Iniciar oculto en la bandeja del sistema");
            ui.horizontal(|ui| {
                ui.label("Revisar procesos cada");
                ui.add(DragValue::new(&mut self.draft.general.process_poll_ms).range(500..=10_000).speed(50).suffix(" ms"));
            });
            ui.add_space(6.0);
            ui.label(RichText::new("Archivo de configuración").strong());
            let path = self.deps.runtime.path.display().to_string();
            ui.label(RichText::new(&path).monospace().small());
            ui.horizontal(|ui| {
                if ui.button("Abrir carpeta").clicked() {
                    if let Some(dir) = self.deps.runtime.path.parent() {
                        let _ = std::process::Command::new("explorer").arg(dir).spawn();
                    }
                }
                ui.label(
                    RichText::new("Puedes editarlo a mano: los cambios se recargan solos y, si tiene errores, se ignora y se mantiene la configuración anterior.")
                        .small()
                        .color(theme::MUTED),
                );
            });
            ui.add_space(6.0);
            ui.label(RichText::new("Atajo de pánico").strong());
            ui.label("Ctrl+Alt+Esc pausa o reanuda los hooks desde cualquier aplicación.");
            ui.add_space(6.0);
            ui.label(
                RichText::new("RustMouse se distribuye bajo MIT OR Apache-2.0.")
                    .small()
                    .color(theme::MUTED),
            );
        });
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        self.revalidate();
        ui.add_space(4.0);
        if !self.errors.is_empty() {
            for e in self.errors.iter().take(3) {
                ui.colored_label(theme::DANGER, format!("• {e}"));
            }
            if self.errors.len() > 3 {
                ui.colored_label(theme::DANGER, format!("… y {} más", self.errors.len() - 3));
            }
        }
        ui.horizontal(|ui| {
            if self.dirty() {
                ui.colored_label(theme::WARN, "Cambios sin guardar");
            } else {
                ui.label(
                    RichText::new("Todo guardado. Cerrar la ventana deja RustMouse en la bandeja.")
                        .color(theme::MUTED),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let can_save = self.dirty() && self.errors.is_empty();
                if ui
                    .add_enabled(can_save, theme::accent_button("Guardar"))
                    .clicked()
                {
                    self.save();
                }
                if ui
                    .add_enabled(self.dirty(), egui::Button::new("Descartar cambios"))
                    .clicked()
                {
                    self.draft = self.saved.clone();
                    self.disk_changed = false;
                    self.buffers.clear();
                    self.clamp_selection();
                }
            });
        });
        ui.add_space(4.0);
    }

    fn banners(&mut self, ui: &mut egui::Ui) {
        if self.disk_changed {
            ui.horizontal(|ui| {
                ui.colored_label(
                    theme::WARN,
                    "config.toml cambió en disco mientras editabas.",
                );
                if ui.button("Cargar versión del disco").clicked() {
                    self.draft = self.saved.clone();
                    self.disk_changed = false;
                    self.buffers.clear();
                    self.clamp_selection();
                }
            });
        }
        let mut dismiss = None;
        for (i, (level, text)) in self.messages.iter().enumerate() {
            let color = match level {
                Level::Info => theme::INFO,
                Level::Ok => theme::OK,
                Level::Error => theme::DANGER,
            };
            egui::Frame::new()
                .fill(theme::CARD)
                .stroke(egui::Stroke::new(1.0, color))
                .corner_radius(6)
                .inner_margin(8)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.colored_label(color, text);
                        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                            if ui.small_button("✕").clicked() {
                                dismiss = Some(i);
                            }
                        });
                    });
                });
        }
        if let Some(i) = dismiss {
            self.messages.remove(i);
        }
    }

    fn close_dialog(&mut self, ctx: &egui::Context) {
        let Some(kind) = self.pending_close else {
            return;
        };
        let mut choice = None;
        egui::Modal::new(egui::Id::unique("rustmouse.close_dialog")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(RichText::new("¿Guardar los cambios?").strong().size(16.0));
            ui.label("Tienes cambios sin guardar en la configuración.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let can_save = self.errors.is_empty();
                if ui
                    .add_enabled(can_save, theme::accent_button("Guardar"))
                    .clicked()
                {
                    choice = Some(1);
                }
                if ui.button("Descartar").clicked() {
                    choice = Some(2);
                }
                if ui.button("Cancelar").clicked() {
                    choice = Some(0);
                }
            });
        });
        match choice {
            Some(0) => {
                self.pending_close = None;
                self.outcome.borrow_mut().quit = false;
            }
            Some(c) => {
                if c == 1 {
                    self.save();
                }
                self.pending_close = None;
                self.allow_close = true;
                let _ = kind;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            None => {}
        }
    }
}

/// `profile → mode → trigger` places where a macro is used.
fn macro_users(cfg: &Config, name: &str) -> Vec<String> {
    let mut out = Vec::new();
    for p in &cfg.profiles {
        let check = |bs: &[Binding], where_: &str, out: &mut Vec<String>| {
            for b in bs {
                if b.action.uses_macro(name) {
                    out.push(format!("{} ({where_}, {})", p.name, b.trigger));
                }
            }
        };
        check(&p.bindings, "base", &mut out);
        for m in &p.modes {
            check(&m.bindings, &m.name, &mut out);
        }
    }
    out
}

fn rename_macro(cfg: &mut Config, old: &str, new: &str) {
    for p in &mut cfg.profiles {
        let all = p
            .bindings
            .iter_mut()
            .chain(p.modes.iter_mut().flat_map(|m| m.bindings.iter_mut()));
        for b in all {
            b.action.for_each_macro(&mut |name| {
                if name == old {
                    *name = new.to_string();
                }
            });
        }
    }
}

const COMBO_PRESETS: &[(&str, &str)] = &[
    ("Atrás", "Alt+Left"),
    ("Adelante", "Alt+Right"),
    ("Mantener selector de ventanas", "Alt+Tab"),
    ("Copiar", "Ctrl+C"),
    ("Pegar", "Ctrl+V"),
    ("Cortar", "Ctrl+X"),
    ("Deshacer", "Ctrl+Z"),
    ("Rehacer", "Ctrl+Y"),
    ("Seleccionar todo", "Ctrl+A"),
    ("Guardar", "Ctrl+S"),
    ("Actualizar", "F5"),
    ("Pestaña siguiente", "Ctrl+Tab"),
    ("Pestaña anterior", "Ctrl+Shift+Tab"),
    ("Cerrar pestaña", "Ctrl+W"),
    ("Reabrir pestaña", "Ctrl+Shift+T"),
    ("Cerrar ventana", "Alt+F4"),
    ("Mostrar escritorio", "Win+D"),
    ("Explorador de archivos", "Win+E"),
    ("Vista de tareas", "Win+Tab"),
    ("Captura de pantalla", "Win+Shift+S"),
];

/// What an [`action_editor`] may offer.
#[derive(Clone, Copy)]
struct EditorCtx<'a> {
    /// Editing a modifier mode: "no binding" means "inherit".
    in_mode: bool,
    /// Editing one action of a [`Action::Timed`].
    nested: bool,
    /// The trigger can be held down (everything but the wheel).
    can_hold: bool,
    macros: &'a [String],
}

/// The text shown for an action in the dropdown; it also tells entries apart.
fn action_label(a: Option<&Action>, cx: EditorCtx<'_>) -> String {
    match a {
        None if cx.in_mode => "Heredar del modo base".into(),
        Some(Action::Default) if cx.nested => "Su función normal".into(),
        None | Some(Action::Default) => "Predeterminado (sin cambios)".into(),
        Some(Action::Click { button }) => format!("Clic {}", button.label().to_lowercase()),
        Some(Action::Wheel { dir }) => Trigger::Wheel(*dir).label(),
        Some(
            a @ Action::KeyCombo {
                keys,
                send: SendMode::During,
                ..
            },
        ) => {
            let combo = keys.0.to_string();
            COMBO_PRESETS
                .iter()
                .find(|(_, c)| *c == combo)
                .map_or_else(|| a.kind_label().into(), |(n, c)| format!("{n} ({c})"))
        }
        Some(a) => a.kind_label().into(),
    }
}

/// Dropdown entries, in groups.
fn action_choices(current: Option<&Action>, cx: EditorCtx<'_>) -> Vec<Vec<Option<Action>>> {
    let mut general = Vec::new();
    if cx.in_mode {
        general.push(None);
    }
    general.push((cx.in_mode || cx.nested).then_some(Action::Default));
    general.push(Some(Action::Disabled));
    let keys = match current {
        // Not for shortcuts from the list: they have their own entry.
        Some(a @ Action::KeyCombo { keys, .. }) if action_label(current, cx) == a.kind_label() => {
            keys.0
        }
        _ => "Ctrl+Shift+K".parse().expect("valid"),
    };
    let mut configurable = vec![
        Some(Action::combo(keys)),
        Some(Action::Macro {
            name: cx.macros.first().cloned().unwrap_or_default(),
            mode: MacroMode::OneShot,
            ignore_delays: false,
            repeat_delay_ms: 100,
        }),
        Some(Action::Media {
            key: MediaKey::PlayPause,
        }),
    ];
    if cx.can_hold && !cx.nested {
        configurable.push(Some(Action::Timed {
            click: Box::new(Action::Default),
            steps: vec![TimedStep {
                after_ms: 500,
                action: Action::Disabled,
            }],
        }));
    }
    let mut mouse: Vec<_> = ClickButton::ALL
        .iter()
        .map(|b| Some(Action::Click { button: *b }))
        .collect();
    mouse.push(Some(Action::DoubleClick {
        button: ClickButton::Left,
    }));
    mouse.extend(
        WheelDir::ALL
            .iter()
            .map(|d| Some(Action::Wheel { dir: *d })),
    );
    mouse.push(Some(Action::HoldButton {
        button: ClickButton::Left,
        sticky: false,
    }));
    let mut cursor = Vec::new();
    if cx.can_hold {
        cursor.push(Some(Action::CursorSpeed {
            speed: 3,
            sticky: false,
        }));
    }
    cursor.push(Some(Action::CycleCursorSpeed));
    let presets = COMBO_PRESETS
        .iter()
        .map(|(_, c)| Some(Action::combo(c.parse().expect("valid preset"))))
        .collect();
    vec![general, configurable, mouse, cursor, presets]
}

/// Edits one binding's action. Returns `Some(None)` to remove the binding
/// (= default / inherit) and `Some(Some(a))` to set it.
fn action_editor(
    ui: &mut egui::Ui,
    buffers: &mut HashMap<String, String>,
    id: &str,
    current: Option<&Action>,
    cx: EditorCtx<'_>,
) -> Option<Option<Action>> {
    let mut result = None;
    ui.vertical(|ui| {
        ui.horizontal_wrapped(|ui| {
            let selected = action_label(current, cx);
            ComboBox::from_id_salt((id, "kind"))
                .width(250.0)
                .height(420.0)
                .selected_text(&selected)
                .show_ui(ui, |ui| {
                    for (i, group) in action_choices(current, cx).into_iter().enumerate() {
                        if i > 0 {
                            ui.separator();
                        }
                        for choice in group {
                            let label = action_label(choice.as_ref(), cx);
                            let is_current = label == selected;
                            if ui.selectable_label(is_current, label).clicked() && !is_current {
                                result = Some(choice);
                            }
                        }
                    }
                });
            if result.is_none() {
                if let Some(a) = current {
                    result = action_options(ui, buffers, id, a, cx).map(Some);
                }
            }
        });
        if let (None, Some(Action::Timed { click, steps })) = (&result, current) {
            result = timed_editor(ui, buffers, id, click, steps, cx).map(Some);
        }
    });
    result
}

/// The controls next to the dropdown. Returns the edited action, if changed.
fn action_options(
    ui: &mut egui::Ui,
    buffers: &mut HashMap<String, String>,
    id: &str,
    current: &Action,
    cx: EditorCtx<'_>,
) -> Option<Action> {
    let mut edited = current.clone();
    let repeat_delay = |ui: &mut egui::Ui, ms: &mut u32| {
        ui.add(
            DragValue::new(ms)
                .range(config::MIN_REPEAT_DELAY_MS..=config::MAX_DELAY_MS)
                .suffix(" ms"),
        )
        .on_hover_text("Pausa entre repeticiones");
    };
    match &mut edited {
        Action::KeyCombo {
            keys,
            send,
            repeat_delay_ms,
        } => {
            let buf = buffers
                .entry(id.to_string())
                .or_insert_with(|| keys.0.to_string());
            let resp = ui.add(
                TextEdit::singleline(buf)
                    .desired_width(120.0)
                    .hint_text("Ctrl+Shift+T"),
            );
            match buf.parse::<KeyCombo>() {
                Ok(c) if resp.changed() => keys.0 = c,
                // Changed elsewhere (dropdown, reload, discard).
                Ok(c) if !resp.has_focus() && c != keys.0 => *buf = keys.0.to_string(),
                Ok(_) => {}
                Err(e) => {
                    ui.colored_label(theme::WARN, "⚠")
                        .on_hover_text(e.to_string());
                }
            }
            ComboBox::from_id_salt((id, "send"))
                .width(190.0)
                .selected_text(send.label())
                .show_ui(ui, |ui| {
                    for m in SendMode::ALL {
                        ui.selectable_value(send, m, m.label());
                    }
                })
                .response
                .on_hover_text("Cuándo se envían las teclas");
            if send.repeats() {
                repeat_delay(ui, repeat_delay_ms);
            }
        }
        Action::Macro {
            name,
            mode,
            ignore_delays,
            repeat_delay_ms,
        } => {
            if cx.macros.is_empty() {
                ui.colored_label(theme::WARN, "Crea una macro en la pestaña Macros");
            } else {
                ComboBox::from_id_salt((id, "macro"))
                    .width(140.0)
                    .selected_text(if name.is_empty() {
                        "—".to_string()
                    } else {
                        name.clone()
                    })
                    .show_ui(ui, |ui| {
                        for m in cx.macros {
                            ui.selectable_value(name, m.clone(), m);
                        }
                    });
            }
            ComboBox::from_id_salt((id, "mode"))
                .width(140.0)
                .selected_text(mode_label(*mode))
                .show_ui(ui, |ui| {
                    for m in [
                        MacroMode::OneShot,
                        MacroMode::HoldToRepeat,
                        MacroMode::Toggle,
                    ] {
                        ui.selectable_value(mode, m, mode_label(m));
                    }
                });
            ui.checkbox(ignore_delays, "sin pausas");
            if *mode != MacroMode::OneShot {
                repeat_delay(ui, repeat_delay_ms);
            }
        }
        Action::Media { key } => {
            ComboBox::from_id_salt((id, "media"))
                .width(160.0)
                .selected_text(key.label())
                .show_ui(ui, |ui| {
                    for m in MediaKey::ALL {
                        ui.selectable_value(key, m, m.label());
                    }
                });
        }
        Action::DoubleClick { button } => click_picker(ui, id, button),
        Action::HoldButton { button, sticky } => {
            click_picker(ui, id, button);
            ui.checkbox(sticky, "fijo")
                .on_hover_text("Una pulsación lo deja apretado y la siguiente lo suelta");
        }
        Action::CursorSpeed { speed, sticky } => {
            ui.add(
                DragValue::new(speed)
                    .range(config::CURSOR_SPEEDS)
                    .prefix("velocidad "),
            )
            .on_hover_text("De 1 (muy lento) a 20. La normal de Windows es 10.");
            ui.checkbox(sticky, "fijo")
                .on_hover_text("Una pulsación lo activa y la siguiente lo desactiva");
        }
        Action::Default
        | Action::Disabled
        | Action::Click { .. }
        | Action::Wheel { .. }
        | Action::CycleCursorSpeed
        | Action::Timed { .. } => {}
    }
    (edited != *current).then_some(edited)
}

fn timed_editor(
    ui: &mut egui::Ui,
    buffers: &mut HashMap<String, String>,
    id: &str,
    click: &Action,
    steps: &[TimedStep],
    cx: EditorCtx<'_>,
) -> Option<Action> {
    let nested = EditorCtx {
        in_mode: false,
        nested: true,
        ..cx
    };
    let (mut new_click, mut new_steps) = (click.clone(), steps.to_vec());
    ui.horizontal(|ui| {
        ui.label(RichText::new("clic normal").color(theme::MUTED));
        if let Some(Some(a)) =
            action_editor(ui, buffers, &format!("{id}/click"), Some(click), nested)
        {
            new_click = a;
        }
    });
    let mut remove = None;
    for (i, s) in new_steps.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.label(RichText::new("tras").color(theme::MUTED));
            // Keep the steps in order while dragging.
            let min = i.checked_sub(1).map_or(1, |p| steps[p].after_ms + 1);
            let max = steps
                .get(i + 1)
                .map_or(config::MAX_DELAY_MS, |n| n.after_ms - 1);
            ui.add(
                DragValue::new(&mut s.after_ms)
                    .range(min..=max.max(min))
                    .speed(10)
                    .suffix(" ms"),
            );
            let step_id = format!("{id}/{i}");
            if let Some(Some(a)) =
                action_editor(ui, buffers, &step_id, Some(&steps[i].action), nested)
            {
                s.action = a;
            }
            if steps.len() > 1 && ui.button("✕").on_hover_text("Quitar").clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        new_steps.remove(i);
    }
    let last = steps.last().map_or(0, |s| s.after_ms);
    if steps.len() < config::MAX_TIMED_STEPS
        && last < config::MAX_DELAY_MS
        && ui.button("+ Otro tiempo").clicked()
    {
        new_steps.push(TimedStep {
            after_ms: (last + 500).min(config::MAX_DELAY_MS),
            action: Action::Disabled,
        });
    }
    (new_click != *click || new_steps != steps).then(|| Action::Timed {
        click: Box::new(new_click),
        steps: new_steps,
    })
}

/// Dropdown for the mouse button an action presses.
fn click_picker(ui: &mut egui::Ui, id: &str, b: &mut ClickButton) {
    ComboBox::from_id_salt((id, "btn"))
        .width(160.0)
        .selected_text(b.label())
        .show_ui(ui, |ui| {
            for c in ClickButton::ALL {
                ui.selectable_value(b, c, c.label());
            }
        });
}

/// First column of a binding's row.
fn row_label(ui: &mut egui::Ui, width: f32, text: RichText) {
    let size = egui::vec2(width, 34.0);
    ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
        ui.set_min_size(size);
        ui.label(text);
    });
}

/// How long a row stays lit after its trigger is released.
const GLOW: Duration = Duration::from_millis(900);

/// A trigger the user just pressed, to point out its row.
struct Lit {
    at: Instant,
    held: bool,
    /// The row has not been scrolled into view yet.
    fresh: bool,
}

impl Lit {
    /// 1.0 = fully lit, 0.0 = off.
    fn strength(&self) -> f32 {
        if self.held {
            return 1.0;
        }
        1.0 - (self.at.elapsed().as_secs_f32() / GLOW.as_secs_f32()).min(1.0)
    }
}

/// Draws a binding's row content, lit up if its trigger was just pressed.
fn glow_frame<R>(ui: &mut egui::Ui, glow: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let r = egui::Frame::new()
        .fill(theme::ACCENT.gamma_multiply(0.30 * glow))
        .stroke(egui::Stroke::new(2.0, theme::ACCENT.gamma_multiply(glow)))
        .corner_radius(6)
        .inner_margin(4)
        .show(ui, add);
    r.inner
}

fn mode_label(m: MacroMode) -> &'static str {
    match m {
        MacroMode::OneShot => "Una vez",
        MacroMode::HoldToRepeat => "Repetir al mantener",
        MacroMode::Toggle => "Activar / desactivar",
    }
}

impl eframe::App for App<'_> {
    /// Runs even while the window is minimized or covered, when `ui` does
    /// not: the tray menu has to keep working then.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll(ctx);

        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.pending_close.is_none() {
                self.request_close(ctx, PendingClose::Close);
            }
        }
        self.outcome.borrow_mut().status = self.status.clone();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::Panel::left("sidebar")
            .exact_size(250.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(0x1A, 0x1C, 0x22))
                    .inner_margin(12),
            )
            .show(ui, |ui| self.sidebar(ui));

        egui::Panel::bottom("footer")
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .inner_margin(egui::Margin::symmetric(16, 6)),
            )
            .show(ui, |ui| self.footer(ui));

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(16))
            .show(ui, |ui| {
                self.clamp_selection();
                self.banners(ui);
                self.header(ui);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.section {
                        Section::Bindings => self.bindings_section(ui),
                        Section::Macros => self.macros_section(ui),
                        Section::Exclusions => self.exclusions_section(ui),
                        Section::Settings => self.settings_section(ui),
                    });
            });

        self.close_dialog(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.recorder.is_some() {
            self.deps.runtime.hooks.set_recording(false);
        }
        if self.capture_since.is_some() {
            self.deps.runtime.hooks.cancel_capture();
        }
        self.outcome.borrow_mut().status = self.status.clone();
    }
}
