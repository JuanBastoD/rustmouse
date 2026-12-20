//! `config.toml` schema, defaults, validation, atomic saving and hot reload.
//!
//! Everything here is platform-independent and unit-tested on any host.
//!
//! Safety guarantees enforced by [`Config::validate`]:
//! * the left and right mouse buttons can never be used as triggers, so the
//!   user can always click;
//! * the panic hotkey (`Ctrl+Alt+Esc`) can never be remapped;
//! * modifier keys on their own can never be remapped;
//! * repeating macros always have a minimum pause, so they cannot flood input.
//!
//! An invalid file is never applied: the last good configuration keeps
//! running and the error is shown in the UI.

use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::keys::{vk, Key, KeyCombo, KeyParseError, Mods};

pub const CONFIG_FILE_NAME: &str = "config.toml";
pub const CURRENT_VERSION: u32 = 1;

pub const MAX_PROFILES: usize = 64;
pub const MAX_MODES_PER_PROFILE: usize = 8;
pub const MAX_BINDINGS_PER_MODE: usize = 128;
pub const MAX_MACRO_STEPS: usize = 1000;
pub const MAX_DELAY_MS: u32 = 60_000;
pub const MIN_REPEAT_DELAY_MS: u32 = 10;

/// Processes that make RustMouse remove its hooks completely.
pub const DEFAULT_EXCLUDED_PROCESSES: &[&str] = &[
    "VALORANT-Win64-Shipping.exe",
    "League of Legends.exe",
    "LeagueClient.exe",
    "cs2.exe",
    "vgc.exe",
];

// ---------------------------------------------------------------------------
// Triggers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Middle,
    X1,
    X2,
}

impl MouseButton {
    pub const ALL: [MouseButton; 3] = [MouseButton::Middle, MouseButton::X1, MouseButton::X2];
    pub fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WheelDir {
    Up,
    Down,
    Left,
    Right,
}

impl WheelDir {
    pub const ALL: [WheelDir; 4] = [
        WheelDir::Up,
        WheelDir::Down,
        WheelDir::Left,
        WheelDir::Right,
    ];
}

/// What the user presses. Serialized as a string, e.g. `"XButton1"`,
/// `"WheelUp"`, `"Ctrl+F13"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Trigger {
    Mouse(MouseButton),
    Wheel(WheelDir),
    Key(KeyCombo),
}

impl Trigger {
    pub const PANIC: KeyCombo = KeyCombo {
        mods: Mods(Mods::CTRL.0 | Mods::ALT.0),
        key: Some(Key(vk::ESCAPE)),
    };

    pub fn label(&self) -> String {
        match self {
            Trigger::Mouse(MouseButton::Middle) => "Botón central (MBUTTON)".into(),
            Trigger::Mouse(MouseButton::X1) => "Botón lateral atrás (XBUTTON1)".into(),
            Trigger::Mouse(MouseButton::X2) => "Botón lateral adelante (XBUTTON2)".into(),
            Trigger::Wheel(WheelDir::Up) => "Rueda arriba".into(),
            Trigger::Wheel(WheelDir::Down) => "Rueda abajo".into(),
            Trigger::Wheel(WheelDir::Left) => "Rueda izquierda".into(),
            Trigger::Wheel(WheelDir::Right) => "Rueda derecha".into(),
            Trigger::Key(k) => k.to_string(),
        }
    }
}

impl fmt::Display for Trigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Trigger::Mouse(MouseButton::Middle) => f.write_str("MButton"),
            Trigger::Mouse(MouseButton::X1) => f.write_str("XButton1"),
            Trigger::Mouse(MouseButton::X2) => f.write_str("XButton2"),
            Trigger::Wheel(WheelDir::Up) => f.write_str("WheelUp"),
            Trigger::Wheel(WheelDir::Down) => f.write_str("WheelDown"),
            Trigger::Wheel(WheelDir::Left) => f.write_str("WheelLeft"),
            Trigger::Wheel(WheelDir::Right) => f.write_str("WheelRight"),
            Trigger::Key(k) => write!(f, "{k}"),
        }
    }
}

