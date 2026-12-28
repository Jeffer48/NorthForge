use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

use crate::data::Profile;
use crate::games::{BethesdaGame, GameAdapter};
use crate::overlay::{is_mounted, unmount_target, OverlayConfig, OverlayMount};
use crate::steam;
use crate::storage::Storage;

use crate::settings::Settings;

/// Sufijo del respaldo del `Data/` original mientras hay overlay montado.
const STASH_SUFFIX: &str = ".northforge-base";

/// ¿Sigue vivo un pid? (Linux: existe /proc/<pid>).
pub fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).is_dir()
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MountMarker {
    pub target: PathBuf,
    pub pid: u32,
    pub kind: String,
    /// Snapshot del perfil + mtimes para detectar cambios pendientes.
    #[serde(default)]
    pub snapshot: MountSnapshot,
}

/// Foto del estado aplicado por el overlay: orden de activos y mtime de
/// cada mod (re-ingestar o añadir cambia mtimes/ids). Nanosegundos para no
/// perder cambios dentro del mismo segundo.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct MountSnapshot {
    pub profile: Vec<String>,
    pub mtimes: std::collections::HashMap<String, u128>,
    pub mounted_at: u128,
}

fn dir_mtime_nanos(p: &Path) -> u128 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Captura el snapshot actual del perfil para un montaje.
pub fn capture_snapshot(storage: &Storage, game_id: &str, profile: &[String]) -> MountSnapshot {
    let mut mtimes = std::collections::HashMap::new();
    for id in profile {
        mtimes.insert(id.clone(), dir_mtime_nanos(&storage.mod_dir(game_id, id)));
    }
    MountSnapshot {
        profile: profile.to_vec(),
        mtimes,
        mounted_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    }
}

/// ¿Hay cambios pendientes respecto al snapshot? (orden, conjunto o
/// contenido más nuevo que el montaje).
pub fn snapshot_stale(
    storage: &Storage,
    game_id: &str,
    current_profile: &[String],
    snapshot: &MountSnapshot,
) -> bool {
    if current_profile != snapshot.profile.as_slice() {
        return true;
    }
    for id in current_profile {
        let now = dir_mtime_nanos(&storage.mod_dir(game_id, id));
        match snapshot.mtimes.get(id) {
            Some(&then) if now <= then.max(snapshot.mounted_at) => {}
            _ => return true,
        }
    }
    false
}

fn marker_path(storage: &Storage, game_id: &str, profile: &str) -> PathBuf {
    storage.profile_mount_path(game_id, profile)
}

pub fn write_marker(
    storage: &Storage,
    game_id: &str,
    profile: &str,
    target: &Path,
    kind: &str,
    snapshot: MountSnapshot,
) -> Result<()> {
    let m = MountMarker {
        target: target.to_path_buf(),
        pid: std::process::id(),
        kind: kind.into(),
        snapshot,
    };
    let raw = serde_json::to_string_pretty(&m)?;
    std::fs::write(marker_path(storage, game_id, profile), raw)?;
    Ok(())
}

