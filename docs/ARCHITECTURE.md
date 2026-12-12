# InputLink — Arquitectura y diseño

> Control remoto de teclado y mouse para gaming en LAN. Solo eventos de entrada:
> sin video, audio ni portapapeles. Un binario, dos roles: `inputlink client` /
> `inputlink host`.

## 1. Workspace

```
inputlink/
├── Cargo.toml                 # workspace + perfil release (lto=fat, cgu=1, opt=3)
├── crates/
│   ├── core/      (inputlink-core)     eventos, KeyCode HID, tabla HID↔evdev↔Win↔mac,
│   │                                   codec binario, estado de teclas presionadas,
│   │                                   acumulador de sensibilidad subpíxel
│   ├── net/       (inputlink-net)      sesiones (máquinas de estado puras, sin I/O),
│   │                                   canal confiable, anti-replay, heartbeat,
│   │                                   cifrado (Null / Noise), hilos UDP
│   ├── hotkeys/   (inputlink-hotkeys)  parser "ctrl+alt+space" y matcher
│   ├── platform/  (inputlink-platform) traits InputCapture / InputInjector,
│   │                                   backends linux/windows/macos + prioridad de hilos
│   └── app/       (inputlink)          CLI clap, config TOML, orquestación, bench,
│                                       servicios host/cliente, GUI (eframe), red/firewall
└── docs/
```

Regla de dependencias: `core` no depende de nada del workspace. `net` y `hotkeys`
dependen solo de `core`. `platform` depende de `core`. `app` depende de todos.
La lógica de protocolo (sesiones) es **pura**: recibe `now` como parámetro y
devuelve acciones; así se testea de forma determinista sin sockets ni relojes.

## 2. Hilos y flujo de datos

```
                     CLIENTE (controller)                                   HOST (target)
 ┌──────────────────────────────────────────────────────────┐   ┌───────────────────────────────────────┐
 │                                                          │   │                                       │
 │  [HW mouse/teclado]                                      │   │                                       │
 │        │                                                 │   │                                       │
 │        ▼                                                 │   │                                       │
 │  ┌─────────────────────┐  prioridad alta                 │   │  ┌─────────────────────────────────┐  │
 │  │ hilo CAPTURA        │  Linux: poll() sobre evdev      │   │  │ hilo HOST (único, prioridad     │  │
 │  │ (bloqueante, nativo)│  Win:   GetMessage (RawInput +  │   │  │ alta, bloqueante en recv)       │  │
 │  │                     │         hooks LL)               │   │  │                                 │  │
 │  │  ├ hotkeys (local)  │  mac:   CFRunLoop (CGEventTap)  │   │  │ recv_from ─► open(AEAD) ─►      │  │
 │  │  ├ sensibilidad +   │                                 │   │  │ anti-replay ─► decode ─►        │  │
 │  │  │ residuo subpíxel │                                 │   │  │ diff acumulados ─► INYECTAR     │  │
 │  │  └ grab/lock        │                                 │   │  │ (uinput / SendInput /           │  │
 │  └─────────┬───────────┘                                 │   │  │  CGEventPost)                   │  │
 │            │ crossbeam bounded (array, sin heap por msg) │   │  │ PressedState (teclas abajo)     │  │
 │            ▼                                             │   │  │ ACK + PONG + PING ──────────┐   │  │
 │  ┌─────────────────────┐        UDP (AEAD)               │   │  │ timeout 400 ms ⇒ release all│   │  │
 │  │ hilo TX (dueño de   │ ───────────────────────────────────────►                           │   │  │
 │  │ ClientSession)      │                                 │   │  └─────────────────────────────┼───┘  │
 │  │  ├ coalescing       │                                 │   │                                │      │
 │  │  ├ cola confiable   │◄──┐                             │   │                                │      │
 │  │  ├ retransmisión    │   │ crossbeam (ACK/PONG)        │   │                                │      │
 │  │  └ heartbeat        │   │                             │   │                                │      │
 │  └─────────────────────┘   │                             │   │                                │      │
 │  ┌─────────────────────┐   │                             │   │                                │      │
 │  │ hilo RX (recv)      │───┘◄───────────────────────────────────────────────────────────────────┘      │
 │  └─────────────────────┘                                 │   │                                       │
 │  [hilo main: CLI, config, señales, reconexión, mDNS]     │   │  [hilo main: CLI, config, señales]    │
 └──────────────────────────────────────────────────────────┘   └───────────────────────────────────────┘
```

