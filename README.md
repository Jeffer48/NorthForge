# Northforge

Mod manager nativo para Linux para juegos de Bethesda (**Skyrim Special Edition** y **Skyrim VR**) ejecutados a través de Steam/Proton.

Northforge evita la inyección de DLL de herramientas como Mod Organizer 2 (USVFS), que se rompe con frecuencia con las actualizaciones de Proton. En su lugar monta el `Data/` del juego con **`fuse-overlayfs`**: cada mod es una capa de solo lectura y el juego ve un directorio normal.

> Proyecto en desarrollo. **Fallout 4 todavía no está soportado** (no se ha probado su compatibilidad), por lo que no aparece en el selector de juegos.

## Características

- **Overlay nativo sin inyección**
  - `fuse-overlayfs` superpone los mods activos sobre `Data/` del juego.
  - `overwrite/` por perfil como capa de escritura (captura archivos generados en tiempo de ejecución).
  - Desmontaje automático antes de cambios y restauración del `Data/` original; recuperación de montajes huérfanos.
  - Apagado ordenado: captura `SIGINT`/`SIGTERM` y desmonta siempre.
- **Multi-juego**
  - Skyrim Special Edition (SKSE64) y Skyrim VR (SKSEVR 2.0.12, runtime 1.4.15).
  - Datos, perfiles, INIs y saves separados por juego.
- **Ingesta de mods**
  - Arrastrar y soltar o elegir `.zip`, `.7z` y `.rar`.
  - Asistente **FOMOD** (pasos, grupos, opciones, condicionales e imágenes).
  - Detección inteligente de raíz (archivos sueltos, carpeta `Data/` dentro del archive).
  - Normalización a minúsculas (evita colisiones de mayúsculas/minúsculas en Linux).
  - Protección contra ZipSlip y barrido de symlinks.
  - `.rar` mediante herramientas del sistema (`unrar` → `unar` → `7z`).
  - Detección de versión por nombre de archivo Nexus, `meta.ini` y descargas; edición manual con doble clic.
- **Perfiles**
  - Crear, cambiar, duplicar y eliminar perfiles.
  - Overwrite, INIs (con intercambio automático) y saves opcionales por perfil.
- **Orden de mods**
  - Orden completo (activos y desactivados): desactivar un mod **no** cambia su posición.
  - Arrastrar y soltar, o seleccionar filas (clic, `Ctrl/Cmd+clic`, `Shift+clic`).
  - Acciones en bloque: mover al inicio / subir / bajar / al final, activar, desactivar y eliminar.
- **Plugins**
  - Editor de orden de carga, activar/desactivar plugins individuales y botón **Masters primero**.
  - Avisos de masters faltantes y de violaciones de orden.
  - Sincronización de `plugins.txt` (formato `*plugin.esp`) y `bEnableFileSelection=1`.
  - Aviso de ESL/no soportado en Skyrim VR (falta *Skyrim VR ESL Support*).
- **Lanzamiento**
  - Lanza SKSE64/SKSEVR mediante Proton, eligiendo el Proton configurado en Steam (`CompatToolMapping`) con fallback al más reciente.
  - Inyecta el entorno de Steam necesario (`STEAM_COMPAT_*`, `SteamAppId`, `SteamGameId`, `SteamOverlayGameId`) para que SKSEVR inicialice.
  - Lanzamiento alternativo vía Steam (`steam -applaunch <APP_ID>`).
  - Indicador de arranque leyendo el log de SKSE (`sksevr.log` / `skse64.log`).
  - Opción **Pregunta en Steam**: script de lanzamiento Normal/SKSE gestionado desde la app (con Steam cerrado). En Skyrim VR, si SteamVR está abierto (lanzando desde el visor), se omite la ventana del escritorio y se lanza directo con SKSE; desde el escritorio sin SteamVR pregunta con normalidad.
  - Opción **Agregar inicio a SteamVR** (Ajustes → Rutas, para Skyrim VR): apunta el `LaunchOptions` del juego a un script que monta el overlay del perfil activo y lanza con SKSE sin diálogo. Permite pulsar **Jugar** en Steam (también desde Steam Link en el visor) y jugar con mods; al salir se desmonta y restaura `Data/`.
  - Las opciones personalizadas existentes (p. ej. variables de entorno antes de `%command%`) **se conservan**: se combinan con el script de Northforge al activar la integración y se restauran al quitarla.
  - También hay un botón **Borrar opciones personalizadas** (con advertencia que muestra el valor actual) que elimina solo las opciones propias del usuario; si una integración de Northforge estaba activa, esta sigue funcionando. Se guarda respaldo del `localconfig.vdf` antes de escribir.
- **Herramientas externas**
  - Registra `.exe` (xEdit, BodySlide, Nemesis, etc.), con argumentos y ejecución con el overlay montado.
  - Logs por perfil.
- **Diagnóstico y utilidades**
  - Comprobación de VC++ (`vcrun2022`) en el prefix y botón para instalarlo vía `protontricks`.
  - Inspectores de conflictos de archivos, overwrite, rutas y estado de Steam/Proton.
  - Apertura rápida de carpetas (mods, perfil, INIs, saves, logs, prefix…).
  - Detección/edición de versiones de mods.
- **Interfaz**
  - Tauri 2 + WebKitGTK, frontend en HTML/CSS/JS vanilla (sin frameworks).
  - Tema oscuro y decoración nativa de KWin en KDE Wayland (fuerza `GDK_BACKEND=x11`).

## Requisitos