impl FromStr for Trigger {
    type Err = KeyParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let t = s.trim();
        let lower = t.to_ascii_lowercase();
        let named = match lower.as_str() {
            "mbutton" | "middle" | "middlebutton" => Some(Trigger::Mouse(MouseButton::Middle)),
            "xbutton1" | "x1" | "back" => Some(Trigger::Mouse(MouseButton::X1)),
            "xbutton2" | "x2" | "forward" => Some(Trigger::Mouse(MouseButton::X2)),
            "wheelup" => Some(Trigger::Wheel(WheelDir::Up)),
            "wheeldown" => Some(Trigger::Wheel(WheelDir::Down)),
            "wheelleft" => Some(Trigger::Wheel(WheelDir::Left)),
            "wheelright" => Some(Trigger::Wheel(WheelDir::Right)),
            "lbutton" | "rbutton" | "left button" | "right button" => {
                return Err(KeyParseError(
                    "los botones izquierdo y derecho no se pueden reasignar (así nunca pierdes el control del ratón)".into(),
                ))
            }
            _ => None,
        };
        match named {
            Some(t) => Ok(t),
            None => Ok(Trigger::Key(t.parse()?)),
        }
    }
}

impl TryFrom<String> for Trigger {
    type Error = KeyParseError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}
impl From<Trigger> for String {
    fn from(t: Trigger) -> String {
        t.to_string()
    }
}

/// `KeyCombo` as a TOML string.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ComboString(pub KeyCombo);

impl TryFrom<String> for ComboString {
    type Error = KeyParseError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse().map(ComboString)
    }
}
impl From<ComboString> for String {
    fn from(c: ComboString) -> String {
        c.0.to_string()
    }
}

/// `Key` as a TOML string.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct KeyString(pub Key);

impl TryFrom<String> for KeyString {
    type Error = KeyParseError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse().map(KeyString)
    }
}
impl From<KeyString> for String {
    fn from(k: KeyString) -> String {
        k.0.name()
    }
}

// ---------------------------------------------------------------------------
// Actions and macros
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MacroMode {
    /// Runs the macro once per press.
    #[default]
    OneShot,
    /// Repeats while the trigger is held.
    HoldToRepeat,
    /// First press starts repeating, second press stops.
    Toggle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaKey {
    PlayPause,
    Next,
    Previous,
    Stop,
    VolumeUp,
    VolumeDown,
    Mute,
}

impl MediaKey {
    pub const ALL: [MediaKey; 7] = [
        MediaKey::PlayPause,
        MediaKey::Next,
        MediaKey::Previous,
        MediaKey::Stop,
        MediaKey::VolumeUp,
        MediaKey::VolumeDown,
        MediaKey::Mute,
    ];
    pub fn vk(self) -> u8 {
        match self {
            MediaKey::PlayPause => vk::MEDIA_PLAY_PAUSE,
            MediaKey::Next => vk::MEDIA_NEXT_TRACK,
            MediaKey::Previous => vk::MEDIA_PREV_TRACK,
            MediaKey::Stop => vk::MEDIA_STOP,
            MediaKey::VolumeUp => vk::VOLUME_UP,
            MediaKey::VolumeDown => vk::VOLUME_DOWN,
            MediaKey::Mute => vk::VOLUME_MUTE,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            MediaKey::PlayPause => "Reproducir / Pausar",
            MediaKey::Next => "Siguiente pista",
            MediaKey::Previous => "Pista anterior",
            MediaKey::Stop => "Detener",
            MediaKey::VolumeUp => "Subir volumen",
            MediaKey::VolumeDown => "Bajar volumen",
            MediaKey::Mute => "Silenciar",
        }
    }
}

fn default_repeat_delay() -> u32 {
    100
}
fn is_false(b: &bool) -> bool {
    !*b
}
fn is_default_repeat(v: &u32) -> bool {
    *v == default_repeat_delay()
}
fn is_oneshot(m: &MacroMode) -> bool {
    *m == MacroMode::OneShot
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum Action {
    /// Let the original input through untouched.
    Default,
    /// Swallow the input.
    Disabled,
    /// Press a key combination, e.g. `Ctrl+C`.
    KeyCombo { keys: ComboString },
    /// Run a macro from `[[macros]]` by name.
    Macro {
        name: String,
        #[serde(default, skip_serializing_if = "is_oneshot")]
        mode: MacroMode,
        #[serde(default, skip_serializing_if = "is_false")]
        ignore_delays: bool,
        /// Pause between repetitions for `HoldToRepeat` / `Toggle`.
        #[serde(
            default = "default_repeat_delay",
            skip_serializing_if = "is_default_repeat"
        )]
        repeat_delay_ms: u32,
    },
    /// A multimedia key.
    Media { key: MediaKey },
}