* **Cliente: 3 hilos calientes.** Captura → canal → TX. RX solo recibe ACK/PONG y
  los reenvía por el mismo canal, así **un solo hilo es dueño del estado de
  sesión** (sin `Mutex`). El canal es `crossbeam_channel::bounded` (buffer de
  array preasignado: enviar un mensaje no asigna heap).
* **Host: 2 hilos calientes.** El hilo de red recibe, descifra, contesta
  ACK/PONG y encola; el hilo de inyección (`inject_worker.rs`) inyecta. En
  Windows `SendInput` espera a todos los hooks de bajo nivel del sistema: un
  juego o antitrampas lento (p. ej. FiveM) puede trabarlo cientos de ms, y si
  eso pasara en el hilo de red el cliente daría la conexión por perdida. En la
  cola, movimiento/rueda/joystick pendientes se fusionan (suma o último estado)
  para ponerse al día de golpe; teclas, botones y eventos de sesión mantienen
  el orden y nunca se descartan. El dibujo de arriba muestra el flujo lógico.
  El timeout de lectura del socket hace de reloj para heartbeat y detección de
  caída.
* **Sin runtime async.** No hay tokio en ningún lado: mDNS (`mdns-sd`) tiene su
  propio hilo y no necesita runtime.
* **Modo ultra low latency (opcional, explícito):** el hilo TX hace spin con
  `try_recv` en lugar de bloquear (ahorra ~5–20 µs de wake-up del futex a costa
  de un núcleo al 100 %). El host puede usar socket no bloqueante + spin.

## 3. Decisiones clave y trade-offs

### 3.1 UDP propio vs QUIC (`quinn`)

| | UDP propio | QUIC (quinn) |
|---|---|---|
| Runtime | hilos nativos bloqueantes | requiere tokio (o manejar `quinn-proto` a mano) → viola "sin async en la ruta crítica" |
| Overhead por paquete | 12 B header + 16 B tag | ~20–30 B header corto + framing de datagram/stream + tag |
| Control de congestión | ninguno (no hace falta: <3 Mbps a 8 kHz) | Cubic/NewReno, pacing: puede **retrasar** paquetes |
| Teclas confiables | redundancia + ACK acumulado: una pérdida se recupera con el **siguiente** paquete, sin esperar RTO | retransmisión por detección de pérdida (≥1 RTT + umbral) |
| Seguridad | Noise (snow), ~200 líneas propias | TLS 1.3 integrado, certificados |
| Complejidad | moderada, toda nuestra | baja en código, alta en dependencias |

**Elección: UDP propio.** El tráfico es minúsculo, en LAN, y lo que importa es la
cola de latencia (p99.9), no el throughput. QUIC aporta control de congestión y
multiplexado que acá no sirven y obligan a un runtime async. La Fase 2 incluye
el benchmark de loopback (p50/p99/p99.9) del transporte propio; la comparación
con quinn va como herramienta aparte (`tools/quic-bench`, fuera del workspace
para no arrastrar tokio) si se quiere el número lado a lado.

### 3.2 Canal confiable: redundancia + ACK acumulado

Los eventos confiables (teclas, botones, control) tienen `rseq: u32`
consecutivo. El emisor guarda los no confirmados (máx. 64) y **cada paquete que
sale lleva el rango contiguo completo de no confirmados** (4 B por evento). El
receptor entrega los de `rseq > entregado` en orden y responde con ACK
acumulado. Consecuencias:

* No hace falta buffer de reordenamiento: el rango siempre es contiguo.
* Una pérdida se repara con el próximo paquete (de mouse, de tecla o de
  heartbeat), no con un timeout. Si no hay tráfico, el retransmisor reenvía a
  los `RTO = clamp(2·srtt, 2 ms, 50 ms)`.
* Costo: en el peor caso (64 teclas sin ACK) el paquete pesa ~290 B. Normal: 1–3 eventos.

