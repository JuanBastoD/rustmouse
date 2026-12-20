# Política de seguridad

## Versiones con soporte

Solo la última versión publicada recibe correcciones de seguridad.

## Cómo reportar una vulnerabilidad

**No abras un *issue* público.** Usa el reporte privado de GitHub:

1. Ve a la pestaña **Security** del repositorio.
2. Pulsa **Report a vulnerability** y describe el problema: versión, pasos para reproducirlo, impacto y, si puedes, una propuesta de corrección.

Intentaremos responder en un plazo de 7 días y publicar la corrección y un aviso cuando esté lista. Si quieres aparecer en los créditos del aviso, dínoslo.

Ejemplos de lo que nos interesa:

* formas de que RustMouse inyecte entrada sin la marca `RUSTMOUSE_MAGIC` y provoque bucles;
* configuraciones que consigan bloquear el botón izquierdo/derecho o el atajo `Ctrl+Alt+Esc`;
* fallos que dejen teclas pulsadas o los hooks instalados con un juego excluido abierto;
* cualquier forma de que RustMouse registre, guarde o envíe lo que escribe el usuario.

## Falsos positivos de antivirus

RustMouse usa `SetWindowsHookExW` con `WH_KEYBOARD_LL`/`WH_MOUSE_LL` y `SendInput`. Son APIs legítimas de Windows, pero también las usan los keyloggers, así que algunos antivirus pueden marcar el ejecutable por heurística.

Lo que hace RustMouse con esas APIs:

* compara cada evento con tus reglas **en memoria** y lo deja pasar, lo bloquea o lo reasigna;
* **no** guarda ni envía lo que escribes; solo el grabador de macros, cuando tú lo activas, convierte tus teclas en pasos de una macro en tu `config.toml`;
* **no** abre conexiones de red, **no** inyecta DLLs y **no** lee ni escribe memoria de otros procesos.

Si tu antivirus lo bloquea:

1. Comprueba que el binario es oficial: descárgalo solo de los *Releases* de este repositorio o del artefacto del CI, o compílalo tú mismo con `cargo build --release`.
2. Repórtalo como falso positivo a tu antivirus. Para Microsoft Defender: <https://www.microsoft.com/en-us/wdsi/filesubmission>.
3. Si crees que un aviso puede ser real (un binario que no se comporta como se describe aquí), repórtalo por el canal privado de arriba.

También puedes abrir un *issue* normal con la etiqueta `antivirus` indicando el antivirus, la versión y el nombre de la detección, para que otros usuarios lo encuentren.