impl Action {
    pub fn kind_label(&self) -> &'static str {
        match self {
            Action::Default => "Predeterminado",
            Action::Disabled => "Desactivado",
            Action::KeyCombo { .. } => "Combinación de teclas",
            Action::Macro { .. } => "Macro",
            Action::Media { .. } => "Multimedia",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MacroStep {
    KeyDown(KeyString),
    KeyUp(KeyString),
    DelayMs(u32),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacroDef {
    pub name: String,
    #[serde(default)]
    pub steps: Vec<MacroStep>,
}

// ---------------------------------------------------------------------------
// Profiles and modes
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub trigger: Trigger,
    pub action: Action,
}

/// A named modifier mode: active while `hold` is held. Bindings it does not
/// define fall back to the profile's base mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModifierMode {
    pub name: String,
    /// What must be held: a side button (`"XButton2"`), a modifier
    /// (`"Alt"`, `"Ctrl+Shift"`) or a key.
    pub hold: Trigger,
    #[serde(default)]
    pub bindings: Vec<Binding>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    /// Executable name such as `"chrome.exe"`. `None` = the Global profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
    /// Bindings of the base mode.
    #[serde(default)]
    pub bindings: Vec<Binding>,
    #[serde(default)]
    pub modes: Vec<ModifierMode>,
}

impl Profile {
    pub fn global() -> Self {
        Profile {
            name: "Global".into(),
            exe: None,
            bindings: Vec::new(),
            modes: Vec::new(),
        }
    }
    pub fn is_global(&self) -> bool {
        self.exe.is_none()
    }
}

fn default_poll_ms() -> u64 {
    2000
}
fn default_excluded() -> Vec<String> {
    DEFAULT_EXCLUDED_PROCESSES
        .iter()
        .map(|s| s.to_string())
        .collect()
}
fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct General {
    /// Start in the tray without opening the window.
    #[serde(default = "default_true")]
    pub start_hidden: bool,
    /// While any of these runs, both hooks are removed (`UnhookWindowsHookEx`).
    #[serde(default = "default_excluded")]
    pub excluded_processes: Vec<String>,
    /// How often the process list is checked.
    #[serde(default = "default_poll_ms")]
    pub process_poll_ms: u64,
}

impl Default for General {
    fn default() -> Self {
        General {
            start_hidden: true,
            excluded_processes: default_excluded(),
            process_poll_ms: default_poll_ms(),
        }
    }
}

fn default_version() -> u32 {
    CURRENT_VERSION
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub general: General,
    #[serde(default)]
    pub macros: Vec<MacroDef>,
    #[serde(default)]
    pub profiles: Vec<Profile>,
}

impl Default for Config {
    /// A safe starting point: a Global profile that maps the side buttons to
    /// browser back/forward and nothing else.
    fn default() -> Self {
        let combo = |s: &str| ComboString(s.parse().expect("valid built-in combo"));
        let mut global = Profile::global();
        global.bindings = vec![
            Binding {
                trigger: Trigger::Mouse(MouseButton::X1),
                action: Action::KeyCombo {
                    keys: combo("Alt+Left"),
                },
            },
            Binding {
                trigger: Trigger::Mouse(MouseButton::X2),
                action: Action::KeyCombo {
                    keys: combo("Alt+Right"),
                },
            },
        ];
        Config {
            version: CURRENT_VERSION,
            general: General::default(),
            macros: Vec::new(),
            profiles: vec![global],
        }
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Io(String),
    Parse(String),
    Invalid(Vec<String>),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io(e) => write!(f, "no se pudo leer/escribir la configuración: {e}"),
            ConfigError::Parse(e) => write!(f, "config.toml mal formado: {e}"),
            ConfigError::Invalid(errs) => {
                write!(f, "config.toml no es válido:")?;
                for e in errs {
                    write!(f, "\n  • {e}")?;
                }
                Ok(())
            }
        }
    }
}
impl std::error::Error for ConfigError {}