- Linux x86_64 (probado en Fedora KDE).
- Rust/Cargo (edición 2021).
- `fuse-overlayfs` y `fusermount` (`fuse3`).
- `7z`/`7zz` (recomendado para algunos `.zip` con LZMA y para `.rar`).
- `unrar` o `unar` (libarchive) si vas a importar `.rar`.
- Steam con Proton y el juego ejecutado al menos una vez (para crear el prefix).
- SKSE64 / SKSEVR instalados manualmente en la carpeta del juego (Northforge no los descarga).
- Opcional: `protontricks` (instalar VC++), `kdialog` o `zenity` (diálogos nativos), `xdg-open`.
- Dependencias de Tauri 2 para Linux (GitHub: `webkit2gtk-4.1`, `libgtk-3-dev`, `librsvg2-dev`, etc. según tu distro).

## Compilar y ejecutar

```bash
cargo build --release      # o cargo build (debug)
./start.sh                 # lanza la GUI; usa release si existe, si no debug
```

`start.sh` no compila: comprueba el binario en `target/release` o `target/debug`. La UI va embebida en el binario, así que tras tocar `ui/` hay que recompilar.

Pruebas:

```bash
cargo test                 # tests de librería + integración
node --check ui/app.js     # comprobación rápida del frontend
```

Los tests que usan archives o mods reales (RAR, LZMA, FOMOD, USSEP, DLLs…) se omiten si no existen los fixtures. Para ejecutarlos, apunta a una carpeta con los archivos: `NORTHFORGE_TEST_MODS=/ruta/a/archivos cargo test`.

## Uso rápido

1. Ejecuta `./start.sh`.
2. Elige el juego y el perfil en la barra superior.
3. Añade mods arrastrándolos a la ventana o con **+ Añadir mod** (si es FOMOD se abre el asistente).
4. Activa/desactiva con el interruptor de cada fila y ordena arrastrando o con la barra de selección.
5. Revisa la pestaña **Plugins** (orden, avisos, **Masters primero**).
6. Pulsa **Montar overlay** o **Lanzar juego** (vía SKSE).
   - Para lanzar desde el visor (sin tocar el escritorio): en **Ajustes → Rutas** activa **Agregar inicio a SteamVR** (con Steam cerrado) y pulsa **Jugar** en Steam desde Steam Link. Northforge monta el overlay, lanza con SKSE y desmonta al salir.

Convención de orden: **arriba → abajo = orden de carga**; el primero (N.º 1) carga primero y el último gana los conflictos. Internamente el FUSE invierte la lista (`lower_dirs[0]` es el que gana).

## Datos y configuración

| Qué | Dónde |
|---|---|
| Ajustes | `~/.config/northforge/settings.json` |
| Mods / perfiles / descargas | `~/.local/share/northforge/games/<juego>/` |
| Staging temporal | `~/.cache/northforge/staging/` |
| Logs | `~/.cache/northforge/logs/northforge-{gui,cli}.YYYY-MM-DD.log` |

Las rutas base respetan `XDG_CONFIG_HOME`, `XDG_DATA_HOME` y `XDG_CACHE_HOME` (los valores por defecto asumen `~`).

## CLI

La misma app tiene comandos de terminal (`northforge` sin GUI). Algunos ejemplos:

```bash
northforge paths skyrim_vr
northforge sync-status skyrim_vr
northforge play skyrim_vr
northforge launch skyrim_vr --via skse --dry-run
northforge mount skyrim_vr
northforge unmount skyrim_vr
northforge sync-plugins skyrim_vr default
northforge ingest skyrim_vr mi-mod "Mi Mod" 1.0 archivo.zip
northforge tools skyrim_vr
northforge tool-run skyrim_vr mi-herramienta
```

Ids de juego: `skyrim_se`, `skyrim_vr`.

## Estructura del proyecto

- `src/lib.rs` — estado de la app, comandos Tauri, ingesta y montaje de alto nivel.
- `src/games.rs` — registro de juegos soportados (`supported_games()`).
- `src/overlay.rs`, `src/gamemount.rs` — montaje/desmontaje `fuse-overlayfs`, marcadores y recuperación.
- `src/ingest.rs`, `src/fomod.rs` — descompresión, smart-root, normalización e instalador FOMOD.
- `src/steam.rs`, `src/launch.rs` — rutas de Steam, Proton por `CompatToolMapping`, lanzamiento SKSE/Steam.
- `src/bethesda.rs`, `src/conflicts.rs`, `src/inis.rs`, `src/display.rs` — plugins, conflictos, INIs y ajustes de pantalla.
- `src/version.rs` — detección de versiones de mods.
- `src/vcredist.rs` — detección/instalación de VC++ con `protontricks`.
- `src/storage.rs`, `src/data.rs`, `src/settings.rs` — persistencia (perfiles, metadatos, ajustes).
- `ui/` — frontend vanilla (`index.html`, `app.js`, `styles.css`).
- `tests/` — pruebas de integración.

## Notas y limitaciones

- **Fallout 4** no está incluido todavía (sin probar); no aparece en el selector.
- **Skyrim VR** (runtime 1.4.15):
  - No soporta plugins `.esl` ni cabeceras de plugin 1.71 de fábrica. Para usar plugins ESL (y evitar CTD con plugins 1.71) instala **Skyrim VR ESL Support** (`skyrimvresl.dll`), que a su vez pide *Engine Fixes NG* con `bMaxStdIO = true` y *VR Address Library*.
  - Usa **SKSEVR 2.0.12** y **Address Library for SKSEVR** (fuera de Northforge).
- Northforge no descarga mods automáticamente: se importan los archivos descargados manualmente.
- Los `.rar` requieren `unrar` o `unar`/`7z` en el sistema.

## Licencia

Software libre bajo la licencia [MIT](LICENSE).