### 3.3 Movimiento: acumulados en vez de deltas

El paquete de movimiento no lleva `dx,dy` sino los **totales acumulados**
(`cum_dx, cum_dy`, `i32` con wrapping) desde el inicio de la sesión. El host
inyecta `cum_actual − cum_anterior`. Si se pierde un paquete, el siguiente trae
el movimiento perdido incluido; si llega uno viejo desordenado (número de
paquete menor), se descarta. **Recuperación de pérdidas gratis, sin reintentos
ni estado extra.** La rueda usa el mismo esquema (unidades de 1/120 de muesca).

### 3.4 Coalescing

`coalesce_us = 0` (por defecto): cada evento de movimiento sale en su propio
paquete. Con `coalesce_us = N`: **flanco de subida + cola**: el primer evento
tras ≥N µs de silencio sale inmediatamente (latencia 0 añadida al empezar a
mover), los siguientes se acumulan y salen como mucho uno cada N µs (el hilo TX
usa `recv_timeout(deadline)`). Un evento confiable (clic) fuerza el envío del
movimiento pendiente en el mismo paquete, movimiento primero, para que el clic
caiga donde corresponde.

Números: mouse 8000 Hz sin coalescing ≈ 8000 pps × 65 B (IP+UDP+37) ≈ 4,2 Mbps.
Irrelevante en Ethernet; en Wi-Fi conviene `coalesce_us = 1000`.

### 3.5 Sensibilidad sin aceleración

El cliente aplica `out = raw × sens + residuo`, envía `trunc(out)` y guarda el
residuo fraccionario (`f64`), así 1000 cuentas a 0,5 dan exactamente 500 y
sens 0,3 no pierde movimiento lento. Los deltas son crudos (evdev REL_X/Y,
Raw Input `lLastX/Y`, IOHID en macOS) y el host los inyecta como relativos puros.

### 3.6 Threading y prioridad

| SO | Hilos calientes |
|---|---|
| Linux | `SCHED_FIFO` prio 50 si hay `CAP_SYS_NICE`/rtprio; si no, `nice -10`/sin cambio, con aviso |
| Windows | `THREAD_PRIORITY_TIME_CRITICAL` + MMCSS "Games" (`AvSetMmThreadCharacteristicsW`) opcional |
| macOS | `pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE)` |

### 3.7 Seguridad (Fase 7)

Patrón **`Noise_XXpsk0_25519_ChaChaPoly_BLAKE2s`** (crate `snow`).

* Cada máquina tiene un par estático X25519 persistente (`identity`).
* El emparejamiento usa un **código de 128 bits** que el host genera y muestra
  (`inputlink host --pair`, 26 caracteres base32 en grupos) y el cliente tipea
  una vez (`inputlink pair <IP> <código>`). PSK = BLAKE2s("inputlink-psk-v1" ‖ código).
* **`psk0` y no `psk3`** (cambio respecto del diseño inicial, encontrado al
  implementar): con `psk3` el PSK recién se mezcla en el tercer mensaje, así que
  el cliente aceptaría y *fijaría* la clave de un MITM que no conoce el código
  antes de que nadie lo note. Con `psk0`:
  - el host autentica HS1 con un hash + AEAD y lo descarta **sin hacer
    Diffie-Hellman** si el código es incorrecto (anti-DoS barato, además de un
    token bucket de 20 HS1/s);
  - el cliente solo acepta un HS2 que prueba conocer el código.
* **Pinning:** el cliente fija la clave del host por dirección (`known_hosts`,
  como SSH); si cambia, rechaza con un error explícito. El host solo acepta
  claves de `authorized_clients`, o claves nuevas **mientras la ventana de
  emparejamiento está abierta** (`--pair`, 5 min por defecto), y las fija.
  Revocar = borrar la línea. Rotar el código = `host --pair --new-code`.
* **Prologue** = "inputlink/1" ‖ id de sesión: un handshake no se puede
  reutilizar en otra sesión.
* **Por qué no un PIN de 6 dígitos:** con un PSK de baja entropía, un atacante
  activo obtiene un mensaje con el que prueba el millón de PINs offline en
  milisegundos. Un PIN corto seguro necesita un PAKE (SPAKE2/CPace), otra
  dependencia. Si querés PIN corto, se agrega `spake2` justificado.
