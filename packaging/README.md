# Empaquetado

## Releases automáticos

`.github/workflows/release.yml` arma y publica un GitHub Release al empujar un
tag `vX.Y.Z` que coincida con `version` en `Cargo.toml`:

```sh
git checkout main && git pull
git tag v0.1.0
git push origin v0.1.0
```

Genera, por sistema:

| Sistema | Instalador | Portable |
|---|---|---|
| Windows x86_64 | `.msi` (WiX 5, `windows/inputlink.wxs`) | `.zip` |
| macOS universal | `.pkg` (`pkgbuild`, `macos/scripts/postinstall`) | `.zip` con `InputLink.app` |
| Linux x86_64 / ARM64 | `.deb` (`cargo-deb`) y `.rpm` (`cargo-generate-rpm`) | `.tar.gz` |

Además publica `SHA256SUMS.txt`, que usa el actualizador de la app para
verificar lo que descarga.

Los instaladores dejan InputLink como una app más: entrada en el menú
Inicio/Aplicaciones/escritorio con el ícono de `icons/`, y el comando
`inputlink` en el PATH (sin argumentos abre la app):

* **`.msi`:** `Program Files\InputLink\{inputlink.exe, inputlink-gui.exe}`,
  carpeta agregada al PATH del sistema, accesos directos en Inicio y
  escritorio a `inputlink-gui.exe`. El `UpgradeCode` es fijo: un `.msi` nuevo
  reemplaza al anterior (`MajorUpgrade`). No cambiarlo nunca.
* **`.pkg`:** `/Applications/InputLink.app` (no reubicable) y el symlink
  `/usr/local/bin/inputlink` → `InputLink.app/Contents/MacOS/inputlink`.
  `inputlink` sin argumentos hace `open` del bundle, así los permisos de
  Accesibilidad quedan asociados a la app y no a Terminal.
* **`.deb` / `.rpm`:** `/usr/bin/inputlink{,-gui}`, `.desktop`, íconos
  hicolor, regla udev y carga de `uinput` (scripts en `linux/debian/` y
  `linux/rpm/`).

Para una versión nueva: subí `version` en `Cargo.toml` (`[workspace.package]`),
corré `cargo update --workspace`, mergeá y creá el release/tag `vX.Y.Z`.
Desde *Actions → Release → Run workflow* se puede hacer una corrida de prueba
(con "tag" vacío) o volver a publicar un tag existente que falló por algo ajeno
al código (poniendo el tag, p. ej. `v0.5.0`). Con "tag" vacío:
arma todo como artefactos, pero no publica.

### Actualizaciones desde la app

`crates/app/src/update.rs` consulta
`api.github.com/repos/devMathiuX/InputLink/releases/latest` al abrir la app y,
si el tag es más nuevo que la versión compilada, elige el asset según cómo
está instalada: `.msi` en Windows, `.pkg` en macOS, `.deb`/`.rpm` si
`/usr/bin/inputlink` pertenece a ese paquete. Lo descarga, compara el SHA-256
con `SHA256SUMS.txt` y lo ejecuta (`msiexec /passive` + reabrir la app,
`open` del `.pkg`, `pkexec apt-get install` / `rpm -U`). Por eso los nombres de
los assets de este workflow son parte del contrato: si cambian, actualizá
`Kind::suffix`.

Los binarios del release no tienen firma de Developer ID (macOS) ni
Authenticode (Windows). Las secciones de abajo explican cómo agregarlas.

Todos los paquetes salen de los binarios `inputlink` e `inputlink-gui` compilados con el perfil
`release` (`lto = "fat"`, `codegen-units = 1`, `opt-level = 3`).

## Linux

### .deb (automático en CI)

```sh
cargo install cargo-deb
cargo deb -p inputlink          # → target/debian/inputlink_0.1.0-1_amd64.deb
sudo apt install ./target/debian/inputlink_*.deb
```

