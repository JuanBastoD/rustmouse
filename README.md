# RustMouse

**Reasignador ligero de ratón y teclado para Windows**, escrito en Rust. Pensado como reemplazo de X-Mouse Button Control y de los gestores de macros de los fabricantes: perfiles por aplicación, modos modificadores con nombre, macros de teclado y una interfaz oscura y limpia hecha con `egui`. En segundo plano solo quedan el motor y el icono de la bandeja.

> *English:* RustMouse is a lightweight mouse & keyboard remapper for Windows (per-app profiles, named modifier modes, keyboard macros, dark egui UI) that completely removes its hooks while anti-cheat games are running. Dual-licensed MIT OR Apache-2.0.

[![CI](https://github.com/JuanBastoD/rustmouse/actions/workflows/ci.yml/badge.svg)](https://github.com/JuanBastoD/rustmouse/actions/workflows/ci.yml)
![Plataforma](https://img.shields.io/badge/plataforma-Windows%2010%2F11%20x64-blue)
![Licencia](https://img.shields.io/badge/licencia-MIT%20OR%20Apache--2.0-green)

---

## ⚠️ Advertencia sobre juegos con anti-cheat

RustMouse usa hooks globales de Windows (`WH_MOUSE_LL` y `WH_KEYBOARD_LL`) e inyecta entrada con `SendInput`. Los sistemas anti-cheat (Riot Vanguard, VAC, EAC, BattlEye…) pueden considerar sospechoso cualquier software que haga eso.

Por eso RustMouse incluye **Auto-Unhook**: cada 2 segundos revisa los procesos y, si está abierto alguno de la lista de exclusiones, **desinstala por completo** ambos hooks con `UnhookWindowsHookEx` (no se limita a ignorar eventos). Al cerrar el juego los vuelve a instalar. También puedes pausarlo todo al instante con **`Ctrl+Alt+Esc`**.

Aun así:

* **No hay garantías.** RustMouse no está afiliado a Riot, Valve ni a ningún desarrollador, y no puede asegurar que un anti-cheat no lo marque. Úsalo bajo tu responsabilidad.
* **No uses macros ni reasignaciones en partidas competitivas**: suele estar prohibido por los términos de servicio aunque el anti-cheat no lo detecte.
* **Añade tu juego a la lista** si no está (pestaña *Exclusiones de juegos*). La lista por defecto es: `VALORANT-Win64-Shipping.exe`, `League of Legends.exe`, `LeagueClient.exe`, `cs2.exe`, `vgc.exe`.
* RustMouse **no inyecta DLLs, no lee ni escribe memoria de otros procesos y no se engancha a ningún juego**. Mientras está suspendido solo quedan un sondeo de procesos y el atajo `Ctrl+Alt+Esc` (registrado con `RegisterHotKey`, que no es un hook).

## Características

* **Perfiles intuitivos:** perfiles **generales** para todas las aplicaciones (de fábrica, *Normal*, que no cambia nada, y *Trabajo*, con copiar, pegar y Alt+Tab en el ratón), de los que uno está activo, y perfiles por `.exe`. Se cambia de uno a otro desde la bandeja o la ventana. Con **Capturar ventana** haces clic en cualquier ventana y se crea su perfil. Los perfiles de aplicación heredan del general activo lo que no definan.
* **Modos modificadores con nombre** (en vez de las confusas "capas" de XMBC): por ejemplo, *Modo Navegación* mientras mantienes `XBUTTON2` o `Alt`. Si pulsas el botón del modo sin usarlo, hace su clic normal.
* **Disparadores:** `MBUTTON`, `XBUTTON1`, `XBUTTON2`, rueda vertical y horizontal (compatible con ruedas de alta resolución), y teclas o combinaciones de teclado, incluidas `F13`–`F24`.
* **Acciones:** `Default`, `Disabled`, `KeyCombo` (p. ej. `Ctrl+Shift+T`), `Macro` (`OneShot`, `HoldToRepeat`, `Toggle`), `Media` (reproducir/pausar, pistas, volumen), clics de ratón (izquierdo, derecho, central, botones 4 y 5), doble clic, rueda, mantener un botón pulsado (también fijo), velocidad del cursor y acciones distintas según el tiempo de pulsación.
* **Identificar botones:** con la ventana de configuración abierta, pulsa un botón y se ilumina su fila. Mientras esa ventana está en primer plano, las asignaciones no se ejecutan.
* **Grabador de macros** (`KeyDown`, `KeyUp`, `DelayMs`) con editor visual y opción para ignorar las pausas.
* **Bandeja del sistema:** *Abrir configuración*, *Perfil*, *Pausar / Reanudar hooks* y *Salir*. El icono cambia de color según el estado: naranja = Activo, gris = Pausado, azul = Suspendido por juego.
* **Ligero:** al cerrar la ventana se destruye el contexto gráfico de `eframe` y se recorta la memoria de trabajo; en segundo plano solo quedan el motor de hooks y la bandeja (objetivo: < 10 MB de RAM).
* **Seguro por diseño:**
  * los botones izquierdo y derecho **nunca** se pueden reasignar, así que nunca te quedas sin ratón;
  * `Ctrl+Alt+Esc` y las teclas modificadoras solas no se pueden reasignar;
  * un `config.toml` con errores no se aplica: sigue la última configuración válida y la interfaz te dice qué está mal;
  * las macros repetitivas tienen una pausa mínima y siempre sueltan las teclas que pulsaron;
  * todo lo que RustMouse inyecta lleva la marca `0x524D4F55` en `dwExtraInfo` y sus propios hooks lo ignoran, así que no hay bucles.

## Capturas

> Próximamente. Sustituye estos marcadores por capturas reales (PNG) en `docs/screenshots/`.

| Asignaciones | Macros | Exclusiones |
|---|---|---|
| ![Asignaciones](docs/screenshots/asignaciones.svg) | ![Macros](docs/screenshots/macros.svg) | ![Exclusiones](docs/screenshots/exclusiones.svg) |

## Instalación

### Binario

Descarga `rustmouse.exe` desde la página de *Releases* (o el artefacto `rustmouse-windows-x86_64` del último CI) y ejecútalo. No necesita instalación. La primera vez abre la ventana; después arranca en la bandeja.

Para que se inicie con Windows, crea un acceso directo a `rustmouse.exe` en `shell:startup` (Win+R → `shell:startup`).

### Compilar desde el código (Windows)

1. Instala las **Build Tools de Visual Studio** con la carga de trabajo *Desarrollo para el escritorio con C++* (aporta el enlazador MSVC y el SDK de Windows).
2. Instala Rust con [rustup](https://rustup.rs) (toolchain `stable-x86_64-pc-windows-msvc`, Rust 1.95 o superior).
3. Compila:

```powershell
git clone https://github.com/JuanBastoD/rustmouse.git
cd rustmouse
cargo build --release
.\target\release\rustmouse.exe
```

Opciones de línea de comandos:

| Opción | Qué hace |
|---|---|
| `--show` | Abre la ventana al arrancar aunque `start_hidden = true`. |
| `--config <ruta>` | Usa otro archivo de configuración. |

## Configuración (`config.toml`)

RustMouse busca la configuración en este orden:

1. `config.toml` junto a `rustmouse.exe` (modo portable), si existe;
2. `%APPDATA%\RustMouse\config.toml` (se crea con valores por defecto la primera vez).

Todo se puede editar desde la interfaz, pero el archivo también se puede editar a mano: **los cambios se recargan solos** en un segundo. Si el archivo tiene un error, se ignora, se mantiene la configuración anterior y la ventana muestra qué falla.

Ejemplo corto (hay uno completo y comentado en [`docs/config.example.toml`](docs/config.example.toml)):

```toml
version = 1

[general]
start_hidden = true
excluded_processes = ["VALORANT-Win64-Shipping.exe", "League of Legends.exe", "LeagueClient.exe", "cs2.exe", "vgc.exe"]
process_poll_ms = 2000

[[macros]]
name = "Hola"
steps = [ { KeyDown = "H" }, { KeyUp = "H" }, { DelayMs = 30 }, { KeyDown = "I" }, { KeyUp = "I" } ]

[[profiles]]
name = "Global"
bindings = [
  { trigger = "XButton1", action = { type = "KeyCombo", keys = "Alt+Left" } },
  { trigger = "F13",      action = { type = "Macro", name = "Hola" } },
]

[[profiles.modes]]
name = "Modo Navegación"
hold = "XButton2"
bindings = [
  { trigger = "WheelUp",   action = { type = "KeyCombo", keys = "Ctrl+Shift+Tab" } },
  { trigger = "WheelDown", action = { type = "KeyCombo", keys = "Ctrl+Tab" } },
]

[[profiles]]
name = "Chrome"
exe = "chrome.exe"
bindings = [ { trigger = "MButton", action = { type = "Media", key = "PlayPause" } } ]
```

### Referencia

**Perfiles** (`[[profiles]]`): `name`, `exe` (sin `exe` = perfil general; debe haber al menos uno, y `general.active_profile` dice cuál se usa; si falta, el primero), `bindings` (modo base) y `[[profiles.modes]]`.

**Modos** (`[[profiles.modes]]`): `name`, `hold` (lo que hay que mantener: `"XButton1"`, `"XButton2"`, `"MButton"`, `"Alt"`, `"Ctrl+Shift"`, `"F13"`…) y `bindings`. Lo que un modo no define se hereda del modo base.

**Disparadores** (`trigger`):

| Valor | Significado |
|---|---|
| `MButton`, `XButton1`, `XButton2` | Botón central y laterales |
| `WheelUp`, `WheelDown`, `WheelLeft`, `WheelRight` | Rueda (cada muesca) |
| `F13`, `Ctrl+F14`, `Alt+Shift+K`… | Tecla con modificadores exactos |

No se aceptan `LButton`/`RButton`, `Ctrl+Alt+Esc`, `Ctrl+Alt+Delete` ni modificadoras solas.

**Acciones** (`action`):

| `type` | Campos | Ejemplo |
|---|---|---|
| `Default` | — | deja pasar la entrada original |
| `Disabled` | — | bloquea la entrada |
| `KeyCombo` | `keys`, `send` (`During`·`OnPress`·`OnRelease`·`PressAndRelease`·`Repeat`·`StickyRepeat`·`StickyHold`), `repeat_delay_ms` (≥ 10) | `{ type = "KeyCombo", keys = "Ctrl+Shift+T" }` |
| `Macro` | `name`, `mode` (`OneShot`·`HoldToRepeat`·`Toggle`), `ignore_delays`, `repeat_delay_ms` (≥ 10) | `{ type = "Macro", name = "Hola", mode = "Toggle" }` |
| `Media` | `key`: `PlayPause`, `Next`, `Previous`, `Stop`, `VolumeUp`, `VolumeDown`, `Mute` | `{ type = "Media", key = "Mute" }` |
| `Click` | `button`: `Left`, `Right`, `Middle`, `X1` (botón 4), `X2` (botón 5) | `{ type = "Click", button = "Right" }` |
| `DoubleClick` | `button`: igual que `Click` | `{ type = "DoubleClick", button = "Left" }` |
| `Wheel` | `dir`: `Up`, `Down`, `Left`, `Right` (una muesca por pulsación) | `{ type = "Wheel", dir = "Down" }` |
| `HoldButton` | `button`: igual que `Click`; el botón queda pulsado mientras mantienes el disparador, o hasta volver a pulsarlo con `sticky = true` | `{ type = "HoldButton", button = "Left" }` |
| `CursorSpeed` | `speed` (1–20), `sticky`; cambia la velocidad del cursor mientras mantienes el disparador | `{ type = "CursorSpeed", speed = 3 }` |
| `CycleCursorSpeed` | —; cada pulsación pasa a la siguiente velocidad y al final vuelve a la tuya | `{ type = "CycleCursorSpeed" }` |
| `Timed` | `click` (pulsación corta; `Default` = la función normal del botón) y `steps` (de 1 a 3, cada uno con `after_ms` y `action`) | `{ type = "Timed", click = { type = "Default" }, steps = [ { after_ms = 500, action = { type = "KeyCombo", keys = "Ctrl+C" } } ] }` |

**Nombres de teclas:** `A`–`Z`, `0`–`9`, `F1`–`F24`, `Esc`, `Enter`, `Tab`, `Space`, `Backspace`, `Delete`, `Insert`, `Home`, `End`, `PageUp`, `PageDown`, `Left`, `Right`, `Up`, `Down`, `PrintScreen`, `Pause`, `CapsLock`, `NumLock`, `ScrollLock`, `Num0`–`Num9`, `NumAdd`, `NumSubtract`, `NumMultiply`, `NumDivide`, `NumDecimal`, `Apps`, `Minus`, `Equals`, `Comma`, `Period`, `Slash`, `Semicolon`, `Quote`, `Backtick`, `LBracket`, `RBracket`, `Backslash`, `LShift`/`RShift`, `LCtrl`/`RCtrl`, `LAlt`/`RAlt`, `Win`/`RWin`, teclas de navegador y multimedia, o cualquier código virtual en hexadecimal (`0x7C`). Modificadores en combinaciones: `Ctrl`, `Shift`, `Alt`, `Win`.

## Arquitectura

| Archivo | Responsabilidad |
|---|---|
| `src/hook.rs` | Hilo Win32 dedicado con `WH_MOUSE_LL`/`WH_KEYBOARD_LL`, caché de ventana activa, `Ctrl+Alt+Esc`, motor de reglas (puro y testeado). |
| `src/actions.rs` | Hilo trabajador: único que llama a `SendInput`. Combos, macros con pausas, repetición y toggle (lógica pura testeada). |
| `src/process_monitor.rs` | Auto-Unhook: `CreateToolhelp32Snapshot` cada 2 s y máquina de estados Activo / Pausado / Suspendido. |
| `src/config.rs` | Esquema `serde` + `toml`, validación, guardado atómico y recarga en caliente. |
| `src/macro_recorder.rs` | Convierte eventos de teclado grabados en pasos de macro. |
| `src/keys.rs` | Nombres de teclas, modificadores y combinaciones. |
| `src/gui.rs`, `src/theme.rs` | Ventana `eframe`/`egui` y tema oscuro. |
| `src/tray.rs` | Icono y menú de la bandeja (`tray-icon`). |
| `src/main.rs` | Arranque, instancia única, hilos y ciclo de vida de la ventana. |

Los callbacks de los hooks no hacen E/S, no duermen, no llaman a `SendInput` y no reservan memoria: solo evalúan reglas ya cargadas y envían un mensaje al hilo trabajador.

La interfaz no incluye las fuentes de `egui` (sus licencias OFL/UFL no están en nuestra lista permitida); usa la fuente del sistema (Segoe UI) de `%WINDIR%\Fonts`.

## Desarrollo

```powershell
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
cargo deny check   # cargo install cargo-deny
```

La lógica pura (configuración, reglas, acciones, grabador) también se prueba en Linux/macOS con `cargo test`; el código Win32 y la interfaz solo se compilan en Windows. Lee [CONTRIBUTING.md](CONTRIBUTING.md) antes de abrir un PR.

## Seguridad y antivirus

Los hooks globales de teclado son la misma técnica que usan los keyloggers, así que algunos antivirus pueden marcar RustMouse como falso positivo. RustMouse no guarda ni envía nada de lo que escribes: solo compara cada tecla con tus reglas en memoria. Para reportar vulnerabilidades o falsos positivos, mira [SECURITY.md](SECURITY.md).

## Licencia

RustMouse tiene licencia dual, a tu elección:

* Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) o <https://www.apache.org/licenses/LICENSE-2.0>)
* MIT license ([LICENSE-MIT](LICENSE-MIT) o <https://opensource.org/licenses/MIT>)

### Contribuciones

Salvo que indiques explícitamente lo contrario, cualquier contribución que envíes intencionadamente para su inclusión en este proyecto, tal como se define en la licencia Apache-2.0, quedará bajo la licencia dual anterior, sin términos ni condiciones adicionales.