* Transporte: `StatelessTransportState` de snow con **nonce explícito = número
  de paquete** (u64 en el header). Ese número sirve además de anti-replay
  (ventana deslizante de 128 bits) y de orden del movimiento. Cada sesión es un
  handshake nuevo, con claves nuevas.
* `--insecure` (cifrado nulo) queda solo para desarrollo, con un warning visible.

**Overhead medido** (criterion, paquete de mouse de 37 B, VM de 4 vCPU):

| cifrado | seal | open |
|---|---|---|
| Null | 13 ns | 14 ns |
| Noise, backend Rust puro de snow | 1,17 µs | 1,24 µs |
| Noise, `ring` (feature `fast-crypto`, por defecto) | 0,20 µs | 0,20 µs |

`inputlink bench` (extremo a extremo, busy-poll): p50 5,4–6,0 µs sin cifrado vs
6,7–7,3 µs con Noise, o sea **≈ +1,3 µs**. `fast-crypto` usa `ring` a través de
la feature oficial de `snow` (`ring-accelerated`): es la única dependencia nueva
y se justifica por el ×6. Necesita compilador C del target (MSVC/Xcode/gcc), por
eso los `cargo check --target` cruzados desde Linux usan `--no-default-features`.

### 3.8 Robustez

* `PressedState` en el host (bitset de 256 teclas HID + 16 botones). Se liberan
  todas en: timeout de heartbeat (400 ms), `LEAVE`, `RELEASE_ALL`, `BYE`,
  cambio de sesión, `Drop` del inyector y SIGINT/SIGTERM.
* Cliente: guard RAII que libera grab, `ClipCursor`, cursor oculto y
  `CGAssociateMouseAndMouseCursorPosition` en `Drop`, en el hook de pánico
  (`std::panic::set_hook`) y en señales (`ctrlc` crate con feature `termination`,
  que en Windows usa `SetConsoleCtrlHandler`).
* Tecla de pánico procesada **antes** que cualquier otra lógica en el hilo de
  captura.
* Cambio de control "al soltar": al disparar el toggle, el grab se aplica cuando
  se sueltan todas las teclas, para no dejar teclas trabadas en el SO local.
* Reconexión con backoff exponencial (50 ms → 2 s, con jitter).
* Hilos calientes sin `unwrap`/`expect`/indexado que pueda paniquear: errores
  se cuentan y se loguean fuera de la ruta crítica.

### 3.9 Joystick remoto

* **Modelo único: mando de Xbox 360 (XInput).** El cliente normaliza
  cualquier joystick a 15 botones (bits `XINPUT_GAMEPAD_*`), 2 gatillos
  0–255 y 2 sticks −32768..32767 con **Y positivo = arriba**. El host crea un
  mando Xbox 360 virtual: es lo que soportan casi todos los juegos de PC.
* **Lectura (cliente), hilo propio `inputlink-pads`** fuera de la ruta del
  teclado/mouse: Linux evdev (mismos permisos que la captura; `EVIOCGRAB`
  mientras se controla el host; Sony/Nintendo reportan los botones por
  posición y `xpad` por etiqueta, se distingue por vendor id), Windows
  `XInputGetState` cada 1 ms (los slots vacíos se consultan cada 2 s porque
  esa llamada es lenta), macOS `gilrs` (IOKit + base de mapeos de SDL; única
  dependencia nueva del lado cliente, solo para macOS).
* **Virtual (host):** Linux uinput con los ids de un Xbox 360 (`045e:028e`) y
  los mismos códigos que el driver `xpad`; Windows **ViGEmBus** vía
  `vigem-client` (Rust puro, MIT). Windows no tiene una API propia para crear
  un dispositivo XInput, así que hace falta ese driver; sin él el host sigue
  andando con teclado y mouse y la GUI ofrece descargarlo. **macOS: no hay
  host de joystick** (no hay API pública para crear un mando virtual sin un
  driver de sistema firmado).