fn is_valid_exe_name(exe: &str) -> bool {
    let e = exe.trim();
    !e.is_empty()
        && e.len() <= 260
        && e.to_ascii_lowercase().ends_with(".exe")
        && !e.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
}

fn check_binding_trigger(t: &Trigger, ctx: &str, errs: &mut Vec<String>) {
    if let Trigger::Key(k) = t {
        match k.key {
            None => errs.push(format!(
                "{ctx}: '{k}' solo tiene modificadores; úsalo como tecla de un modo, no como disparador"
            )),
            Some(key) => {
                if crate::keys::is_modifier_vk(key.0) {
                    errs.push(format!(
                        "{ctx}: no se puede reasignar la tecla modificadora '{key}'"
                    ));
                }
                if *k == Trigger::PANIC || (k.mods.contains(Mods::CTRL.union(Mods::ALT)) && key.0 == vk::DELETE) {
                    errs.push(format!(
                        "{ctx}: '{k}' está reservado (atajo de pánico / del sistema)"
                    ));
                }
            }
        }
    }
}

fn check_action(a: &Action, macros: &HashSet<&str>, ctx: &str, errs: &mut Vec<String>) {
    match a {
        Action::KeyCombo { keys } => {
            if keys.0.key.is_none() && keys.0.mods.is_empty() {
                errs.push(format!("{ctx}: la combinación está vacía"));
            }
        }
        Action::Macro {
            name,
            mode,
            repeat_delay_ms,
            ..
        } => {
            if !macros.contains(name.as_str()) {
                errs.push(format!("{ctx}: la macro '{name}' no existe"));
            }
            if *mode != MacroMode::OneShot && *repeat_delay_ms < MIN_REPEAT_DELAY_MS {
                errs.push(format!(
                    "{ctx}: repeat_delay_ms debe ser al menos {MIN_REPEAT_DELAY_MS} ms"
                ));
            }
            if *repeat_delay_ms > MAX_DELAY_MS {
                errs.push(format!("{ctx}: repeat_delay_ms supera {MAX_DELAY_MS} ms"));
            }
        }
        Action::Default | Action::Disabled | Action::Media { .. } => {}
    }
}

fn check_bindings(bindings: &[Binding], macros: &HashSet<&str>, ctx: &str, errs: &mut Vec<String>) {
    if bindings.len() > MAX_BINDINGS_PER_MODE {
        errs.push(format!(
            "{ctx}: más de {MAX_BINDINGS_PER_MODE} asignaciones"
        ));
    }
    let mut seen = HashSet::new();
    for b in bindings {
        let bctx = format!("{ctx} → {}", b.trigger);
        if !seen.insert(b.trigger) {
            errs.push(format!("{bctx}: disparador repetido"));
        }
        check_binding_trigger(&b.trigger, &bctx, errs);
        check_action(&b.action, macros, &bctx, errs);
    }
}

impl Config {
    /// Returns every problem found, in Spanish, ready to show in the UI.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut errs = Vec::new();

