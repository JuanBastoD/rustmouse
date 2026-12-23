//! System tray icon (`tray-icon`): status, "Abrir configuración",
//! "Perfil" (switch the general profile), "Pausar / Reanudar hooks" and "Salir".
//!
//! The icon is drawn in code (no image files) and its colour follows the
//! engine status: orange = Activo, grey = Pausado, blue = Suspendido por juego.
//!
//! `TrayIcon` must stay on the thread that created it (the main thread).
//! Menu clicks arrive on tray-icon's own handler, which only forwards them
//! through a channel and wakes the main thread.

use crossbeam_channel::Sender;
use tray_icon::menu::{
    CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::config::Config;
use crate::process_monitor::HookStatus;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    Open,
    TogglePause,
    /// Switch to this general profile.
    Activate(String),
    Quit,
}

/// Raw events from tray-icon's handlers, mapped on the main thread.
#[derive(Clone, Debug)]
pub enum TrayMsg {
    Menu(MenuId),
    DoubleClick,
}

pub struct Tray {
    icon: TrayIcon,
    status_item: MenuItem,
    pause_item: MenuItem,
    open_id: MenuId,
    pause_id: MenuId,
    quit_id: MenuId,
    profile_menu: Submenu,
    /// Menu entry and name of each general profile.
    profiles: Vec<(CheckMenuItem, String)>,
    active: String,
    last: HookStatus,
}

fn status_color(s: &HookStatus) -> [u8; 3] {
    match s {
        HookStatus::Active => [0xE4, 0x6C, 0x3A],
        HookStatus::Paused => [0x7A, 0x80, 0x8A],
        HookStatus::SuspendedByGame(_) => [0x58, 0xA6, 0xFF],
    }
}

/// A 32×32 rounded mouse silhouette with a status-coloured wheel.
pub fn icon_rgba(accent: [u8; 3]) -> Vec<u8> {
    const N: i32 = 32;
    let mut px = vec![0u8; (N * N * 4) as usize];
    let body = [0xE6u8, 0xE8, 0xEB];
    for y in 0..N {
        for x in 0..N {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            // Ellipse body.
            let (cx, cy, rx, ry) = (16.0, 16.5, 10.5, 14.5);
            let e = ((fx - cx) / rx).powi(2) + ((fy - cy) / ry).powi(2);
            let i = ((y * N + x) * 4) as usize;
            if e <= 1.0 {
                let mut c = if e > 0.78 { [0x16, 0x18, 0x1D] } else { body };
                // Split line between the buttons.
                if (15..=16).contains(&x) && y < 14 && e <= 0.78 {
                    c = [0x16, 0x18, 0x1D];
                }
                // Wheel.
                if (14..=17).contains(&x) && (6..=12).contains(&y) {
                    c = accent;
                }
                // Lower half tinted with the status colour.
                if y >= 20 && e <= 0.78 {
                    c = accent;
                }
                px[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 0xFF]);
            }
        }
    }
    px
}

fn make_icon(s: &HookStatus) -> Option<Icon> {
    Icon::from_rgba(icon_rgba(status_color(s)), 32, 32).ok()
}

fn tooltip(s: &HookStatus, profile: &str) -> String {
    format!("RustMouse — {} — {profile}", s.label())
}

fn pause_label(s: &HookStatus) -> &'static str {
    match s {
        HookStatus::Active => "Pausar hooks",
        HookStatus::Paused => "Reanudar hooks",
        HookStatus::SuspendedByGame(_) => "Pausar / Reanudar hooks",
    }
}

impl Tray {
    pub fn new(status: &HookStatus, cfg: &Config) -> Result<Tray, String> {
        let status_item = MenuItem::new(format!("Estado: {}", status.label()), false, None);
        let open = MenuItem::new("Abrir configuración", true, None);
        let pause_item = MenuItem::new(pause_label(status), true, None);
        let quit = MenuItem::new("Salir", true, None);
        let profile_menu = Submenu::new("Perfil", true);
        let menu = Menu::new();
        menu.append_items(&[
            &status_item,
            &PredefinedMenuItem::separator(),
            &open,
            &profile_menu,
            &pause_item,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .map_err(|e| e.to_string())?;

        let mut builder = TrayIconBuilder::new().with_menu(Box::new(menu));
        if let Some(icon) = make_icon(status) {
            builder = builder.with_icon(icon);
        }
        let icon = builder.build().map_err(|e| e.to_string())?;
        let mut tray = Tray {
            icon,
            open_id: open.id().clone(),
            pause_id: pause_item.id().clone(),
            quit_id: quit.id().clone(),
            status_item,
            pause_item,
            profile_menu,
            profiles: Vec::new(),
            active: String::new(),
            last: status.clone(),
        };
        tray.set_profiles(cfg);
        Ok(tray)
    }

    /// Route tray-icon's callbacks into `tx` and wake the main thread.
    pub fn forward_events<W: Fn() + Send + Sync + Clone + 'static>(tx: Sender<TrayMsg>, wake: W) {
        let (tx2, wake2) = (tx.clone(), wake.clone());
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
            let _ = tx.send(TrayMsg::Menu(e.id));
            wake();
        })));
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            if let TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } = e
            {
                let _ = tx2.send(TrayMsg::DoubleClick);
                wake2();
            }
        }));
    }

    pub fn command_for(&self, msg: &TrayMsg) -> Option<TrayCommand> {
        match msg {
            TrayMsg::DoubleClick => Some(TrayCommand::Open),
            TrayMsg::Menu(id) if *id == self.open_id => Some(TrayCommand::Open),
            TrayMsg::Menu(id) if *id == self.pause_id => Some(TrayCommand::TogglePause),
            TrayMsg::Menu(id) if *id == self.quit_id => Some(TrayCommand::Quit),
            TrayMsg::Menu(id) => self
                .profiles
                .iter()
                .find(|(item, _)| item.id() == id)
                .map(|(_, name)| TrayCommand::Activate(name.clone())),
        }
    }

    /// Lists the general profiles and ticks the active one. Also needed
    /// after any click there: Windows toggles the tick on its own.
    pub fn set_profiles(&mut self, cfg: &Config) {
        for (item, _) in self.profiles.drain(..) {
            let _ = self.profile_menu.remove(&item);
        }
        self.active = cfg
            .active_profile_index()
            .map(|i| cfg.profiles[i].name.clone())
            .unwrap_or_default();
        for name in cfg.general_profiles() {
            // "&" marks a keyboard shortcut in menus.
            let text = name.replace('&', "&&");
            let item = CheckMenuItem::new(text, true, name == self.active, None);
            let _ = self.profile_menu.append(&item);
            self.profiles.push((item, name.to_string()));
        }
        let _ = self
            .icon
            .set_tooltip(Some(tooltip(&self.last, &self.active)));
    }

    pub fn set_status(&mut self, s: &HookStatus) {
        if self.last == *s {
            return;
        }
        self.last = s.clone();
        let _ = self.icon.set_icon(make_icon(s));
        let _ = self.icon.set_tooltip(Some(tooltip(s, &self.active)));
        self.status_item.set_text(format!("Estado: {}", s.label()));
        self.pause_item.set_text(pause_label(s));
    }
}