* **Transporte, dos caminos a la vez:**
  - *estado completo* (12 B por mando) en **todos los paquetes** mientras el
    mando existe, como la posición absoluta: si se pierde un paquete, el
    siguiente (o el heartbeat, o el paquete "cola") lo corrige. El host
    descarta estados de paquetes más viejos que el último aplicado;
  - *flancos de botones* por el canal confiable (`PAD_DOWN/UP`), así un toque
    rápido no se pierde aunque se pierda el paquete. Dentro de un paquete el
    host aplica primero el estado y después los confiables; el último flanco
    del lote siempre coincide con el estado, así que no hay contradicción.
* **El cliente solo manda mientras controla el host.** Al volver a local
  manda "todo suelto y centrado" (y el host lo hace solo con LEAVE, timeout
  o cierre). El hilo TX guarda el último estado de cada mando y lo vuelve a
  cargar en cada sesión nueva (reconexión).
* **Ciclo de vida del mando virtual:** se crea con el primer dato de ese slot;
  se quita con `PAD_REMOVE` (desenchufaron el mando en el cliente), con BYE
  o al cerrar el host. Tras un timeout de red queda enchufado y centrado,
  para que el juego no "pierda" al jugador si la conexión vuelve.
* No implementado: vibración (host → cliente), sensores de movimiento,
  touchpad, mando de PlayStation virtual.

### 3.10 GUI y "listo para usar"

* **`service.rs`**: `HostService` y `ClientService` arrancan los mismos hilos
  que la CLI (captura, red, inyección) y exponen solo estado compartido con
  atómicos (`HostShared`, `ClientShared`). La CLI y la GUI usan los mismos
  servicios, así que no hay dos caminos de código para la entrada.
* **La GUI no está en la ruta crítica.** Corre en el hilo principal, lee esos
  atómicos y repinta cada 250 ms. Ningún evento de entrada pasa por ella. El
  único dato que escribe es la sensibilidad pedida (`sensitivity_request`), que
  el pipeline del cliente aplica en `on_idle`.
* **`eframe`/`egui` 0.38** (dependencia nueva, feature `gui`, activa por
  defecto). Justificación: es la única opción en Rust puro que da una ventana
  nativa en Windows, macOS, X11 y Wayland con un solo código y sin runtime
  externo (GTK, Qt, WebView). Se compila con `default-features = false` y solo
  `glow` (OpenGL), `x11`, `wayland` y `default_fonts`. Sube el MSRV a 1.95.
  `--no-default-features --features fast-crypto` la deja afuera por completo.
  Binario aparte `inputlink-gui` (subsistema Windows, sin consola).
* **Look (`gui_theme.rs`)**: tema oscuro propio (paleta pizarra, tarjetas,
  badges, banners de estado, acordeones) dibujado con el `Painter` de egui.
  Las fuentes van embebidas en el binario (~200 KB, `crates/app/assets/fonts`):
  Inter y JetBrains Mono (SIL OFL) y un subconjunto de la fuente de íconos
  Lucide (ISC) con solo los íconos que se usan. Son archivos, no crates: no
  suman dependencias.
* **`netinfo.rs`** (`if-addrs`, dependencia nueva y chica: enumerar
  interfaces sin `unsafe` propio en las tres plataformas). Ordena las IPv4
  privadas, prefiriendo la de la ruta por defecto, y arma el banner del host
  con los comandos listos para copiar. `mdns.rs` usa el mismo criterio para
  quedarse con la mejor IP de cada host descubierto.
* **`firewall.rs`**: en Windows crea una regla de entrada UDP por ejecutable
  (`netsh advfirewall`, `remoteip=localsubnet`), pide elevación con UAC si hace
  falta y detecta reglas de bloqueo que Windows crea cuando se cancela su
  aviso. En macOS y Linux solo da la indicación exacta.
* **`diag.rs`**: máquina de estados que mira el estado del enlace y los
  rechazos del handshake (`noise::Reject`) y produce un diagnóstico en
  castellano: host apagado o firewall, IP equivocada, falta emparejar, clave
  cambiada.

## 4. Formato binario (todo little-endian)

### 4.1 Header externo (en claro) — 12 bytes