        if self.version > CURRENT_VERSION {
            errs.push(format!(
                "version = {} es más nueva que esta versión de RustMouse ({CURRENT_VERSION})",
                self.version
            ));
        }
        let g = &self.general;
        if !(500..=10_000).contains(&g.process_poll_ms) {
            errs.push("general.process_poll_ms debe estar entre 500 y 10000".into());
        }
        for p in &g.excluded_processes {
            if !is_valid_exe_name(p) {
                errs.push(format!("exclusión '{p}' no es un nombre de .exe válido"));
            }
        }

        // Macros
        let mut macro_names = HashSet::new();
        for m in &self.macros {
            let ctx = format!("macro '{}'", m.name);
            if m.name.trim().is_empty() {
                errs.push("hay una macro sin nombre".into());
            }
            if !macro_names.insert(m.name.as_str()) {
                errs.push(format!("{ctx}: nombre repetido"));
            }
            if m.steps.is_empty() {
                errs.push(format!("{ctx}: no tiene pasos"));
            }
            if m.steps.len() > MAX_MACRO_STEPS {
                errs.push(format!("{ctx}: más de {MAX_MACRO_STEPS} pasos"));
            }
            for s in &m.steps {
                if let MacroStep::DelayMs(d) = s {
                    if *d > MAX_DELAY_MS {
                        errs.push(format!("{ctx}: una pausa supera {MAX_DELAY_MS} ms"));
                    }
                }
            }
        }

        // Profiles
        let globals = self.profiles.iter().filter(|p| p.is_global()).count();
        if globals != 1 {
            errs.push(format!(
                "debe haber exactamente un perfil Global (sin 'exe'); hay {globals}"
            ));
        }
        if self.profiles.len() > MAX_PROFILES {
            errs.push(format!("más de {MAX_PROFILES} perfiles"));
        }
        let mut exes = HashSet::new();
        for p in &self.profiles {
            let ctx = format!("perfil '{}'", p.name);
            if p.name.trim().is_empty() {
                errs.push("hay un perfil sin nombre".into());
            }
            if let Some(exe) = &p.exe {
                if !is_valid_exe_name(exe) {
                    errs.push(format!("{ctx}: '{exe}' no es un nombre de .exe válido"));
                }
                if !exes.insert(exe.trim().to_ascii_lowercase()) {
                    errs.push(format!("{ctx}: ya hay otro perfil para '{exe}'"));
                }
            }
            check_bindings(
                &p.bindings,
                &macro_names,
                &format!("{ctx} (modo base)"),
                &mut errs,
            );

            if p.modes.len() > MAX_MODES_PER_PROFILE {
                errs.push(format!("{ctx}: más de {MAX_MODES_PER_PROFILE} modos"));
            }
            let mut holds = HashSet::new();
            let mut mode_names = HashSet::new();
            for m in &p.modes {
                let mctx = format!("{ctx} → modo '{}'", m.name);
                if m.name.trim().is_empty() {
                    errs.push(format!("{ctx}: hay un modo sin nombre"));
                }
                if !mode_names.insert(m.name.trim().to_lowercase()) {
                    errs.push(format!("{mctx}: nombre repetido"));
                }
                if !holds.insert(m.hold) {
                    errs.push(format!("{mctx}: otro modo ya usa '{}'", m.hold));
                }
                match m.hold {
                    Trigger::Wheel(_) => {
                        errs.push(format!("{mctx}: la rueda no se puede mantener pulsada"))
                    }
                    Trigger::Key(k) if k == Trigger::PANIC => {
                        errs.push(format!("{mctx}: '{k}' está reservado"))
                    }
                    Trigger::Key(KeyCombo { mods, key: None }) if mods.is_empty() => {
                        errs.push(format!("{mctx}: falta la tecla a mantener"))
                    }
                    _ => {}
                }
                if p.bindings.iter().any(|b| b.trigger == m.hold) {
                    errs.push(format!(
                        "{mctx}: '{}' es la tecla del modo y a la vez tiene una asignación en el modo base",
                        m.hold
                    ));
                }
                if m.bindings.iter().any(|b| b.trigger == m.hold) {
                    errs.push(format!(
                        "{mctx}: no puede asignarse a sí mismo '{}'",
                        m.hold
                    ));
                }
                check_bindings(&m.bindings, &macro_names, &mctx, &mut errs);
            }
        }