El paquete instala `/usr/bin/inputlink`, `/usr/bin/inputlink-gui`, la
entrada de menú, la regla udev en `/lib/udev/rules.d/70-inputlink.rules` y
`/usr/lib/modules-load.d/inputlink.conf` (carga `uinput`). El `postinst`
(`packaging/linux/debian/`) carga `uinput` y vuelve a disparar udev, así los
permisos valen sin reiniciar. La regla usa `uaccess`: da acceso al usuario
sentado frente a la máquina, sin grupos. Al desinstalar, `postrm` recarga udev.

Fuera del `.deb`, `inputlink permisos` (o el botón **Arreglar permisos** de la
app) instala la misma regla en `/etc/udev/rules.d/` con `pkexec`.

### AppImage

InputLink es un binario de consola sin dependencias dinámicas fuera de libc,
así que un AppImage solo aporta portabilidad de formato:

```sh
cargo build --release -p inputlink
mkdir -p AppDir/usr/bin && cp target/release/inputlink AppDir/usr/bin/
cat > AppDir/inputlink.desktop <<'D'
[Desktop Entry]
Type=Application
Name=InputLink
Exec=inputlink
Icon=inputlink
Categories=Utility;
Terminal=true
D
cp packaging/linux/inputlink.png AppDir/inputlink.png   # ícono 256x256 (a proveer)
linuxdeploy --appdir AppDir --output appimage
```

La regla udev no se puede instalar desde un AppImage: seguir los pasos de arriba
con `packaging/linux/70-inputlink.rules`.

## Windows: .msi

Lo arma el workflow con WiX 5 (ver el comentario de `windows/inputlink.wxs`).
A mano:

```powershell
dotnet tool install --global wix --version 5.0.2
cargo build --release -p inputlink
wix build packaging/windows/inputlink.wxs -arch x64 -d Version=0.5.0 `
  -d BinDir=target\release -d IconFile=packaging\icons\inputlink.ico -o inputlink.msi
```

Recomendado: firmar binario y .msi con `signtool sign /fd SHA256 /tr <TSA> /td SHA256`
usando un certificado de firma de código. Sin firma, SmartScreen y algunos
antivirus van a marcar el programa: un binario que instala hooks de teclado
(`WH_KEYBOARD_LL`) e inyecta entrada se parece mucho a un keylogger. Ver
"Antivirus" en el README principal.

No hace falta servicio ni drivers. Para jugar juegos que corren como
administrador, el host también tiene que ejecutarse como administrador (UIPI
bloquea `SendInput` hacia procesos de mayor integridad).

## macOS: .app firmada y notarizada

macOS asocia los permisos de **Accesibilidad** y **Monitoreo de entrada** a la
identidad de firma del ejecutable. Con un binario sin firmar, cada recompilación
invalida el permiso. Por eso conviene distribuirlo como `.app` firmada:

```sh
cargo build --release -p inputlink --target aarch64-apple-darwin
cargo build --release -p inputlink --target x86_64-apple-darwin
mkdir -p InputLink.app/Contents/MacOS
for b in inputlink inputlink-gui; do   # Info.plist arranca inputlink-gui
  lipo -create -output InputLink.app/Contents/MacOS/$b \
    target/aarch64-apple-darwin/release/$b target/x86_64-apple-darwin/release/$b
done
cp packaging/macos/Info.plist InputLink.app/Contents/
mkdir -p InputLink.app/Contents/Resources && cp packaging/icons/inputlink.icns InputLink.app/Contents/Resources/

# Firma con Developer ID + hardened runtime
codesign --force --options runtime --timestamp \
  --entitlements packaging/macos/entitlements.plist \
  --deep --sign "Developer ID Application: TU NOMBRE (TEAMID)" InputLink.app

# Notarización
ditto -c -k --keepParent InputLink.app InputLink.zip
xcrun notarytool submit InputLink.zip --apple-id … --team-id … --password … --wait
xcrun stapler staple InputLink.app
```

Sin cuenta de Apple Developer: `codesign --sign -` (ad-hoc) permite usarla en la
propia máquina; Gatekeeper pide "Abrir" con clic derecho la primera vez.

No se usa App Sandbox: `CGEventTap`, `IOHIDManager` y `CGEventPost` hacia otras
apps no están permitidos dentro del sandbox, así que no se puede publicar en la
Mac App Store.