| Offset | Tamaño | Campo | Notas |
|---|---|---|---|
| 0 | 1 | `version` | `0x01` |
| 1 | 1 | `kind` | `0x01` HS1, `0x02` HS2, `0x03` HS3, `0x10` DATA |
| 2 | 2 | `session_id` (u16) | elegido al azar por el cliente en HS1; cambia en cada reconexión |
| 4 | 8 | `packet_no` (u64) | solo en DATA: nonce AEAD, anti-replay, orden del movimiento |

Paquetes de handshake: bytes 0–3 iguales, luego el mensaje Noise (sin `packet_no`).
DATA: `header(12) ‖ AEAD(payload) ‖ tag(16)`.

### 4.2 Payload DATA (dentro del AEAD)

| Offset | Tamaño | Campo | Presente si |
|---|---|---|---|
| 0 | 1 | `flags` | siempre |
| +0 | 8 | `cum_dx: i32`, `cum_dy: i32` | `flags & 0x01` REL |
| +0 | 4 | `abs_x: u16`, `abs_y: u16` (0..=65535 normalizado a la pantalla del host) | `flags & 0x02` ABS |
| +0 | 8 | `cum_wheel_v: i32`, `cum_wheel_h: i32` (1/120 de muesca) | `flags & 0x04` WHEEL |
| +0 | 4 | `ack: u32` (último `rseq` recibido en orden) | `flags & 0x08` ACK |
| +0 | 5 + 4n | `first_rseq: u32`, `count: u8`, `n × evento(4)` | `flags & 0x10` RELIABLE |
| +0 | 8 | `ping_t: u64` (µs, reloj del emisor) | `flags & 0x20` PING |
| +0 | 8 | `pong_t: u64` (eco del ping) | `flags & 0x40` PONG |
| +0 | 1 | `ext` (bits de extensión; los no definidos deben ser 0) | `flags & 0x80` EXT |
| +0 | 1 + 12n | `mask: u8` (slots 0–3) + por cada bit: `buttons u16, lt u8, rt u8, lx, ly, rx, ry i16` | `ext & 0x01` PADS |

Las secciones aparecen en ese orden fijo. El host procesa **movimiento → rueda →
confiables**.

### 4.3 Evento confiable — 4 bytes

| Byte | Campo |
|---|---|
| 0 | `kind`: `0x01` KEY_DOWN, `0x02` KEY_UP, `0x03` BTN_DOWN, `0x04` BTN_UP, `0x05` RELEASE_ALL, `0x06` ENTER, `0x07` LEAVE, `0x08` SET_MODE, `0x09` BYE, `0x0A` PAD_DOWN, `0x0B` PAD_UP, `0x0C` PAD_REMOVE |
| 1 | `arg` (u8): botón (1=izq, 2=der, 3=medio, 4=atrás, 5=adelante, 6–8 extra), modo (0=relativo, 1=absoluto) o slot de joystick (0–3) |
| 2–3 | `code` (u16): `KeyCode` — bit 15 = 0 → usage HID página 0x07 (teclado); bit 15 = 1 → usage HID página 0x0C (consumer: multimedia). En PAD_DOWN/UP: el bit XInput del botón (`XINPUT_GAMEPAD_*`) |

### 4.4 Tamaños típicos (UDP payload)

| Paquete | Bytes |
|---|---|
| Solo movimiento relativo | 12 + 1 + 8 + 16 = **37** |
| Movimiento + 1 tecla | 12 + 1 + 8 + 5 + 4 + 16 = 46 |
| ACK del host | 12 + 1 + 4 + 16 = 33 |
| Heartbeat (PING) | 12 + 1 + 8 + 16 = 37 |

### 4.5 Handshake

```
cliente                                         host
  HS1 [v,0x01,sid] → psk, e  (+ tag de 16 B)     ─►   (sin el código: se descarta sin DH)
                                                 ◄─   HS2 [v,0x02,sid] ← e, ee, s, es + HostInfo
  HS3 [v,0x03,sid] → s, se + nombre del cliente  ─►   (se envía 2 veces)
  DATA...                                        ─►
```