pub fn read_marker(storage: &Storage, game_id: &str, profile: &str) -> Option<MountMarker> {
    let raw = std::fs::read_to_string(marker_path(storage, game_id, profile)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn clear_marker(storage: &Storage, game_id: &str, profile: &str) {
    let _ = std::fs::remove_file(marker_path(storage, game_id, profile));
}

/// Rutas del montaje de producción sobre el `Data/` real.
#[derive(Debug, Clone)]
pub struct GamePaths {
    pub install_dir: PathBuf,
    pub base_data: PathBuf,
    pub stash_data: PathBuf,
}

impl GamePaths {
    pub fn new(install_dir: PathBuf, game: &BethesdaGame) -> Self {
        let base_data = install_dir.join(game.definition().data_rel_path);
        let stash_name = format!("{}{}", game.definition().data_rel_path, STASH_SUFFIX);
        let stash_data = install_dir.join(stash_name);
        Self {
            install_dir,
            base_data,
            stash_data,
        }
    }
}

/// Un overlay activo: manual (target libre, pruebas) o de juego (Data real).
pub enum ActiveMount {
    Manual(OverlayMount),
    Game {
        mount: OverlayMount,
        paths: GamePaths,
    },
}

impl ActiveMount {
    pub fn target(&self) -> &Path {
        match self {
            ActiveMount::Manual(m) => m.target(),
            ActiveMount::Game { mount, .. } => mount.target(),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            ActiveMount::Manual(_) => "manual",
            ActiveMount::Game { .. } => "game",
        }
    }

    pub fn is_live(&self) -> bool {
        is_mounted(self.target())
    }
}

/// ¿Es un envoltorio de lanzamiento (Steam `reaper SteamLaunch`, nuestros
/// scripts de integración con Steam) y no el juego en sí? Sus cmdlines
/// contienen el nombre del exe (por `%command%`) pero no son el juego.
fn is_launcher_wrapper(cmdline: &str) -> bool {
    let l = cmdline.to_ascii_lowercase();
    l.contains("steamlaunch") || l.contains("northforge-steam-")
}

/// ¿Está el juego corriendo? Best-effort vía pgrep + filtrado de envoltorios
/// de Steam (si no hay pgrep, false).
pub fn game_running(game: &BethesdaGame) -> bool {
    let pattern = game.definition().exe_names.join("|");
    let Ok(out) = Command::new("pgrep").arg("-fi").arg(&pattern).output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    for pid in String::from_utf8_lossy(&out.stdout).lines().map(str::trim) {
        if pid.is_empty() {
            continue;
        }
        let Ok(bytes) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let cmd = String::from_utf8_lossy(&bytes).replace('\0', " ");
        if !is_launcher_wrapper(&cmd) {
            return true;
        }
    }
    false
}

/// Resuelve el install dir (override manual o auto-scan).
pub fn resolve_install_dir(
    settings: &Settings,
    game: &BethesdaGame,
    game_id: &str,
) -> Result<PathBuf> {
    let (path, _src) = steam::resolve_install(
        settings.install_overrides.get(game_id).map(|p| p.as_path()),
        game.definition().install_dir_name,
    );
    path.with_context(|| {
        format!(
            "instalación no encontrada para {} (¿Steam montado? ¿ruta manual en Ajustes?)",
            game.definition().display_name
        )
    })
}

/// Monta el overlay de producción sobre el `Data/` real:
/// `Data` -> `Data.northforge-base`, overlay lower=[mods..., base] en `Data`.
pub fn mount_game(
    storage: &Storage,
    game: &BethesdaGame,
    game_id: &str,
    profile_name: &str,
) -> Result<ActiveMount> {
    let settings = Settings::load()?;
    let install = resolve_install_dir(&settings, game, game_id)?;
    anyhow::ensure!(
        !game_running(game),
        "cierra el juego antes de montar ({} en ejecución)",
        game.definition().exe_names.join(", ")
    );

    let profile = Profile::load(&storage.profile_path(game_id, profile_name))?;
    // Sin mods activos también se puede montar (overlay solo-base): necesario
    // para el primer arranque y para no bloquear con un error.

    let paths = GamePaths::new(install, game);
    prepare_base(&paths)?;

    let mut lower_dirs = storage.resolve_lowerdirs(game_id, &profile.active_mods);
    for d in &lower_dirs {
        anyhow::ensure!(d.is_dir(), "mod no instalado: {}", d.display());
    }
    // El juego base, lo último = menor prioridad.
    lower_dirs.push(paths.stash_data.clone());

    let upper = storage.profile_overwrite_dir(game_id, profile_name);
    let work = storage.profile_work_dir(game_id, profile_name);
    if work.is_dir() {
        std::fs::remove_dir_all(&work)?;
    }
    std::fs::create_dir_all(&upper)?;
    std::fs::create_dir_all(&work)?;

    let config = OverlayConfig::new(lower_dirs, upper, work, paths.base_data.clone());
    let mount = config.mount()?;
    let snapshot = capture_snapshot(storage, game_id, &profile.active_mods);
    write_marker(storage, game_id, profile_name, mount.target(), "game", snapshot)?;
    Ok(ActiveMount::Game { mount, paths })
}

/// Prepara el `Data/` real: lo aparta como `Data.northforge-base` y deja un
/// `Data/` vacío como punto de montaje. Incluye recuperación de estados
/// intermedios de un crash (pero NUNCA borra datos ante ambigüedad).
fn prepare_base(paths: &GamePaths) -> Result<()> {
    let base = &paths.base_data;
    let stash = &paths.stash_data;

    if is_mounted(base) {
        // Restos de un crash con el overlay aún montado: recuperar y seguir.
        tracing::warn!("montaje colgado en {}, recuperando...", base.display());
        unmount_target(base)?;
        // Tras desmontar, `base` debe ser un dir vacío (el punto de montaje).
    }

    let base_exists = base.exists();
    let stash_exists = stash.exists();

    match (base_exists, stash_exists) {
        (true, false) => {
            // Caso normal: apartar el Data original (rename instantáneo).
            std::fs::rename(base, stash)
                .with_context(|| format!("apartar {} -> {}", base.display(), stash.display()))?;
            std::fs::create_dir(base)
                .with_context(|| format!("crear punto de montaje {}", base.display()))?;
        }
        (false, true) => {
            // Crash entre desmontar y restaurar: solo falta devolver el nombre.
            std::fs::rename(stash, base)
                .with_context(|| format!("restaurar {} -> {}", stash.display(), base.display()))?;
            // Y volver a empezar como caso normal.
            return prepare_base(paths);
        }
        (false, false) => {
            anyhow::bail!(
                "no existe {} ni {} (¿instalación dañada?)",
                base.display(),
                stash.display()
            );
        }
        (true, true) => {
            anyhow::bail!(
                "existen {} Y {} a la vez: estado ambiguo, no toco nada. \
                 Revisa manualmente cuál es el Data original y elimina el otro",
                base.display(),
                stash.display()
            );
        }
    }
    Ok(())
}

/// Desmonta un overlay activo y, si era de juego, restaura el `Data/` original.
pub fn unmount_active(
    storage: &Storage,
    game_id: &str,
    profile_name: &str,
    mount: ActiveMount,
) -> Result<()> {
    match mount {
        ActiveMount::Manual(m) => m.unmount()?,
        ActiveMount::Game { mount, paths } => {
            mount.unmount()?;
            restore_base(&paths)?;
        }
    }
    clear_marker(storage, game_id, profile_name);
    Ok(())
}

fn restore_base(paths: &GamePaths) -> Result<()> {
    let base = &paths.base_data;
    let stash = &paths.stash_data;

    anyhow::ensure!(
        !is_mounted(base),
        "{} sigue montado tras desmontar",
        base.display()
    );
    anyhow::ensure!(
        stash.is_dir(),
        "no existe el respaldo {} (¿se tocó a mano?)",
        stash.display()
    );
    // El punto de montaje debe estar vacío (solo el overlay lo usaba).
    let empty = std::fs::read_dir(base)
        .with_context(|| format!("leer {}", base.display()))?
        .next()
        .is_none();
    anyhow::ensure!(
        empty,
        "{} no está vacío tras desmontar (¿archivos copiados a mano?)",
        base.display()
    );
    std::fs::remove_dir(base)?;
    std::fs::rename(stash, base)
        .with_context(|| format!("restaurar {} -> {}", stash.display(), base.display()))?;
    tracing::info!("Data original restaurado");
    Ok(())
}

/// Recuperación de un resto colgado sin handle en memoria (p.ej. tras un
/// crash): desmonta y restaura. Devuelve true si hizo algo.
pub fn recover_stale(
    storage: &Storage,
    game: &BethesdaGame,
    game_id: &str,
    profile_name: &str,
) -> Result<bool> {
    let settings = Settings::load()?;
    let (install, _) = steam::resolve_install(
        settings.install_overrides.get(game_id).map(|p| p.as_path()),
        game.definition().install_dir_name,
    );
    let Some(install) = install else {
        return Ok(false);
    };
    let paths = GamePaths::new(install, game);
    let base_missing = !paths.base_data.exists();
    let base_empty = dir_is_empty(&paths.base_data);
    if !is_mounted(&paths.base_data)
        && !(paths.stash_data.exists() && (base_missing || base_empty))
    {
        return Ok(false);
    }
    if is_mounted(&paths.base_data) {
        unmount_target(&paths.base_data)?;
    }
    // Casos: (no base + stash) -> renombrar; (base vacía + stash) -> quitar base y renombrar.
    if paths.stash_data.is_dir() && !paths.base_data.exists() {
        std::fs::rename(&paths.stash_data, &paths.base_data)?;
    } else if paths.stash_data.is_dir() && dir_is_empty(&paths.base_data) {
        std::fs::remove_dir(&paths.base_data)?;
        std::fs::rename(&paths.stash_data, &paths.base_data)?;
    } else {
        anyhow::bail!("estado ambiguo, no toco nada (revisa a mano)");
    }
    clear_marker(storage, game_id, profile_name);
    Ok(true)
}

/// ¿El directorio existe y está vacío?
fn dir_is_empty(p: &Path) -> bool {
    p.is_dir()
        && std::fs::read_dir(p)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;

    fn setup() -> (Storage, String) {
        let root = PathBuf::from("/tmp/nf_snap_test");
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        let storage = Storage::with_root(root);
        let game_id = "skyrim_se".to_string();
        storage.ensure_layout(&game_id).unwrap();
        std::fs::create_dir_all(storage.mod_dir(&game_id, "a")).unwrap();
        std::fs::create_dir_all(storage.mod_dir(&game_id, "b")).unwrap();
        (storage, game_id)
    }

    #[test]
    fn stale_detects_reorder_subset_and_content_change() {
        let (storage, game_id) = setup();
        let snap = capture_snapshot(&storage, &game_id, &["a".into(), "b".into()]);

        // Sin cambios: fresco.
        assert!(!snapshot_stale(&storage, &game_id, &["a".into(), "b".into()], &snap));
        // Reorden: pendiente.
        assert!(snapshot_stale(&storage, &game_id, &["b".into(), "a".into()], &snap));
        // Subconjunto / desactivar: pendiente.
        assert!(snapshot_stale(&storage, &game_id, &["a".into()], &snap));
        // Nuevo contenido en un mod: pendiente. (Pausa para que el mtime
        // del dir avance: en relojes de grano grueso podría coincidir.)
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(storage.mod_dir(&game_id, "a").join("nuevo.esp"), "x").unwrap();
        assert!(snapshot_stale(&storage, &game_id, &["a".into(), "b".into()], &snap));

        std::fs::remove_dir_all("/tmp/nf_snap_test").unwrap();
    }
}

/// ¿Hay un resto colgado que necesita recuperación?
/// (A nivel instalación: el respaldo vive junto al Data, no por perfil.)
pub fn needs_recovery(
    storage: &Storage,
    game: &BethesdaGame,
    game_id: &str,
) -> bool {
    let Ok(settings) = Settings::load() else {
        return false;
    };
    let (install, _) = steam::resolve_install(
        settings.install_overrides.get(game_id).map(|p| p.as_path()),
        game.definition().install_dir_name,
    );
    let Some(install) = install else {
        return false;
    };
    let _ = storage;
    let paths = GamePaths::new(install, game);
    if is_mounted(&paths.base_data) {
        return true;
    }
    if !paths.stash_data.is_dir() {
        return false;
    }
    // Respaldo presente sin montaje: base ausente o base vacía (punto colgado).
    if !paths.base_data.exists() {
        return true;
    }
    dir_is_empty(&paths.base_data)
}

#[cfg(test)]
mod wrapper_tests {
    use super::is_launcher_wrapper;

    #[test]
    fn launcher_wrappers_are_not_the_game() {
        assert!(is_launcher_wrapper(
            "reaper SteamLaunch AppId=611670 -- \"/home/x/.local/share/northforge/northforge-steam-ask-skyrim_vr.sh\" %command% /p/proton waitforexitandrun /g/SkyrimVR.exe"
        ));
        assert!(is_launcher_wrapper(
            "/bin/bash /home/x/.local/share/northforge/northforge-steam-vr-skyrim_vr.sh /p/proton waitforexitandrun /g/SkyrimVR.exe"
        ));
        assert!(!is_launcher_wrapper("Z:\\mnt\\juegos\\SkyrimVR\\SkyrimVR.exe"));
        assert!(!is_launcher_wrapper("/usr/bin/wine /juegos/SkyrimVR/SkyrimVR.exe"));
    }

    #[test]
    fn empty_dir_detection() {
        let root = std::path::PathBuf::from("/tmp/nf_empty_test");
        let _ = std::fs::remove_dir_all(&root);
        assert!(!super::dir_is_empty(&root));
        std::fs::create_dir_all(&root).unwrap();
        assert!(super::dir_is_empty(&root));
        std::fs::write(root.join("x"), "1").unwrap();
        assert!(!super::dir_is_empty(&root));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
