# InputLink

Compartí el teclado y el mouse de una máquina (**cliente**) con otras
(**hosts**) por la red local, con la menor latencia posible y pensado para
**gaming**. Solo viaja entrada: no hay video, audio ni portapapeles.

* Linux (X11 y Wayland), Windows 10/11 y macOS 11+. El mismo binario hace de
  cliente y de host.
* Movimiento **relativo y crudo** (sin aceleración, sensibilidad lineal
  0,1–10 con residuo sub-píxel), rueda de alta resolución, botones 1–5 y
  scancodes físicos.
* **Joystick remoto**: si el cliente tiene un mando (Xbox, PlayStation, Switch
  u otro compatible), el host lo ve como un **mando de Xbox 360** mientras lo
  controlás. Ver [Joystick](#joystick).
* UDP propio: el movimiento no se retransmite (siempre gana el dato más nuevo),
  y teclas y botones van por un canal confiable y ordenado. Heartbeat: si se
  corta, el host suelta todo en menos de 350 ms.
* Cifrado y autenticación **Noise** (`XXpsk0_25519_ChaChaPoly_BLAKE2s`) con
  emparejamiento por código. El overhead medido es de ~0,2 µs por paquete.
* p50 extremo a extremo en loopback: **~6 µs** en modo busy-poll y ~150 µs en
  modo normal (ver [Rendimiento](#rendimiento)).

Diseño completo, formatos de paquete byte a byte y trade-offs en
[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).

> ⚠ **Usalo solo en equipos propios o con autorización.** El host muestra en
> el log, de forma visible, cuándo lo están controlando.

> ⚠ **Anti-cheat:** los anti-cheat a nivel kernel (Vanguard, Easy Anti-Cheat,
> BattlEye, FACEIT, ...) pueden detectar la entrada inyectada (`SendInput`
> marca los eventos con `LLMHF_INJECTED`, y uinput crea un dispositivo
> virtual). Pueden bloquearla o **banear la cuenta**. InputLink no intenta
> ocultarse. Antes de usarlo, revisá las reglas de cada juego.

---

## Empezar en 1 minuto (con la app)

1. Bajá el archivo de tu sistema desde
   **[Releases](https://github.com/devMathiuX/InputLink/releases/latest)** en
   las **dos** máquinas y abrí **InputLink** (doble clic).
2. En la máquina que vas a **controlar** (la del juego) elegí **Host**. La
   ventana muestra en grande su **IP** y el **código de emparejamiento**. En
   Windows, si aparece el aviso del firewall, tocá **Permitir en el firewall**
   y aceptá el pedido de administrador.
3. En la máquina donde están el **teclado y el mouse** elegí **Cliente**. El
   host aparece solo en la lista (o escribí su IP a mano), pegá el código y
   tocá **Emparejar**, después **Conectar**.
4. Listo: la ventana del cliente muestra el estado, los atajos y la
   sensibilidad. `Ctrl+Alt+Espacio` alterna entre la máquina local y el host, y
   `Ctrl+Alt+Shift+Esc` suelta todo.

En Windows, cerrar la ventana (la X) no cierra InputLink: queda en la bandeja
del sistema, junto al reloj, y el host o el cliente siguen funcionando. Clic
en el icono para volver a abrirla; para salir de verdad, clic derecho en el
icono y **Salir**.

En Linux, si la ventana muestra **Arreglar permisos**, tocalo y poné tu
contraseña (una sola vez; con el `.deb` no aparece).

Si algo falla, la ventana dice qué pasa en castellano (firewall, IP
equivocada, falta emparejar, etc.) y qué hacer. Todo lo de abajo es para
usarlo desde la línea de comandos o para ajustar detalles.

## Instalación

### Descarga (recomendado)

Bajá el instalador de tu sistema desde
**[Releases](https://github.com/devMathiuX/InputLink/releases/latest)**:

| Sistema | Instalador | Portable (sin instalar) |
|---|---|---|
| Windows 10/11 (x64) | `inputlink-vX.Y.Z-windows-x86_64.msi` | `...-windows-x86_64.zip` |
| macOS 11+ (Intel y Apple Silicon) | `inputlink-vX.Y.Z-macos-universal.pkg` | `...-macos-universal.zip` |
| Debian/Ubuntu (x64 / ARM64) | `inputlink_X.Y.Z-1_amd64.deb` / `..._arm64.deb` | |
| Fedora (x64 / ARM64) | `inputlink-X.Y.Z-1.x86_64.rpm` / `....aarch64.rpm` | |
| Otras distros Linux (x64 / ARM64) | | `inputlink-vX.Y.Z-linux-x86_64.tar.gz` / `...-linux-aarch64.tar.gz` |

`SHA256SUMS.txt` tiene los hashes para verificar la descarga.

Con el instalador, InputLink queda como cualquier otra aplicación: aparece en
el menú Inicio / Aplicaciones / menú del escritorio, y en una terminal alcanza
con escribir **`inputlink`** para abrirla (`inputlink --help` para la consola).

* **Windows:** abrí el `.msi`. Instala en `Program Files\InputLink`, crea
  accesos directos en el menú Inicio y el escritorio, y agrega `inputlink` al
  PATH (abrí una terminal nueva después de instalar). Se desinstala desde
  *Configuración → Aplicaciones*.
* **macOS:** abrí el `.pkg`. Instala `InputLink.app` en Aplicaciones y el
  comando `inputlink` en `/usr/local/bin`.
* **Debian/Ubuntu:** `sudo apt install ./inputlink_*_amd64.deb` (o doble clic).
* **Fedora:** `sudo dnf install ./inputlink-*.x86_64.rpm` (o doble clic).
* **Otras distros:** `tar xzf inputlink-*.tar.gz && cd inputlink-*/ && ./inputlink-gui`
  (la app necesita `libxkbcommon-x11` y OpenGL, presentes en cualquier
  escritorio). En consola, `./inputlink`.

### Actualizaciones

Al abrirse, la app se fija en GitHub si hay una versión nueva. Si la hay,
muestra un aviso con **Actualizar ahora**: descarga el instalador, lo
verifica contra `SHA256SUMS.txt` y lo ejecuta (en Windows pide permiso de
administrador una vez y la app se vuelve a abrir sola; en Linux pide la
contraseña; en macOS se abre el instalador). Las copias portables solo
muestran el aviso con el enlace de descarga. Desde la consola:
`inputlink actualizar` (o `inputlink actualizar --solo-ver`). Para no buscar
actualizaciones, poné `check_updates = false` en `[general]`.

Después seguí con [Permisos](#permisos-por-sistema-operativo).

> **Los binarios no están firmados con un certificado de desarrollador:**
> * **Windows** muestra SmartScreen ("Windows protegió su PC"): *Más
>   información → Ejecutar de todas formas*. Algunos antivirus pueden marcarlo
>   (ver "Antivirus" en Solución de problemas).
> * **macOS** (Gatekeeper) lo bloquea la primera vez porque fue descargado de
>   internet. Sacale la cuarentena:
>   `xattr -dr com.apple.quarantine InputLink.app`
>   o, en Ajustes del Sistema → Privacidad y seguridad, *Abrir igualmente*.
>
> Para distribuir binarios firmados y notarizados, ver
> [`packaging/README.md`](packaging/README.md).

### Desde el código

Necesitás Rust estable ≥ 1.95 y un compilador C del sistema (gcc/clang, MSVC
o Xcode CLT), que usa el backend criptográfico `ring`.

```sh
git clone https://github.com/devMathiuX/InputLink && cd InputLink
cargo build --release
./target/release/inputlink             # app (también: inputlink-gui, inputlink gui)
./target/release/inputlink --help      # consola
```

Sin la app (sin dependencias gráficas): `cargo build --release --no-default-features --features fast-crypto`.

Sin compilador C: `cargo build --release --no-default-features` (sin app ni
actualizaciones automáticas, que usan `ring` para HTTPS) usa el
ChaCha20 en Rust puro de `snow`. Es unas 6 veces más lento por paquete
(~1,2 µs), pero sigue siendo despreciable frente a la red.

---

## Permisos por sistema operativo

### Linux

El cliente lee `/dev/input/event*` (evdev, con `EVIOCGRAB` para el grab
exclusivo) y el host escribe en `/dev/uinput`. Funciona igual en X11, en
Wayland y en la consola, porque trabaja por debajo del compositor.

Por defecto solo root puede usar esos dispositivos. **Se arregla solo:**

* **`.deb`:** el paquete instala la regla udev y la aplica al instalarse.
  No hay que hacer nada.
* **Tarball:** la app muestra el botón **Arreglar permisos**, que pide la
  contraseña una vez. Desde consola: `inputlink permisos`.

La regla (`70-inputlink.rules`) usa `uaccess`: systemd-logind le da acceso
al usuario que está sentado frente a la máquina, al instante, sin agregarlo
a ningún grupo y sin cerrar sesión. Por SSH o sin escritorio, agregá el
usuario al grupo `input` (`sudo usermod -aG input "$USER"` y volvé a entrar).

**Seguridad:** con la regla, cualquier programa que corra como ese usuario
puede leer todo lo que se teclea, contraseñas incluidas, e inyectar entrada.
Usalo solo en máquinas propias. Para deshacerlo, desinstalá el `.deb` o borrá
`/etc/udev/rules.d/70-inputlink.rules`.

Prioridad tiempo real (opcional): para `SCHED_FIFO` hace falta
`CAP_SYS_NICE` (`sudo setcap cap_sys_nice+ep $(which inputlink)`) o un límite
`rtprio` en `/etc/security/limits.d/`. Sin eso, InputLink cae a `nice -10` o
sigue con prioridad normal, y lo avisa en el log.

### Windows

No necesita instalar drivers ni ejecutarse como administrador:

* El cliente usa Raw Input (`RIDEV_INPUTSINK`) para el movimiento crudo y los
  hooks `WH_KEYBOARD_LL` / `WH_MOUSE_LL` para bloquear la entrada local.
* El host usa `SendInput` con `KEYEVENTF_SCANCODE` y `MOUSEEVENTF_MOVE`
  relativo.

Si el juego del host corre **como administrador**, el host también tiene que
correr como administrador: Windows (UIPI) bloquea la entrada inyectada hacia
procesos de mayor integridad.

### macOS

Al primer arranque, macOS pide dos permisos. Habilitalos en **Ajustes del
Sistema → Privacidad y seguridad**:

| Permiso | Para qué |
|---|---|
| **Accesibilidad** | Capturar y bloquear la entrada (`CGEventTap`) e inyectarla (`CGEventPost`). Sin este permiso no arranca. |
| **Monitoreo de entrada** | Leer el mouse crudo con `IOHIDManager`. Sin este permiso funciona igual, pero con los deltas acelerados del sistema. |

El permiso se otorga a la app que ejecuta `inputlink`: Terminal, iTerm, etc.
si lo corrés desde consola, o `InputLink.app` si usás el paquete. Después de
habilitarlo, **reiniciá el programa**. Si recompilás un binario sin firmar,
macOS puede invalidar el permiso: sacalo de la lista y agregalo de nuevo.

---

## Uso

### 1. Emparejar (una sola vez)

En el **host**:

```sh
inputlink host --pair
```

El host muestra **su IP**, el código (del estilo
`6HXV5-3TD3A-4AX5I-63APY-2M5GIE`) y su huella, con los comandos listos para
copiar en el cliente. La ventana de emparejamiento queda abierta 5 minutos:

```
  ══ InputLink host "pc-gamer" ══
  IP de este equipo: 192.168.1.50  (eth0)
  Puerto:            UDP 24850

  1) Emparejar, en el cliente (una sola vez):
       inputlink pair 192.168.1.50 6HXV5-3TD3A-4AX5I-63APY-2M5GIE
  2) Conectar:
       inputlink client -H 192.168.1.50
```

Para ver la IP del host en cualquier momento, sin arrancarlo, usá
`inputlink ip`. Si el host tiene varias interfaces (VPN, Docker, Wi-Fi y cable
a la vez), las lista todas y marca primero la de la ruta por defecto.

En el **cliente**:

```sh
inputlink pair 192.168.1.50 6HXV5-3TD3A-4AX5I-63APY-2M5GIE
```

Compará la huella que imprime el cliente con la que muestra el host. A partir
de ahí, cada lado guarda la clave del otro (*pinning*, como SSH). Un host
rechaza a cualquier cliente que no haya emparejado, y un cliente rechaza a un
host cuya clave cambió.

Para ver tu huella y los equipos emparejados, usá `inputlink trust`. Para
revocar un equipo, borrá su línea de `authorized_clients` (en el host) o de
`known_hosts` (en el cliente), en el directorio de configuración. Para rotar
el código: `inputlink host --pair --new-code`. Los clientes ya emparejados
tienen que volver a emparejar.

### 2. Usar

```sh
# en el host (queda escuchando en UDP 24850 y se anuncia por mDNS)
inputlink host

# en el cliente
inputlink client -H 192.168.1.50        # o: -H mdns:pc-gamer, o [[client.hosts]] en la config
inputlink discover                       # lista los hosts de la LAN
```

Con `Ctrl+Alt+Espacio` pasás el control al host, y con el mismo atajo volvés.
Si no hay conexión durante más de 1 s, el control vuelve solo al equipo local.

### Joystick

Enchufá el joystick en el **cliente**. Mientras controlás el host, el host lo
ve como un mando de Xbox 360 (hasta 4 a la vez), que es lo que entienden casi
todos los juegos de PC. Cuando volvés al equipo local, el mando vuelve a
funcionar ahí y en el host queda suelto (sin botones apretados).

| Sistema | Cliente (leer el joystick) | Host (mando virtual) |
|---|---|---|
| Linux | sí, sin instalar nada | sí, sin instalar nada (uinput) |
| Windows | mandos XInput (Xbox y compatibles). Los de PlayStation/Switch necesitan Steam o DS4Windows | sí, con el driver gratuito [ViGEmBus](https://github.com/nefarius/ViGEmBus/releases/latest), que se instala una vez |
| macOS | sí | **no**: macOS no permite crear un mando virtual |

* En la app: el cliente muestra los joysticks que encontró y un interruptor
  para mandarlos o no. El host avisa si le falta ViGEmBus, con el botón para
  descargarlo.
* En Linux, mientras controlás el host, el joystick deja de llegar a los
  juegos del cliente (igual que el teclado y el mouse).
* Los dos equipos tienen que tener la versión 0.4 o más nueva.
* Se desactiva con `gamepad = false` en `[client]` o en `[host]`.
* La vibración no se transmite (todavía).

### Mouse en juegos (host Windows, prueba)

Si en algún juego la cámara gira sola o el cursor salta a
una esquina, activá **«Mouse compatible»** en la pantalla del host (o
`compat_mouse = true` en `[host]`). Manda el movimiento como lo haría un mouse
común, en pasos chicos, en vez de un solo movimiento grande. Se aplica al
instante, así que podés probar con y sin.

### Atajos por defecto

Se procesan siempre en el cliente y nunca llegan al host. Se configuran en
`[client.hotkeys]`.

| Atajo | Acción |
|---|---|
| `Ctrl+Alt+Espacio` | Alternar local ↔ host |
| `Ctrl+Alt+Shift+Esc` | **Pánico**: vuelve a local y libera el grab, el lock del cursor y todas las teclas en el host |
| `Ctrl+Alt+M` | Modo relativo (juegos) ↔ absoluto (escritorio) |
| `Ctrl+Alt+L` | Activar o desactivar el lock (confinar y ocultar) del cursor local |
| `Ctrl+Alt+=` / `Ctrl+Alt+-` | Sensibilidad ± `sensitivity_step` (rango 0,1–10) |
| `Ctrl+Alt+P` | Pausa: devuelve el control al equipo local sin cortar la sesión; el mismo atajo retoma el host |
| `Ctrl+Alt+1..3` | Cambiar al host N de `[[client.hosts]]` |

Sintaxis: modificadores `ctrl`, `shift`, `alt`, `meta` (`win`/`cmd`). Usá
`lctrl`/`ralt`/... para un lado en particular (`altgr` = `ralt`). El
disparador puede ser cualquier tecla o `mouse1`..`mouse5`. `inputlink keys`
lista todos los nombres. El atajo se activa al soltarlo, así el sistema local
nunca se queda con una tecla "pegada".

### Configuración

`inputlink example-config` imprime un ejemplo comentado (es el mismo que
[`config.example.toml`](config.example.toml)). Ubicación por defecto:

| SO | Archivo |
|---|---|
| Linux | `~/.config/inputlink/config.toml` |
| macOS | `~/Library/Application Support/inputlink/config.toml` |
| Windows | `%APPDATA%\inputlink\config.toml` |

Las claves (`identity`, `pairing-code`, `authorized_clients`, `known_hosts`)
se guardan en el mismo directorio, con permisos `0600` en Unix. Para cambiar
el directorio, usá `[security] state_dir`.

**Edge switching** (pasar al host empujando el mouse contra un borde) funciona
en modo absoluto y se configura en `[client.screens]`. En Windows y macOS es
exacto. En Linux, evdev no puede ver el cursor del compositor, así que la
posición se estima con `local_screen`, o se usa el atajo (ver "Linux /
Wayland" en Solución de problemas).

---

## Rendimiento

```sh
inputlink bench                # loopback, sin cifrar vs Noise
inputlink bench --busy         # modo ultra low latency (busy-poll)
cargo bench                    # microbenchmarks (codec, keymap, cifrado)
```

Mediciones en una VM Linux de 4 vCPU con mucho ruido. En hardware real los
números de cola son mucho mejores:

| Medición | Resultado |
|---|---|
| Codificar / decodificar un paquete de mouse | 8 ns / 12 ns |
| Noise seal / open (ring) | 0,20 µs / 0,20 µs |
| Extremo a extremo, 1 kHz, normal | p50 ~150 µs |
| Extremo a extremo, busy-poll | p50 ~6 µs sin cifrar, ~7 µs con Noise |

En reposo el uso de CPU es prácticamente nulo. Con
`ultra_low_latency = true` se usa un núcleo al 100 % a cambio de no pagar el
costo de despertar los hilos. Para Wi-Fi o mouse de 4–8 kHz se recomienda
`coalesce_us = 1000`.

---

## Solución de problemas

**Linux / Wayland**
* `sin permiso para leer ... /dev/input` o `Permission denied` en
  `/dev/uinput`: tocá **Arreglar permisos** en la app, o corré
  `inputlink permisos`. Si después de eso sigue igual, cerrá sesión y volvé a
  entrar.
* No hay edge switching saliente en Wayland: Wayland no expone la posición
  global del cursor. La alternativa correcta, el portal `InputCapture`
  (libei), necesitaría dependencias fuera del alcance de este proyecto. Usá el
  atajo, o configurá `local_screen` para la estimación aproximada.
* El cursor del host no se mueve con `--dry-run`: es lo esperado, en ese modo
  no se inyecta nada.

**macOS**
* "falta el permiso de Accesibilidad": ver [Permisos](#macos). Si ya estaba
  habilitado, sacá la app de la lista, volvé a agregarla y reiniciá.
* El mouse se siente acelerado: falta **Monitoreo de entrada** (el log dice
  "sin deltas crudos").
* El cursor local sigue visible: macOS solo deja ocultarlo de forma confiable
  a la app que está en primer plano. El cursor queda congelado igual
  (`CGAssociateMouseAndMouseCursorPosition(false)`).

**Windows / antivirus**
* Un programa que instala hooks de teclado e inyecta entrada se parece mucho a
  un keylogger, así que Defender u otros antivirus pueden marcarlo. Firmá el
  binario (ver `packaging/README.md`) o agregá una exclusión para
  `inputlink.exe`.
* El juego no recibe la entrada: si el juego corre como administrador, el host
  también tiene que hacerlo.

**Anti-cheat**
* Si un juego con anti-cheat kernel-level ignora la entrada o te expulsa, es
  porque detectó la inyección. No hay solución legítima: no lo uses en ese
  juego.

**Red**
* El cliente no ve el host en la lista: escribí la IP que muestra el host en
  el campo manual. mDNS (UDP 5353) a veces no cruza routers, redes de
  invitados, VPN o Wi-Fi con "aislamiento de clientes".
* `sin respuesta (host apagado, firewall o código de emparejamiento
  incorrecto)`: hay que abrir UDP 24850 (y UDP 5353 para mDNS) en el host.
  * **Windows:** en la app, botón **Permitir en el firewall** (pide
    administrador una vez). Desde consola, el host imprime el comando `netsh`
    exacto. Si Windows creó una regla de *bloqueo* al tocar "Cancelar" en su
    aviso, el host lo detecta y lo dice: borrala en *Firewall de Windows →
    Configuración avanzada → Reglas de entrada*.
  * **macOS 15+:** aceptá el aviso de **Red local** (o habilitalo en Ajustes →
    Privacidad y seguridad → Red local).
  * **Linux:** `sudo ufw allow 24850/udp` (o el equivalente de `firewalld`).
  * También revisá el código.
* `inputlink ip` muestra las IP de la máquina.
* `¡la clave del host cambió!`: si reinstalaste el host, borrá su línea en
  `known_hosts` y volvé a emparejar. Si no lo reinstalaste, puede ser un ataque.

**Siempre:** `Ctrl+Alt+Shift+Esc` libera todo. Si el proceso muere por un
panic, SIGINT o SIGTERM (o al cerrar la consola en Windows), el grab y el lock
se liberan, y el host suelta todas las teclas apenas detecta la desconexión.

---

## Desarrollo

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo bench
```

| Crate | Contenido |
|---|---|
| `core` | eventos, codec binario, tabla HID ↔ evdev ↔ scancode ↔ keycode macOS, estado de teclas, sensibilidad |
| `net` | UDP, canal confiable, heartbeat, Noise, anti-replay, benchmark |
| `hotkeys` | parser y matcher de atajos |
| `platform` | captura e inyección por SO, emergencia, prioridad de hilos |
| `app` | CLI, configuración, pipeline del cliente, host, mDNS, claves |

No hay bandeja del sistema (tray): ver "Limitaciones" en
`docs/ARCHITECTURE.md`.