Tamaños: HS1 4+32+16 = 52 B, HS2 4+32+48+(5+nombre)+16, HS3 4+48+(nombre)+16.
`HostInfo` (payload cifrado de HS2): `screen_w: u16, screen_h: u16, name_len: u8, name[≤32], caps: u8`.
`caps` (desde 0.4; los hosts viejos no lo mandan y los clientes viejos no lo
leen): `0x01` GAMEPAD = el host puede crear joysticks virtuales. Sin ese bit
el cliente no manda nada de joystick, así un host viejo nunca recibe la
sección EXT que no entiende.
Nombre del cliente (HS3): UTF-8 ≤ 32 B. HS1 se retransmite cada 200 ms; el host
responde a un HS1 repetido con el mismo HS2 cacheado (no rompe el estado).

## 5. Mapeo de teclas

Por la red viaja el **usage HID** (tecla física). Tabla única en
`crates/core/src/keymap.rs`: `HID ↔ evdev ↔ scancode Windows (set 1, 0xE0xx =
extendida) ↔ keycode virtual macOS`. Las búsquedas inversas son arrays
`[u16; N]` construidos en `const` → O(1) sin heap. Excepciones conocidas:

* Windows: Pause y NumLock comparten scancode 0x45 (NumLock con flag extended
  en los hooks LL); se inyectan por virtual key.
* macOS no tiene PrintScreen/ScrollLock/Pause: se mapean a F13/F14/F15 (solo ida).
* macOS no tiene keycodes para multimedia: se inyectan como eventos `NSSystemDefined`.

## 6. Limitaciones explícitas por plataforma

* **Edge switching saliente (local → host), solo en modo absoluto:**
  Windows lee `GetCursorPos` + escritorio virtual; macOS `CGEventGetLocation` +
  unión de pantallas activas (consultas limitadas a 1 por ms). Con histéresis:
  tras volver, el cursor tiene que alejarse del borde antes de rearmarse.
  **Linux:** evdev ve dispositivos, no el cursor del compositor, y Wayland no
  expone la posición global sin el portal `InputCapture` (libei); leerla en X11
  requeriría un crate extra (`x11rb`) fuera de la lista permitida. Alternativa
  implementada: con `client.screens.local_screen` el cliente integra los deltas
  crudos sobre un cursor estimado (aproximado, se resincroniza al empujar contra
  el borde); sin eso, en Linux se usa el atajo. El regreso desde el host
  funciona en todos lados (cursor virtual sobre la pantalla del host).
* **macOS, raw input:** los deltas de `CGEventTap` vienen acelerados. Para raw de
  verdad se leen reportes HID con `IOHIDManager` (FFI manual a IOKit, sin crate
  extra); el event tap queda para suprimir y para el teclado.
* **Windows, cursor oculto:** `ShowCursor` solo afecta ventanas del propio hilo;
  como el hook LL bloquea el movimiento, el cursor queda quieto y confinado con
  `ClipCursor`. Ocultarlo globalmente requiere `SetSystemCursor` (se restaura en
  el guard).
* **Tray (bandeja del sistema), no implementado:** la crate habitual
  (`tray-icon`) necesita GTK/libappindicator en Linux y el *main thread* con su
  event loop en macOS (que en el cliente ya ocupa el run loop del `CGEventTap`),
  y no se puede verificar desde el contenedor de desarrollo. El requisito
  "mostrar que el equipo está siendo controlado" se cumple con el log del host
  (`⚠ cliente conectado…` / `⚠ ESTE EQUIPO ESTÁ SIENDO CONTROLADO
  REMOTAMENTE`). Alternativa propuesta: un crate `tray` separado que lea el
  estado por IPC local, para no tocar los hilos de captura.
* **mDNS:** anuncia `_inputlink._udp.local.` con la clave pública en el TXT
  (`pk`). La clave de mDNS no se confía: solo sirve para reconocer un host ya
  emparejado que cambió de IP; el handshake la verifica contra el pin.
* **Anti-cheat kernel-level** (Vanguard, EAC, BattlEye, FACEIT) puede detectar
  entrada inyectada (`LLMHF_INJECTED`, dispositivos uinput virtuales) y bloquearla
  o banear. No hay forma "legítima" de evitarlo y este proyecto no lo intenta.
* **Este contenedor de desarrollo es Linux sin `/dev/uinput` ni dispositivos
  reales:** Windows y macOS se verifican con `cargo check/clippy --target`, y el
  extremo a extremo se mide con backends sintéticos.