        if errs.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Invalid(errs))
        }
    }

    /// Parse and validate.
    pub fn from_toml_str(s: &str) -> Result<Config, ConfigError> {
        let cfg: Config = toml::from_str(s).map_err(|e| ConfigError::Parse(e.to_string()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn to_toml_string(&self) -> String {
        let body = toml::to_string_pretty(self).expect("config always serializes");
        format!(
            "# RustMouse configuration. Edits are picked up automatically.\n\
             # Docs: https://github.com/JuanBastoD/rustmouse#configuración\n\n{body}"
        )
    }

    pub fn global_profile_index(&self) -> Option<usize> {
        self.profiles.iter().position(Profile::is_global)
    }

    pub fn find_macro(&self, name: &str) -> Option<&MacroDef> {
        self.macros.iter().find(|m| m.name == name)
    }
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// Portable mode if `config.toml` sits next to the executable, otherwise
/// `%APPDATA%\RustMouse\config.toml` (or `$XDG_CONFIG_HOME` / `~/.config`
/// on non-Windows hosts, used only for development).
pub fn default_config_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let portable = dir.join(CONFIG_FILE_NAME);
            if portable.is_file() {
                return portable;
            }
        }
    }
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("RustMouse").join(CONFIG_FILE_NAME)
}

pub fn load(path: &Path) -> Result<Config, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|e| ConfigError::Io(e.to_string()))?;
    Config::from_toml_str(&text)
}

/// Result of startup loading.
pub struct Loaded {
    pub config: Config,
    /// `true` if the file did not exist and defaults were written.
    pub created: bool,
    /// Set when the file exists but is invalid: defaults are used in memory
    /// and the broken file is left untouched for the user to fix.
    pub error: Option<ConfigError>,
}

pub fn load_or_create(path: &Path) -> Loaded {
    if !path.exists() {
        let config = Config::default();
        let error = save_atomic(path, &config).err();
        return Loaded {
            config,
            created: true,
            error,
        };
    }
    match load(path) {
        Ok(config) => Loaded {
            config,
            created: false,
            error: None,
        },
        Err(e) => Loaded {
            config: Config::default(),
            created: false,
            error: Some(e),
        },
    }
}

/// Validates, then writes to a temporary file and renames it over the
/// target so a crash can never leave a half-written config.
pub fn save_atomic(path: &Path, cfg: &Config) -> Result<(), ConfigError> {
    cfg.validate()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| ConfigError::Io(e.to_string()))?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, cfg.to_toml_string()).map_err(|e| ConfigError::Io(e.to_string()))?;
    std::fs::rename(&tmp, path).map_err(|e| ConfigError::Io(e.to_string()))
}

/// Cheap file-change detector used for hot reload: compares modification
/// time and length. Polling once a second avoids pulling in a file-watcher
/// crate and costs nothing measurable.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FileStamp(Option<(SystemTime, u64)>);

impl FileStamp {
    pub fn read(path: &Path) -> FileStamp {
        FileStamp(
            std::fs::metadata(path)
                .ok()
                .and_then(|m| Some((m.modified().ok()?, m.len()))),
        )
    }
}

pub const WATCH_INTERVAL: Duration = Duration::from_millis(1000);

/// What the watcher found when the file changed.
#[derive(Debug, Clone)]
pub enum ReloadEvent {
    Reloaded(Config),
    Rejected(ConfigError),
}

