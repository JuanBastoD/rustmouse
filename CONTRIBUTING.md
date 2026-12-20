# Contribuir a RustMouse

¡Gracias por tu interés! Este documento resume cómo trabajar en el proyecto y las reglas de ingeniería que todo PR debe respetar.

## Antes de empezar

* Para cambios grandes (nuevas acciones, cambios de formato de `config.toml`, nuevas dependencias) abre primero un *issue* para hablarlo.
* Los errores de seguridad **no** van en *issues* públicos: mira [SECURITY.md](SECURITY.md).

## Entorno

* Windows 10/11 x64 con las Build Tools de Visual Studio (C++) y Rust estable (`x86_64-pc-windows-msvc`, 1.95+).
* En Linux/macOS puedes trabajar en la lógica pura y ejecutar `cargo test`; el código Win32 y la interfaz solo compilan en Windows (`cargo check --target x86_64-pc-windows-msvc` funciona desde cualquier sistema con `rustup target add x86_64-pc-windows-msvc`).

Antes de enviar un PR, todo esto debe pasar (el CI lo comprueba en `windows-latest`):

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo deny check
```

## Reglas de ingeniería

### Hooks Win32 seguros (`hook.rs`)

* Los callbacks de `WH_MOUSE_LL` y `WH_KEYBOARD_LL` **nunca** hacen E/S, `sleep`, `SendInput` ni asignaciones pesadas. Solo evalúan reglas en memoria y envían un `WorkerCmd` por el canal acotado al hilo trabajador.
* Toda entrada inyectada lleva `RUSTMOUSE_MAGIC` (`0x524D_4F55`) en `dwExtraInfo` y se ignora de inmediato al volver a entrar por los hooks.
* La ventana en primer plano se cachea; el nombre del `.exe` solo se consulta cuando cambia el `HWND`.
* Si el canal al trabajador está lleno, la entrada **se deja pasar**: nunca se traga algo que no se puede atender.

### Auto-unhook para anti-cheat (`process_monitor.rs`)

* Al detectar un proceso excluido se llama a `UnhookWindowsHookEx` en ambos hooks. Ignorar eventos dentro del callback **no** es suficiente.
* Al salir del juego, los hooks se reinstalan y la bandeja muestra el estado (Activo / Pausado / Suspendido por juego).
* `Ctrl+Alt+Esc` debe seguir funcionando para pausar y reanudar.

### Ciclo de vida de la interfaz (`gui.rs`, `main.rs`)

* El motor vive en su propio hilo. Al cerrar la ventana, `eframe::run_native` (con `run_and_return`) libera el contexto gráfico y `main.rs` recorta la memoria de trabajo; en segundo plano solo quedan el motor y la bandeja.

### Configuración (`config.rs`)

* Un archivo inválido nunca se aplica. Toda regla nueva de validación va con su prueba.
* Nunca se puede reasignar `LButton`/`RButton`, el atajo de pánico ni una modificadora sola.

### Pruebas

* La lógica (reglas, acciones, macros, grabador, validación) se mantiene libre de Win32 para poder probarla en cualquier sistema. Si añades lógica, añade pruebas.

## Dependencias y licencias

* RustMouse es `MIT OR Apache-2.0`. Solo se aceptan dependencias con licencias permisivas: `MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `Unicode-3.0` (ver `deny.toml`).
* **Prohibido** añadir dependencias `GPL`, `LGPL` o `AGPL` sin una decisión explícita de los mantenedores.
* Las dependencias que solo usa Windows van en `[target.'cfg(windows)'.dependencies]`.
* No se incluyen fuentes ni recursos con licencias fuera de la lista (por eso `egui` se compila sin `default_fonts`).

## Estilo de commits y PRs

* Commits pequeños y con mensaje claro (`hook: ignorar eventos inyectados por terceros`).
* Explica en el PR qué cambia para el usuario y cómo lo probaste en Windows real (los hooks no se pueden probar en el CI).

## Licencia de las contribuciones

Salvo que indiques explícitamente lo contrario, cualquier contribución que envíes intencionadamente para su inclusión en RustMouse, tal como se define en la licencia Apache-2.0, quedará bajo la licencia dual `MIT OR Apache-2.0`, sin términos ni condiciones adicionales.