/// Spawns a thread that polls `path` and calls `on_change` with the new,
/// validated config (or the reason it was rejected). Stops when `stop`
/// receives a message or is dropped.
pub fn spawn_watcher<F>(
    path: PathBuf,
    stop: crossbeam_channel::Receiver<()>,
    mut on_change: F,
) -> std::thread::JoinHandle<()>
where
    F: FnMut(ReloadEvent) + Send + 'static,
{
    std::thread::Builder::new()
        .name("rustmouse-config-watch".into())
        .spawn(move || {
            let mut last = FileStamp::read(&path);
            loop {
                match stop.recv_timeout(WATCH_INTERVAL) {
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                    _ => return,
                }
                let now = FileStamp::read(&path);
                if now == last || now.0.is_none() {
                    continue;
                }
                last = now;
                match load(&path) {
                    Ok(cfg) => on_change(ReloadEvent::Reloaded(cfg)),
                    // A rename-in-progress can briefly fail; try again next tick.
                    Err(ConfigError::Io(_)) => last = FileStamp::default(),
                    Err(e) => on_change(ReloadEvent::Rejected(e)),
                }
            }
        })
        .expect("spawn config watcher")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_valid_and_roundtrips() {
        let cfg = Config::default();
        cfg.validate().unwrap();
        let text = cfg.to_toml_string();
        let back = Config::from_toml_str(&text).unwrap();
        assert_eq!(cfg, back);
    }

    #[test]
    fn empty_file_needs_global_profile() {
        let err = Config::from_toml_str("").unwrap_err();
        assert!(matches!(err, ConfigError::Invalid(_)), "{err}");
    }

    const FULL: &str = r#"
version = 1

[general]
start_hidden = false
excluded_processes = ["cs2.exe", "vgc.exe"]
process_poll_ms = 2000

[[macros]]
name = "Saludo"
steps = [
  { KeyDown = "Shift" }, { KeyDown = "H" }, { KeyUp = "H" }, { KeyUp = "Shift" },
  { DelayMs = 40 },
  { KeyDown = "I" }, { KeyUp = "I" },
]

[[profiles]]
name = "Global"
bindings = [
  { trigger = "XButton1", action = { type = "KeyCombo", keys = "Alt+Left" } },
  { trigger = "MButton", action = { type = "Media", key = "PlayPause" } },
  { trigger = "Ctrl+F13", action = { type = "Macro", name = "Saludo" } },
  { trigger = "F14", action = { type = "Disabled" } },
]

[[profiles.modes]]
name = "Modo Navegación"
hold = "XButton2"
bindings = [
  { trigger = "WheelUp", action = { type = "KeyCombo", keys = "Ctrl+Shift+Tab" } },
  { trigger = "WheelDown", action = { type = "KeyCombo", keys = "Ctrl+Tab" } },
]

[[profiles]]
name = "Chrome"
exe = "chrome.exe"
bindings = [
  { trigger = "WheelLeft", action = { type = "Macro", name = "Saludo", mode = "Toggle", repeat_delay_ms = 250 } },
]

[[profiles.modes]]
name = "Con Alt"
hold = "Alt"
bindings = [
  { trigger = "WheelUp", action = { type = "Media", key = "VolumeUp" } },
]
"#;

    #[test]
    fn full_example_parses() {
        let cfg = Config::from_toml_str(FULL).unwrap();
        assert_eq!(cfg.profiles.len(), 2);
        assert_eq!(
            cfg.profiles[0].modes[0].hold,
            Trigger::Mouse(MouseButton::X2)
        );
        assert_eq!(
            cfg.profiles[1].modes[0].hold,
            Trigger::Key(KeyCombo {
                mods: Mods::ALT,
                key: None
            })
        );
        assert_eq!(cfg.macros[0].steps.len(), 7);
        let again = Config::from_toml_str(&cfg.to_toml_string()).unwrap();
        assert_eq!(cfg, again);
    }

    #[test]
    fn documented_example_is_valid() {
        let cfg = Config::from_toml_str(include_str!("../docs/config.example.toml")).unwrap();
        assert_eq!(cfg.profiles.len(), 3);
        crate::hook::Ruleset::compile(&cfg);
    }

    fn errors_of(s: &str) -> Vec<String> {
        match Config::from_toml_str(s) {
            Err(ConfigError::Invalid(e)) => e,
            other => panic!("expected invalid, got {other:?}"),
        }
    }

    #[test]
    fn left_and_right_buttons_are_rejected() {
        let s = r#"
[[profiles]]
name = "Global"
bindings = [ { trigger = "LButton", action = { type = "Disabled" } } ]
"#;
        let e = Config::from_toml_str(s).unwrap_err();
        assert!(matches!(e, ConfigError::Parse(_)), "{e}");
        assert!(e.to_string().contains("izquierdo"), "{e}");
    }

    #[test]
    fn panic_hotkey_and_modifiers_are_reserved() {
        let e = errors_of(
            r#"
[[profiles]]
name = "Global"
bindings = [
  { trigger = "Ctrl+Alt+Esc", action = { type = "Disabled" } },
  { trigger = "LCtrl", action = { type = "Disabled" } },
  { trigger = "Ctrl+Shift", action = { type = "Disabled" } },
  { trigger = "Ctrl+Alt+Delete", action = { type = "Disabled" } },
]
"#,
        );
        assert_eq!(e.len(), 4, "{e:?}");
    }

    #[test]
    fn detects_logical_errors() {
        let e = errors_of(
            r#"
[general]
excluded_processes = ["C:\\games\\x.exe"]
process_poll_ms = 10

[[macros]]
name = "Vacía"
steps = []

[[profiles]]
name = "Global"
bindings = [
  { trigger = "XButton2", action = { type = "Macro", name = "NoExiste" } },
  { trigger = "XButton2", action = { type = "Default" } },
]
[[profiles.modes]]
name = "M"
hold = "XButton2"
[[profiles.modes]]
name = "Rueda"
hold = "WheelUp"

[[profiles]]
name = "A"
exe = "a.exe"
[[profiles]]
name = "B"
exe = "A.EXE"
bindings = [ { trigger = "F13", action = { type = "Macro", name = "Vacía", mode = "HoldToRepeat", repeat_delay_ms = 1 } } ]
"#,
        );
        let joined = e.join("\n");
        for needle in [
            "process_poll_ms",
            "no es un nombre de .exe",
            "no tiene pasos",
            "no existe",
            "repetido",
            "modo base",
            "rueda",
            "ya hay otro perfil",
            "repeat_delay_ms",
        ] {
            assert!(joined.contains(needle), "missing '{needle}' in:\n{joined}");
        }
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let e = Config::from_toml_str("[general]\nfoo = 1\n").unwrap_err();
        assert!(matches!(e, ConfigError::Parse(_)));
    }

    #[test]
    fn atomic_save_and_watch() {
        let dir = std::env::temp_dir().join(format!("rustmouse-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        let _ = std::fs::remove_dir_all(&dir);

        let loaded = load_or_create(&path);
        assert!(loaded.created && loaded.error.is_none());
        assert!(path.exists());

        let (tx, rx) = crossbeam_channel::unbounded();
        let (stop_tx, stop_rx) = crossbeam_channel::unbounded();
        let handle = spawn_watcher(path.clone(), stop_rx, move |ev| {
            let _ = tx.send(ev);
        });

        // A broken edit is rejected…
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(&path, "[[profiles]]\nname = 'Global'\nbindings = 5\n").unwrap();
        let ev = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(ev, ReloadEvent::Rejected(_)));

        // …and a good one is applied.
        let mut cfg = Config::default();
        cfg.general.start_hidden = false;
        std::thread::sleep(Duration::from_millis(50));
        save_atomic(&path, &cfg).unwrap();
        let ev = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        match ev {
            ReloadEvent::Reloaded(c) => assert!(!c.general.start_hidden),
            other => panic!("{other:?}"),
        }

        drop(stop_tx);
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
