pub mod bethesda;
pub mod conflicts;
pub mod data;
pub mod display;
pub mod fomod;
pub mod gamemount;
pub mod games;
pub mod ingest;
pub mod inis;
pub mod launch;
pub mod log;
pub mod overlay;
pub mod settings;
pub mod storage;
pub mod steam;
pub mod tools;
pub mod vcredist;
pub mod version;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use data::{ModMetadata, Profile};
use games::{BethesdaGame, GameAdapter};
use gamemount::ActiveMount;
use overlay::{is_mounted, OverlayConfig};
use storage::Storage;
use tauri::Manager;

pub const PROFILE_NAME: &str = "default";

// Referencias al frontend: obligan a Cargo a recompilar (y re-embeber los
// assets de Tauri) ante cualquier cambio en ui/. Sin esto, un build tras
// tocar solo JS/CSS/HTML puede reutilizar el frontend anterior.
#[allow(dead_code)]
const _UI: (&str, &str, &str) = (
    include_str!("../ui/index.html"),
    include_str!("../ui/styles.css"),
    include_str!("../ui/app.js"),
);

/// Estado global compartido con la UI (protegido por Mutex).
pub struct AppState {
    pub storage: Storage,
    pub game_id: String,
    pub profile_name: String,
    pub mount: Option<ActiveMount>,
}

impl AppState {
    /// Ruta del perfil actual.
    pub fn ppath(&self) -> PathBuf {
        self.storage.profile_path(&self.game_id, &self.profile_name)
    }

    pub fn load() -> anyhow::Result<Self> {
        // Barrer stagings abandonados (wizards cerrados a medias, etc.).
        let swept = Storage::sweep_stagings();
        if swept > 0 {
            tracing::info!("{swept} staging(s) abandonados limpiados");
        }
        let settings = settings::Settings::load()?;
        let storage = Storage::new(settings.mods_root);
        // Migrar perfiles antiguos al orden completo (una vez).
        migrate_profiles(&storage);
        // Juego actual: el último usado (si es válido) o el primero soportado.
        let game_id = if BethesdaGame::by_id(&settings.last_game).is_ok() {
            settings.last_game.clone()
        } else {
            games::supported_game_ids()[0].to_string()
        };
        storage.ensure_layout(&game_id)?;
        // Migrar layout suelto a homes por perfil (una vez).
        storage.migrate_profile_dirs(&game_id)?;
        // Perfil actual: último usado o default.
        let mut profile_name = settings
            .last_profile
            .get(&game_id)
            .cloned()
            .unwrap_or_else(|| PROFILE_NAME.to_string());
        if !Storage::valid_profile_name(&profile_name)
            || !storage.profile_path(&game_id, &profile_name).is_file()
        {
            profile_name = PROFILE_NAME.to_string();
        }
        storage.ensure_profile(&game_id, &profile_name)?;
        // Perfil por defecto si no existe.
        let ppath = storage.profile_path(&game_id, &profile_name);
        if !ppath.is_file() {
            Profile {
                name: profile_name.clone(),
                game_id: game_id.clone(),
                active_mods: Vec::new(),
                last_full_order: Vec::new(),
                disabled_plugins: Vec::new(),
                plugin_order: Vec::new(),
            }
            .save(&ppath)?;
        }
        Ok(Self {
            storage,
            game_id,
            profile_name,
            mount: None,
        })
    }

    pub fn game(&self) -> anyhow::Result<BethesdaGame> {
        BethesdaGame::by_id(&self.game_id)
    }

    pub fn load_profile(&self) -> anyhow::Result<Profile> {
        Profile::load(&self.ppath())
    }

    pub fn save_profile(&self, active_mods: Vec<String>) -> anyhow::Result<Profile> {
        let p = Profile {
            name: self.profile_name.clone(),
            game_id: self.game_id.clone(),
            active_mods,
            last_full_order: Vec::new(),
            disabled_plugins: Vec::new(),
            plugin_order: Vec::new(),
        };
        p.save(&self.ppath())?;
        Ok(p)
    }

    /// Guarda el perfil normalizando contra lo instalado:
    /// - `reorder=true` (DnD): `ids` es el ORDEN COMPLETO (activos y
    ///   desactivados); `active_mods` se deriva como subsecuencia habilitada.
    /// - `reorder=false` (toggles): `ids` es el CONJUNTO habilitado; el orden
    ///   lo manda `last_full_order` (desactivar no mueve de sitio).
    pub fn update_profile(&self, ids: Vec<String>, reorder: bool) -> anyhow::Result<Profile> {
        let installed = installed_ids(&self.storage, &self.game_id);
        let current = self.load_profile().unwrap_or(Profile {
            name: self.profile_name.clone(),
            game_id: self.game_id.clone(),
            active_mods: Vec::new(),
            last_full_order: Vec::new(),
            disabled_plugins: Vec::new(),
            plugin_order: Vec::new(),
        });
        let (new_active, full) = if reorder {
            crate::data::apply_full_order(
                ids,
                &installed,
                &current.last_full_order,
                &current.active_mods,
            )
        } else {
            crate::data::apply_membership(ids, &installed, &current.last_full_order)
        };
        let p = Profile {
            name: self.profile_name.clone(),
            game_id: self.game_id.clone(),
            active_mods: new_active,
            last_full_order: full,
            // Los plugins apagados y el orden de plugins sobreviven a reordenes y toggles.
            disabled_plugins: current.disabled_plugins.clone(),
            plugin_order: current.plugin_order.clone(),
        };
        p.save(&self.ppath())?;
        Ok(p)
    }
}

/// IDs instalados (directorios en mods/), ordenados.
pub fn installed_ids(storage: &Storage, game_id: &str) -> Vec<String> {
    let mods_dir = storage.mods_dir(game_id);
    let mut ids: Vec<String> = std::fs::read_dir(&mods_dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    ids
}

/// Migración una vez: perfiles antiguos sin `last_full_order` lo siembran
/// con (activos en su orden + resto alfabético) y se guardan.
pub fn migrate_profiles(storage: &Storage) {
    for game_id in games::supported_game_ids() {
        let dir = storage.profiles_dir(game_id);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.filter_map(|e| e.ok()) {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            let Ok(mut profile) = Profile::load(&p) else {
                continue;
            };
            if !profile.last_full_order.is_empty() {
                continue;
            }
            let installed = installed_ids(storage, game_id);
            profile.last_full_order =
                crate::data::seed_full_order(&profile.active_mods, &installed);
            if profile.save(&p).is_ok() {
                tracing::info!("perfil migrado con orden completo: {}", p.display());
            }
        }
    }
}

// ---------- DTOs ----------

#[derive(Debug, Clone, serde::Serialize)]
pub struct ModEntry {
    pub id: String,
    /// Nombre efectivo (alias si el usuario definió uno).
    pub name: String,
    pub version: String,
    pub active: bool,
    /// true si `name` es un alias (el original sigue en `id`/mod.json).
    pub aliased: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct GameEntryDto {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Overview {
    pub game_id: String,
    pub games: Vec<GameEntryDto>,
    pub mods_root: String,
    pub steam_roots: Vec<String>,
    pub install_dir: Option<String>,
    pub install_source: String,
    pub prefix_dir: Option<String>,
    pub prefix_source: String,
    pub suggested_data_dir: Option<String>,
    pub mounted: bool,
    pub mount_target: Option<String>,
    pub mount_kind: Option<String>,
    /// Montado pero con cambios pendientes (perfil o mods mutados tras montar).
    pub mount_stale: bool,
    pub needs_recovery: bool,
    pub skse_installed: bool,
    /// Nombre del loader del script extender (p.ej. `skse64_loader.exe`).
    pub skse_loader: String,
    pub launch_via: String,
    pub profile: String,
    pub profiles: Vec<String>,
}

// ---------- Comandos ----------

fn lock<'a>(state: &'a tauri::State<'_, Mutex<AppState>>) -> Result<std::sync::MutexGuard<'a, AppState>, String> {
    state.lock().map_err(|e| format!("estado bloqueado: {e}"))
}

/// Registra el desenlace de un comando: éxito resumido, error completo.
/// (Para resultados grandes se registra un resumen manual en cada comando.)
fn log_cmd<T: std::fmt::Debug, E: std::fmt::Display>(cmd: &str, detail: &str, r: &Result<T, E>) {
    match r {
        Ok(v) => tracing::info!("{cmd} ok [{detail}] -> {v:?}"),
        Err(e) => tracing::warn!("{cmd} ERROR [{detail}]: {e}"),
    }
}

/// Si hay overlay montado, lo desmonta+restaura automáticamente antes de
/// mutar mods/perfil. Falla si el juego corre (sería romper la partida).
/// Devuelve true si desmontó algo.
fn auto_unmount_if_mounted(s: &mut std::sync::MutexGuard<'_, AppState>) -> Result<bool, String> {
    if s.mount.is_none() {
        return Ok(false);
    }
    let game = s.game().map_err(|e| e.to_string())?;
    if gamemount::game_running(&game) {
        return Err(format!(
            "{} sigue corriendo: ciérralo antes de cambiar mods",
            game.definition().exe_names.join(", ")
        ));
    }
    let mount = s.mount.take().expect("hay mount (chequeado arriba)");
    let (storage, game_id, profile) =
        (s.storage.clone(), s.game_id.clone(), s.profile_name.clone());
    gamemount::unmount_active(&storage, &game_id, &profile, mount)
        .map_err(|e| format!("{e:#}"))?;
    tracing::info!("auto-unmount antes de mutar [{game_id}]");
    Ok(true)
}

#[tauri::command]
fn get_overview(state: tauri::State<'_, Mutex<AppState>>) -> Result<Overview, String> {
    let s = lock(&state)?;
    let game = s.game().map_err(|e| e.to_string())?;
    let def = game.definition();
    let settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    let (install, install_source) = steam::resolve_install(
        settings.install_overrides.get(&s.game_id).map(|p| p.as_path()),
        def.install_dir_name,
    );
    let (prefix, prefix_source) = steam::resolve_prefix(
        settings.prefix_overrides.get(&s.game_id).map(|p| p.as_path()),
        def.steam_app_id,
    );
    let suggested_data_dir = install.as_ref().map(|d| d.join(def.data_rel_path));
    let skse_installed = install
        .as_ref()
        .and_then(|d| launch::skse_loader_path(d, &game))
        .is_some();
    // Montaje propio, externo (CLI/otra instancia con marcador vivo) o nada.
    // El marcador vive en la casa del perfil actual.
    let prof_c = s.profile_name.clone();
    let (mounted, mount_target, mount_kind) = match &s.mount {
        Some(m) => (
            m.is_live(),
            Some(m.target().to_string_lossy().into_owned()),
            Some(m.kind().to_string()),
        ),
        None => match gamemount::read_marker(&s.storage, &s.game_id, &prof_c) {
            Some(mk) if gamemount::pid_alive(mk.pid) && is_mounted(&mk.target) => (
                true,
                Some(mk.target.to_string_lossy().into_owned()),
                Some("external".to_string()),
            ),
            _ => (false, None, None),
        },
    };
    let needs_recovery = if mounted {
        false
    } else {
        gamemount::needs_recovery(&s.storage, &game, &s.game_id)
    };
    Ok(Overview {
        game_id: s.game_id.clone(),
        games: games::supported_games()
            .iter()
            .map(|g| GameEntryDto {
                id: g.id.to_string(),
                name: g.display_name.to_string(),
            })
            .collect(),
        mods_root: s.storage.root.to_string_lossy().into_owned(),
        steam_roots: steam::steam_roots()
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        install_dir: install.map(|p| p.to_string_lossy().into_owned()),
        install_source: install_source.into(),
        prefix_dir: prefix.map(|p| p.to_string_lossy().into_owned()),
        prefix_source: prefix_source.into(),
        suggested_data_dir: suggested_data_dir.map(|p| p.to_string_lossy().into_owned()),
        mounted,
        mount_target,
        mount_kind,
        mount_stale: if mounted {
            let current = s
                .load_profile()
                .map(|p| p.active_mods)
                .unwrap_or_default();
            match gamemount::read_marker(&s.storage, &s.game_id, &prof_c) {
                Some(mk) => {
                    gamemount::snapshot_stale(&s.storage, &s.game_id, &current, &mk.snapshot)
                }
                // Montado sin snapshot (versión vieja): trátalo como pendiente.
                None => true,
            }
        } else {
            false
        },
        needs_recovery,
        skse_installed,
        skse_loader: def.skse_loader.to_string(),
        launch_via: settings.launch_via.clone(),
        profile: prof_c,
        profiles: s.storage.list_profiles(&s.game_id),
    })
}

/// Selector de carpeta nativo (kdialog/zenity primero, plugin de fallback).
#[tauri::command]
async fn pick_folder(app: tauri::AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(p) = native_pick_folder() {
            return Ok(Some(p));
        }
        use tauri_plugin_dialog::DialogExt;
        Ok(app
            .dialog()
            .file()
            .blocking_pick_folder()
            .and_then(|p| p.as_path().map(|x| x.to_string_lossy().into_owned())))
    })
    .await
    .map_err(|e| format!("diálogo: {e}"))?
}

fn native_pick_folder() -> Option<String> {
    let home = dirs::home_dir().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
    let out = std::process::Command::new("kdialog")
        .args(["--getexistingdirectory", &home, "--title", "Elegir carpeta"])
        .output();
    if let Ok(o) = out {
        if o.status.success() {
            let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if !p.is_empty() && std::path::Path::new(&p).is_dir() {
                return Some(p);
            }
            return None;
        }
    }
    let out = std::process::Command::new("zenity")
        .args(["--file-selection", "--directory", "--title=Elegir carpeta"])
        .output();
    if let Ok(o) = out {
        if o.status.success() {
            let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if !p.is_empty() && std::path::Path::new(&p).is_dir() {
                return Some(p);
            }
        }
    }
    None
}

/// Fija o limpia (`path: null`) el override manual de `install` o `prefix`.
#[tauri::command]
fn set_path_override(
    _state: tauri::State<'_, Mutex<AppState>>,
    game_id: String,
    kind: String,
    path: Option<String>,
) -> Result<(), String> {
    BethesdaGame::by_id(&game_id).map_err(|e| e.to_string())?;
    let mut settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    let map = match kind.as_str() {
        "install" => &mut settings.install_overrides,
        "prefix" => &mut settings.prefix_overrides,
        other => return Err(format!("kind inválido: {other} (install|prefix)")),
    };
    match path {
        Some(p) => {
            let pb = PathBuf::from(&p);
            if !pb.is_dir() {
                return Err(format!("no es un directorio: {p}"));
            }
            map.insert(game_id, pb);
        }
        None => {
            map.remove(&game_id);
        }
    }
    settings.save().map_err(|e| format!("{e:#}"))?;
    Ok(())
}

#[tauri::command]
fn list_mods(state: tauri::State<'_, Mutex<AppState>>) -> Result<Vec<ModEntry>, String> {
    let s = lock(&state)?;
    let profile = s.load_profile().map_err(|e| e.to_string())?;
    let mods_dir = s.storage.mods_dir(&s.game_id);

    // Todos los instalados (con o sin mod.json).
    let mut installed: Vec<ModMetadata> = Vec::new();
    if mods_dir.is_dir() {
        let mut ids: Vec<String> = std::fs::read_dir(&mods_dir)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        ids.sort();
        for id in ids {
            let dir = s.storage.mod_dir(&s.game_id, &id);
            match ModMetadata::load(&dir) {
                Ok(m) => installed.push(m),
                Err(_) => installed.push(ModMetadata {
                    id: id.clone(),
                    name: id,
                    version: String::new(),
                    author: None,
                    display_name: None,
                }),
            }
        }
    }

    // Orden de la lista = `last_full_order`: activos y desactivados
    // intercalados, así desactivar NO manda el mod al fondo. Los perfiles
    // viejos sin orden completo se siembran; los no listados van al final.
    // `name` es el efectivo (alias si hay).
    let all_ids: Vec<String> = installed.iter().map(|m| m.id.clone()).collect();
    let mut full = if profile.last_full_order.is_empty() {
        crate::data::seed_full_order(&profile.active_mods, &all_ids)
    } else {
        profile.last_full_order.clone()
    };
    for id in &all_ids {
        if !full.contains(id) {
            full.push(id.clone());
        }
    }
    let mut out = Vec::new();
    for id in &full {
        if let Some(m) = installed.iter().find(|m| &m.id == id) {
            out.push(ModEntry {
                id: m.id.clone(),
                name: m.effective_name().to_string(),
                version: m.version.clone(),
                active: profile.active_mods.contains(id),
                aliased: m.display_name.as_ref().map(|a| !a.trim().is_empty()).unwrap_or(false),
            });
        }
    }
    Ok(out)
}

/// ¿Existe ya un mod con ese id? (para avisar duplicados antes de ingerir).
#[tauri::command]
fn mod_exists(state: tauri::State<'_, Mutex<AppState>>, mod_id: String) -> Result<bool, String> {
    let s = lock(&state)?;
    Ok(s.storage.mod_dir(&s.game_id, &mod_id).is_dir())
}

/// Fija o limpia el alias visible de un mod (el id/carpeta no cambian).
#[tauri::command]
fn rename_mod(
    state: tauri::State<'_, Mutex<AppState>>,
    id: String,
    alias: Option<String>,
) -> Result<String, String> {
    if !Storage::valid_mod_id(&id) {
        return Err(format!("id de mod inválido: {id}"));
    }
    let mut s = lock(&state)?;
    auto_unmount_if_mounted(&mut s)?;
    let dir = s.storage.mod_dir(&s.game_id, &id);
    let mut meta = ModMetadata::load(&dir).map_err(|e| format!("{e:#}"))?;
    meta.display_name = alias.map(|a| a.trim().to_string()).filter(|a| !a.is_empty());
    meta.save(&dir).map_err(|e| format!("{e:#}"))?;
    let effective = meta.effective_name().to_string();
    tracing::info!("rename_mod [{}] {id} -> alias {effective:?}", s.game_id);
    Ok(effective)
}

/// Fija manualmente la versión mostrada de un mod.
#[tauri::command]
fn set_mod_version(
    state: tauri::State<'_, Mutex<AppState>>,
    id: String,
    version: String,
) -> Result<String, String> {
    if !Storage::valid_mod_id(&id) {
        return Err(format!("id de mod inválido: {id}"));
    }
    let s = lock(&state)?;
    let dir = s.storage.mod_dir(&s.game_id, &id);
    if !dir.is_dir() {
        return Err(format!("mod no instalado: {id}"));
    }
    let mut meta = ModMetadata::load(&dir).map_err(|e| format!("{e:#}"))?;
    let v = version.trim().to_string();
    meta.version = if v.is_empty() { "1.0".into() } else { v };
    meta.save(&dir).map_err(|e| format!("{e:#}"))?;
    tracing::info!("set_mod_version [{}] {id} -> {}", s.game_id, meta.version);
    Ok(meta.version)
}

/// Rellena la versión de los mods que siguen en el valor por defecto ("1.0")
/// usando el id (nombre de archivo Nexus), las descargas emparejadas y el
/// `meta.ini` del mod. Devuelve cuántos mods se actualizaron.
#[tauri::command]
fn redetect_mod_versions(state: tauri::State<'_, Mutex<AppState>>) -> Result<usize, String> {
    let s = lock(&state)?;
    let game_id = s.game_id.clone();
    let mods_dir = s.storage.mods_dir(&game_id);
    let downloads = s.storage.downloads_dir(&game_id);
    let downloads = downloads.is_dir().then_some(downloads.as_path());
    let mut changed = 0usize;
    if mods_dir.is_dir() {
        let entries = std::fs::read_dir(&mods_dir).map_err(|e| e.to_string())?;
        for e in entries.flatten() {
            if !e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let id = e.file_name().to_string_lossy().into_owned();
            let dir = e.path();
            let Ok(mut meta) = ModMetadata::load(&dir) else {
                continue;
            };
            let cur = meta.version.trim();
            if !cur.is_empty() && cur != "1.0" {
                continue;
            }
            if let Some(v) = crate::version::detect_installed(&id, &dir, downloads) {
                let v = v.trim().to_string();
                if !v.is_empty() && v != meta.version {
                    meta.version = v;
                    meta.save(&dir).map_err(|e| format!("{e:#}"))?;
                    changed += 1;
                }
            }
        }
    }
    tracing::info!("redetect_mod_versions [{game_id}]: {changed} mods actualizados");
    Ok(changed)
}

/// Reordena la lista COMPLETA de mods (activos y desactivados). El orden de
/// carga (`active_mods`) se deriva como la subsecuencia habilitada.
#[tauri::command]
fn set_full_order(state: tauri::State<'_, Mutex<AppState>>, ids: Vec<String>) -> Result<(), String> {
    let mut s = lock(&state)?;
    auto_unmount_if_mounted(&mut s)?;
    for id in &ids {
        if !Storage::valid_mod_id(id) {
            return Err(format!("id de mod inválido: {id}"));
        }
        let d = s.storage.mod_dir(&s.game_id, id);
        if !d.is_dir() {
            return Err(format!("mod no instalado: {id}"));
        }
    }
    let n = ids.len();
    s.update_profile(ids, true).map_err(|e| format!("{e:#}"))?;
    tracing::info!("set_full_order [{}]: {} mods", s.game_id, n);
    Ok(())
}

#[tauri::command]
fn set_active(state: tauri::State<'_, Mutex<AppState>>, id: String, active: bool) -> Result<(), String> {
    if !Storage::valid_mod_id(&id) {
        return Err(format!("id de mod inválido: {id}"));
    }
    let mut s = lock(&state)?;
    auto_unmount_if_mounted(&mut s)?;
    let id_c = id.clone();
    let mut profile = s.load_profile().map_err(|e| e.to_string())?;
    if active {
        let d = s.storage.mod_dir(&s.game_id, &id);
        if !d.is_dir() {
            return Err(format!("mod no instalado: {id}"));
        }
        if !profile.active_mods.contains(&id) {
            profile.active_mods.push(id);
        }
    } else {
        profile.active_mods.retain(|m| m != &id);
    }
    s.update_profile(profile.active_mods, false).map_err(|e| format!("{e:#}"))?;
    tracing::info!("set_active [{}] {id_c} -> {active}", s.game_id);
    Ok(())
}

#[tauri::command]
fn set_all_active(state: tauri::State<'_, Mutex<AppState>>, active: bool) -> Result<usize, String> {
    let mut s = lock(&state)?;
    auto_unmount_if_mounted(&mut s)?;
    if !active {
        s.update_profile(Vec::new(), false).map_err(|e| format!("{e:#}"))?;
        return Ok(0);
    }
    let mods_dir = s.storage.mods_dir(&s.game_id);
    let mut ids: Vec<String> = Vec::new();
    if mods_dir.is_dir() {
        let mut entries: Vec<String> = std::fs::read_dir(&mods_dir)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        ids = entries;
    }
    // membership=false: se activan en el orden recordado, no alfabético.
    let p = s.update_profile(ids, false).map_err(|e| format!("{e:#}"))?;
    Ok(p.active_mods.len())
}

/// Elimina un mod del disco y del perfil (núcleo testeable; el comando
/// añade el chequeo de overlay montado).
pub fn remove_installed_mod(
    storage: &Storage,
    game_id: &str,
    profile_name: &str,
    id: &str,
) -> Result<(), String> {
    if !Storage::valid_mod_id(id) {
        return Err(format!("id de mod inválido: {id}"));
    }
    let dir = storage.mod_dir(game_id, id);
    if !dir.is_dir() {
        return Err(format!("mod no instalado: {id}"));
    }
    std::fs::remove_dir_all(&dir).map_err(|e| format!("borrar {}: {e}", dir.display()))?;
    let ppath = storage.profile_path(game_id, profile_name);
    if ppath.is_file() {
        let mut profile = Profile::load(&ppath).map_err(|e| e.to_string())?;
        profile.active_mods.retain(|m| m != id);
        profile.last_full_order.retain(|m| m != id);
        profile.save(&ppath).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Elimina un mod del disco y del perfil. Si hay overlay, lo desmonta antes.
#[tauri::command]
fn remove_mod(state: tauri::State<'_, Mutex<AppState>>, id: String) -> Result<(), String> {
    let mut s = lock(&state)?;
    auto_unmount_if_mounted(&mut s)?;
    let r = remove_installed_mod(&s.storage, &s.game_id.clone(), &s.profile_name.clone(), &id);
    log_cmd("remove_mod", &id, &r);
    r
}

/// Elimina varios mods del disco y del perfil (un solo desmontaje).
#[tauri::command]
fn remove_mods(state: tauri::State<'_, Mutex<AppState>>, ids: Vec<String>) -> Result<usize, String> {
    let mut s = lock(&state)?;
    for id in &ids {
        if !Storage::valid_mod_id(id) {
            return Err(format!("id de mod inválido: {id}"));
        }
        if !s.storage.mod_dir(&s.game_id, id).is_dir() {
            return Err(format!("mod no instalado: {id}"));
        }
    }
    if ids.is_empty() {
        return Ok(0);
    }
    auto_unmount_if_mounted(&mut s)?;
    let game_id = s.game_id.clone();
    let profile_name = s.profile_name.clone();
    let mut removed = 0usize;
    for id in &ids {
        remove_installed_mod(&s.storage, &game_id, &profile_name, id)?;
        removed += 1;
    }
    tracing::info!("remove_mods [{game_id}]: {removed} mods eliminados");
    Ok(removed)
}

/// Activa o desactiva varios mods a la vez conservando su orden relativo.
#[tauri::command]
fn set_mods_active(
    state: tauri::State<'_, Mutex<AppState>>,
    ids: Vec<String>,
    active: bool,
) -> Result<usize, String> {
    for id in &ids {
        if !Storage::valid_mod_id(id) {
            return Err(format!("id de mod inválido: {id}"));
        }
    }
    let mut s = lock(&state)?;
    auto_unmount_if_mounted(&mut s)?;
    let current = s.load_profile().map_err(|e| e.to_string())?;
    let mut enabled: Vec<String> = current.active_mods.clone();
    if active {
        for id in &ids {
            if !s.storage.mod_dir(&s.game_id, id).is_dir() {
                return Err(format!("mod no instalado: {id}"));
            }
            if !enabled.contains(id) {
                enabled.push(id.clone());
            }
        }
    } else {
        enabled.retain(|m| !ids.contains(m));
    }
    let p = s.update_profile(enabled, false).map_err(|e| format!("{e:#}"))?;
    tracing::info!("set_mods_active [{}] {} mods -> {active}", s.game_id, ids.len());
    Ok(p.active_mods.len())
}

#[tauri::command]
fn switch_game(state: tauri::State<'_, Mutex<AppState>>, game_id: String) -> Result<(), String> {
    let game = BethesdaGame::by_id(&game_id).map_err(|e| e.to_string())?;
    let mut s = lock(&state)?;
    // Desmonta solo si hay overlay (falla si el juego corre).
    auto_unmount_if_mounted(&mut s)?;
    let gid = game.definition().id;
    s.storage.ensure_layout(gid).map_err(|e| e.to_string())?;
    s.storage.migrate_profile_dirs(gid).map_err(|e| format!("{e:#}"))?;
    s.game_id = gid.to_string();
    // Perfil: último usado o default (creándolo si falta).
    let mut settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    // Recordar el juego para la próxima sesión.
    if settings.last_game != gid {
        settings.last_game = gid.to_string();
        settings.save().map_err(|e| format!("{e:#}"))?;
    }
    let mut profile = settings.last_profile.get(gid).cloned().unwrap_or_else(|| PROFILE_NAME.to_string());
    if !Storage::valid_profile_name(&profile)
        || !s.storage.profile_path(gid, &profile).is_file()
    {
        profile = PROFILE_NAME.to_string();
    }
    s.storage.ensure_profile(gid, &profile).map_err(|e| format!("{e:#}"))?;
    let ppath = s.storage.profile_path(gid, &profile);
    if !ppath.is_file() {
        Profile {
            name: profile.clone(),
            game_id: gid.into(),
            active_mods: Vec::new(),
            last_full_order: Vec::new(),
            disabled_plugins: Vec::new(),
            plugin_order: Vec::new(),
        }
        .save(&ppath)
        .map_err(|e| e.to_string())?;
    }
    s.profile_name = profile;
    Ok(())
}

/// Lista los perfiles del juego actual.
#[tauri::command]
fn list_profiles(state: tauri::State<'_, Mutex<AppState>>) -> Result<Vec<String>, String> {
    let s = lock(&state)?;
    let mut ps = s.storage.list_profiles(&s.game_id);
    if !ps.contains(&s.profile_name) {
        ps.push(s.profile_name.clone());
        ps.sort();
    }
    Ok(ps)
}

/// Crea un perfil (vacío o clonando el actual). No cambia al nuevo.
#[tauri::command]
fn create_profile(
    state: tauri::State<'_, Mutex<AppState>>,
    name: String,
    clone_current: bool,
) -> Result<(), String> {
    let name = name.trim().to_string();
    if !Storage::valid_profile_name(&name) {
        return Err("nombre de perfil inválido".into());
    }
    let s = lock(&state)?;
    if s.storage.profile_path(&s.game_id, &name).is_file() {
        return Err(format!("el perfil {name} ya existe"));
    }
    s.storage.ensure_profile(&s.game_id, &name).map_err(|e| format!("{e:#}"))?;
    if clone_current {
        let cur = s.load_profile().map_err(|e| e.to_string())?;
        Profile {
            name: name.clone(),
            game_id: s.game_id.clone(),
            active_mods: cur.active_mods,
            last_full_order: cur.last_full_order,
            disabled_plugins: cur.disabled_plugins,
            plugin_order: cur.plugin_order,
        }
        .save(&s.storage.profile_path(&s.game_id, &name))
        .map_err(|e| e.to_string())?;
    } else {
        Profile {
            name: name.clone(),
            game_id: s.game_id.clone(),
            active_mods: Vec::new(),
            last_full_order: Vec::new(),
            disabled_plugins: Vec::new(),
            plugin_order: Vec::new(),
        }
        .save(&s.storage.profile_path(&s.game_id, &name))
        .map_err(|e| e.to_string())?;
    }
    tracing::info!("perfil creado [{}]: {name}", s.game_id);
    Ok(())
}

/// Cambia al perfil indicado (con swap de INIs/saves). Exige sin overlay
/// (auto-desmonta si el juego no corre).
#[tauri::command]
fn switch_profile(state: tauri::State<'_, Mutex<AppState>>, name: String) -> Result<String, String> {
    let name = name.trim().to_string();
    if !Storage::valid_profile_name(&name) {
        return Err("nombre de perfil inválido".into());
    }
    let mut s = lock(&state)?;
    if name == s.profile_name {
        return Ok("ya estás en ese perfil".into());
    }
    if !s.storage.profile_path(&s.game_id, &name).is_file() {
        return Err(format!("el perfil {name} no existe"));
    }
    auto_unmount_if_mounted(&mut s)?;
    let game = s.game().map_err(|e| e.to_string())?;
    let game_id = s.game_id.clone();
    let from = s.profile_name.clone();
    s.storage.ensure_profile(&game_id, &name).map_err(|e| format!("{e:#}"))?;

    // INIs/saves: guardar lo actual, restaurar lo del nuevo (best-effort).
    let settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    let (prefix, _) = steam::resolve_prefix(
        settings.prefix_overrides.get(&game_id).map(|p| p.as_path()),
        game.definition().steam_app_id,
    );
    let rep = inis::swap_profile_docs(
        &s.storage,
        &game,
        &game_id,
        &from,
        &name,
        prefix.as_deref(),
        settings.sync_saves,
    )
    .map_err(|e| format!("{e:#}"))?;
    let mut settings = settings;
    settings.last_profile.insert(game_id.clone(), name.clone());
    settings.save().map_err(|e| format!("{e:#}"))?;
    s.profile_name = name.clone();
    Ok(format!(
        "perfil {name} (inis: {}/{} saves: {})",
        rep.inis_saved, rep.inis_restored, rep.saves_moved
    ))
}

/// Elimina la casa de un perfil del disco (núcleo testeable; el comando
/// añade los chequeos de perfil actual y overlay montado).
pub fn remove_profile_home(
    storage: &Storage,
    game_id: &str,
    name: &str,
) -> Result<(), String> {
    if !Storage::valid_profile_name(name) {
        return Err("nombre de perfil inválido".into());
    }
    let home = storage.profile_home(game_id, name);
    if !home.is_dir() {
        return Err(format!("el perfil {name} no existe"));
    }
    std::fs::remove_dir_all(&home).map_err(|e| e.to_string())?;
    Ok(())
}

/// Elimina un perfil (no el actual, no con overlay). Borra su casa entera.
#[tauri::command]
fn delete_profile(state: tauri::State<'_, Mutex<AppState>>, name: String) -> Result<(), String> {
    let mut s = lock(&state)?;
    if name == s.profile_name {
        return Err("cambia a otro perfil antes de eliminarlo".into());
    }
    auto_unmount_if_mounted(&mut s)?;
    let r = remove_profile_home(&s.storage, &s.game_id.clone(), &name);
    if r.is_ok() {
        tracing::info!("perfil eliminado [{}]: {name}", s.game_id);
    }
    r
}

#[tauri::command]
async fn ingest_mod(
    state: tauri::State<'_, Mutex<AppState>>,
    archive: String,
    mod_id: String,
    name: String,
    version: String,
) -> Result<ModMetadata, String> {
    let (storage, game_id) = {
        let mut s = lock(&state)?;
        auto_unmount_if_mounted(&mut s)?;
        (s.storage.clone(), s.game_id.clone())
    };
    let archive_c = archive.clone();
    let mid_c = mod_id.clone();
    let r = tauri::async_runtime::spawn_blocking(move || {
        ingest::ingest_archive(&storage, &game_id, &mod_id, &name, &version, &std::path::PathBuf::from(archive))
            .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| format!("tarea de ingesta: {e}"))?;
    log_cmd("ingest_mod", &format!("{archive_c} -> {mid_c}"), &r);
    r
}

/// Diálogo nativo para elegir un .zip/.7z/.rar: kdialog (KDE/Dolphin)
/// primero, zenity después, y el plugin Tauri como fallback.
#[tauri::command]
async fn pick_archive_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(p) = native_pick_file() {
            return Ok(Some(p));
        }
        use tauri_plugin_dialog::DialogExt;
        Ok(app
            .dialog()
            .file()
            .add_filter("Mods", &["zip", "7z", "rar"])
            .blocking_pick_file()
            .and_then(|p| p.as_path().map(|x| x.to_string_lossy().into_owned())))
    })
    .await
    .map_err(|e| format!("diálogo: {e}"))?
}

/// Selector de archivos del escritorio (kdialog/zenity) o `None` si no hay.
fn native_pick_file() -> Option<String> {
    let home = dirs::home_dir().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
    // kdialog: aspecto 100% Dolphin en KDE.
    let out = std::process::Command::new("kdialog")
        .args([
            "--getopenfilename",
            &home,
            "Mods (*.zip *.7z *.rar)",
            "--title",
            "Seleccionar mod",
        ])
        .output();
    if let Ok(o) = out {
        if o.status.success() {
            let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if !p.is_empty() && std::path::Path::new(&p).is_file() {
                return Some(p);
            }
            return None; // cancelado
        }
    }
    let out = std::process::Command::new("zenity")
        .args([
            "--file-selection",
            "--title=Seleccionar mod",
            "--file-filter=Mods | *.zip *.7z *.rar",
        ])
        .output();
    if let Ok(o) = out {
        if o.status.success() {
            let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if !p.is_empty() && std::path::Path::new(&p).is_file() {
                return Some(p);
            }
        }
    }
    None
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SyncStatus {
    pub synced: bool,
    pub expected: usize,
    pub found: usize,
    pub detail: String,
}

/// Núcleo de `sync_status`, reutilizable desde CLI.
pub fn check_sync(
    storage: &Storage,
    game: &BethesdaGame,
    game_id: &str,
    profile_name: &str,
) -> Result<SyncStatus, String> {
    let profile = Profile::load(&storage.profile_path(game_id, profile_name))
        .map_err(|e| format!("{e:#}"))?;
    let lower_dirs = storage.resolve_lowerdirs(game_id, &profile.active_mods);
    let expected = bethesda::scan_plugins(&lower_dirs, game, &profile.disabled_plugins, &profile.plugin_order);
    let settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    let (prefix, _) = steam::resolve_prefix(
        settings.prefix_overrides.get(game_id).map(|p| p.as_path()),
        game.definition().steam_app_id,
    );
    let Some(prefix) = prefix else {
        return Ok(SyncStatus {
            synced: false,
            expected: expected.len(),
            found: 0,
            detail: "sin prefix Proton (lanza el juego una vez en Steam)".into(),
        });
    };
    let dest = bethesda::plugins_txt_path(&prefix, game);
    let raw = std::fs::read_to_string(&dest).unwrap_or_default();
    let found: Vec<String> = raw
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with('*'))
        .map(|l| l[1..].trim().to_ascii_lowercase())
        .collect();
    let want: Vec<String> = expected.iter().map(|p| p.to_ascii_lowercase()).collect();
    let synced = found == want;
    let detail = if synced {
        format!("{} plugins al día", want.len())
    } else {
        format!("perfil: {} plugins, plugins.txt: {}", want.len(), found.len())
    };
    Ok(SyncStatus {
        synced,
        expected: want.len(),
        found: found.len(),
        detail,
    })
}

/// Compara el perfil activo con el `plugins.txt` del prefix (ignora
/// comentarios y casing). `synced=false` si falta prefix o difieren.
#[tauri::command]
fn sync_status(state: tauri::State<'_, Mutex<AppState>>) -> Result<SyncStatus, String> {
    let s = lock(&state)?;
    let game = s.game().map_err(|e| e.to_string())?;
    check_sync(&s.storage, &game, &s.game_id, &s.profile_name)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SyncResult {
    pub path: String,
    pub count: usize,
}

#[tauri::command]
async fn sync_plugins_cmd(state: tauri::State<'_, Mutex<AppState>>) -> Result<SyncResult, String> {
    let (storage, game, profile) = {
        let s = lock(&state)?;
        (
            s.storage.clone(),
            s.game().map_err(|e| e.to_string())?,
            s.profile_name.clone(),
        )
    };
    let r = tauri::async_runtime::spawn_blocking(move || {
        let game_id = game.definition().id.to_string();
        let ppath = storage.profile_path(&game_id, &profile);
        let profile = Profile::load(&ppath).map_err(|e| format!("{e:#}"))?;
        let lower_dirs = storage.resolve_lowerdirs(&game_id, &profile.active_mods);
        let plugins = bethesda::scan_plugins(&lower_dirs, &game, &profile.disabled_plugins, &profile.plugin_order);
        let settings =
            settings::Settings::load().map_err(|e| format!("settings: {e:#}"))?;
        let (prefix, _src) = steam::resolve_prefix(
            settings.prefix_overrides.get(&game_id).map(|p| p.as_path()),
            game.definition().steam_app_id,
        );
        let prefix = prefix.ok_or_else(|| {
            format!(
                "prefix no encontrado para {} (lánzalo una vez en Steam o fija la ruta manual)",
                game.definition().display_name
            )
        })?;
        let dest = bethesda::write_plugins_and_enable(&prefix, &game, &plugins)
            .map_err(|e| format!("{e:#}"))?;
        Ok(SyncResult {
            path: dest.to_string_lossy().into_owned(),
            count: plugins.len(),
        })
    })
    .await
    .map_err(|e| format!("tarea sync: {e}"))?;
    log_cmd("sync_plugins", "", &r);
    r
}

/// Lanza vía SKSE (default) o launcher de Steam, según `via`.
/// Sin `via`, usa la preferencia guardada en settings.
#[tauri::command]
fn launch_game(
    state: tauri::State<'_, Mutex<AppState>>,
    via: Option<String>,
) -> Result<String, String> {
    let s = lock(&state)?;
    let game = s.game().map_err(|e| e.to_string())?;
    let settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    let via = via.unwrap_or(settings.launch_via);
    let game_id_c = s.game_id.clone();
    let r = match via.as_str() {
        "skse" => {
            let (install, _) = steam::resolve_install(
                settings.install_overrides.get(&s.game_id).map(|p| p.as_path()),
                game.definition().install_dir_name,
            );
            let install = install.ok_or_else(|| "instalación no encontrada".to_string())?;
            let (prefix, _) = steam::resolve_prefix(
                settings.prefix_overrides.get(&s.game_id).map(|p| p.as_path()),
                game.definition().steam_app_id,
            );
            let prefix = prefix.ok_or_else(|| {
                "prefix no encontrado (lanza el juego una vez en Steam)".to_string()
            })?;
            let ctx = launch::resolve_skse_launch(&install, &prefix, &game)
                .map_err(|e| format!("{e:#}"))?;
            launch::launch_skse(&ctx, false).map_err(|e| format!("{e:#}"))?;
            Ok(format!("skse vía {}", ctx.proton_bin.display()))
        }
        _ => {
            launch::launch_via_steam(game.definition().steam_app_id, false)
                .map_err(|e| format!("{e:#}"))?;
            Ok(format!("steam -applaunch {}", game.definition().steam_app_id))
        }
    };
    log_cmd("launch_game", &game_id_c, &r);
    r
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DisplayDto {
    pub mode: String,
    pub width: u32,
    pub height: u32,
    pub vsync: bool,
    pub available: bool,
}

/// Lee los ajustes de pantalla del perfil actual (del prefix).
/// `available=false` si no hay prefix/INI (juego sin lanzar).
#[tauri::command]
fn read_display_settings(state: tauri::State<'_, Mutex<AppState>>) -> Result<DisplayDto, String> {
    let s = lock(&state)?;
    let game = s.game().map_err(|e| e.to_string())?;
    let settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    let (prefix, _) = steam::resolve_prefix(
        settings.prefix_overrides.get(&s.game_id).map(|p| p.as_path()),
        game.definition().steam_app_id,
    );
    let Some(prefix) = prefix else {
        return Ok(DisplayDto {
            mode: "windowed".into(),
            width: 1920,
            height: 1080,
            vsync: true,
            available: false,
        });
    };
    let prefs = inis::my_games_dir(&prefix, &game).join(game.definition().prefs_file);
    if !prefs.is_file() {
        return Ok(DisplayDto {
            mode: "windowed".into(),
            width: 1920,
            height: 1080,
            vsync: true,
            available: false,
        });
    }
    let d = display::read_display(&prefs).map_err(|e| format!("{e:#}"))?;
    Ok(DisplayDto {
        mode: d.mode.as_str().into(),
        width: d.width,
        height: d.height,
        vsync: d.vsync,
        available: true,
    })
}

/// Escribe pantalla + espeja en los INIs del perfil actual.
#[tauri::command]
fn write_display_settings(
    state: tauri::State<'_, Mutex<AppState>>,
    mode: String,
    width: u32,
    height: u32,
    vsync: bool,
) -> Result<(), String> {
    let s = lock(&state)?;
    let game = s.game().map_err(|e| e.to_string())?;
    let settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    let (prefix, _) = steam::resolve_prefix(
        settings.prefix_overrides.get(&s.game_id).map(|p| p.as_path()),
        game.definition().steam_app_id,
    );
    let prefix = prefix.ok_or_else(|| "sin prefix (lanza el juego una vez)".to_string())?;
    let prefs = inis::my_games_dir(&prefix, &game).join(game.definition().prefs_file);
    if !prefs.is_file() {
        return Err("no existe el INI todavía (lanza el juego una vez)".into());
    }
    let d = display::DisplaySettings {
        mode: display::DisplayMode::parse(&mode).map_err(|e| format!("{e:#}"))?,
        width,
        height,
        vsync,
    };
    display::write_display(&prefs, &d).map_err(|e| format!("{e:#}"))?;
    // Espeja en el perfil para que el swap lo conserve.
    let dst_dir = s.storage.profile_inis_dir(&s.game_id, &s.profile_name);
    std::fs::create_dir_all(&dst_dir).map_err(|e| e.to_string())?;
    if let Some(fname) = prefs.file_name() {
        std::fs::copy(&prefs, dst_dir.join(fname)).map_err(|e| e.to_string())?;
    }
    tracing::info!(
        "display [{}/{}]: {} {}x{} vsync={}",
        s.game_id, s.profile_name, mode, width, height, vsync
    );
    Ok(())
}

// ---------- Diagnóstico: conflictos, plugins, overwrite ----------

#[derive(Debug, Clone, serde::Serialize)]
pub struct ConflictDto {
    pub path: String,
    pub winner: String,
    pub providers: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ConflictsResult {
    pub conflicts: Vec<ConflictDto>,
}

/// Archivos superpuestos entre mods activos (orden de carga; el último gana).
#[tauri::command]
async fn scan_conflicts(state: tauri::State<'_, Mutex<AppState>>) -> Result<ConflictsResult, String> {
    let (storage, game_id, profile_name) = {
        let s = lock(&state)?;
        (s.storage.clone(), s.game_id.clone(), s.profile_name.clone())
    };
    tauri::async_runtime::spawn_blocking(move || {
        let ppath = storage.profile_path(&game_id, &profile_name);
        let profile = Profile::load(&ppath).map_err(|e| format!("{e:#}"))?;
        // Orden de carga directo (NO invertido): índice 0 carga primero.
        let dirs: Vec<std::path::PathBuf> = profile
            .active_mods
            .iter()
            .map(|id| storage.mod_dir(&game_id, id))
            .filter(|d| d.is_dir())
            .collect();
        let n_mods = dirs.len();
        let found = conflicts::scan_conflicts(&dirs);
        tracing::info!("scan_conflicts [{game_id}/{profile_name}]: {n_mods} mods, {} conflictos", found.len());
        Ok(ConflictsResult {
            conflicts: found
                .into_iter()
                .map(|c| ConflictDto {
                    path: c.rel_path,
                    winner: c.winner_mod,
                    providers: c.providers,
                })
                .collect(),
        })
    })
    .await
    .map_err(|e| format!("tarea conflicts: {e}"))?
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PluginStatusDto {
    pub name: String,
    pub mod_id: String,
    pub kind: String,
    pub enabled: bool,
    pub masters: Vec<String>,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PluginOrderIssue {
    pub plugin: String,
    pub master: String,
}

/// Plugins visibles ordenados por el orden de carga efectivo del perfil
/// (explícito + derivado). Fuente única para la UI y para el auto-orden.
pub fn ordered_plugin_infos(
    storage: &Storage,
    game: &BethesdaGame,
    game_id: &str,
    profile: &Profile,
) -> Vec<conflicts::PluginInfo> {
    let disabled: std::collections::HashSet<String> =
        profile.disabled_plugins.iter().cloned().collect();
    let infos = conflicts::collect_plugins(storage, game, game_id, &profile.active_mods, &disabled);
    let lower_dirs = storage.resolve_lowerdirs(game_id, &profile.active_mods);
    let order = bethesda::scan_plugins(
        &lower_dirs,
        game,
        &profile.disabled_plugins,
        &profile.plugin_order,
    );
    let mut by_key: std::collections::HashMap<String, conflicts::PluginInfo> = infos
        .into_iter()
        .map(|p| (p.name.to_ascii_lowercase(), p))
        .collect();
    let mut ordered = Vec::new();
    for name in &order {
        if let Some(p) = by_key.remove(&name.to_ascii_lowercase()) {
            ordered.push(p);
        }
    }
    let mut rest: Vec<conflicts::PluginInfo> = by_key.into_values().collect();
    rest.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    ordered.extend(rest);
    ordered
}

/// ¿Está presente el soporte ESL de VR (`skyrimvresl.dll`, mod "Skyrim VR
/// ESL Support") en algún mod activo o en el Data base?
pub fn vr_esl_support_present(
    storage: &Storage,
    game_id: &str,
    active_mods: &[String],
    install: Option<&Path>,
) -> bool {
    let rel = Path::new("skse").join("plugins").join("skyrimvresl.dll");
    if active_mods
        .iter()
        .any(|id| storage.mod_dir(game_id, id).join(&rel).is_file())
    {
        return true;
    }
    if let Some(dir) = install {
        if dir.join("Data").join(&rel).is_file() {
            return true;
        }
    }
    false
}

/// Plugins del `Data` del juego base (oficiales, CC y overrides): al
/// auto-ordenar se fijan al principio.
pub fn pinned_base_plugins(
    game: &BethesdaGame,
    game_id: &str,
) -> std::collections::HashSet<String> {
    let mut pinned = std::collections::HashSet::new();
    let Ok(settings) = settings::Settings::load() else {
        return pinned;
    };
    let (install, _) = steam::resolve_install(
        settings.install_overrides.get(game_id).map(|p| p.as_path()),
        game.definition().install_dir_name,
    );
    if let Some(dir) = install {
        if let Ok(rd) = std::fs::read_dir(dir.join(game.definition().data_rel_path)) {
            for e in rd.filter_map(|e| e.ok()) {
                let n = e.file_name().to_string_lossy().to_ascii_lowercase();
                if n.ends_with(".esm") || n.ends_with(".esp") || n.ends_with(".esl") {
                    pinned.insert(n);
                }
            }
        }
    }
    pinned
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MastersStatus {
    pub plugins: Vec<PluginStatusDto>,
    pub full_count: usize,
    pub full_limit: usize,
    pub over_limit: bool,
    pub base_unknown: bool,
    /// Masters visibles que cargan DESPUÉS de su dependiente (riesgo de CTD).
    pub order_violations: Vec<PluginOrderIssue>,
    /// ¿Hay un orden de plugins explícito guardado en el perfil?
    pub order_custom: bool,
    /// Skyrim VR: hay `.esl` visibles y falta el soporte (skyrimvresl.dll).
    pub esl_unsupported: bool,
}

/// Plugins visibles con masters, faltantes y conteo vs límite.
#[tauri::command]
async fn masters_status(state: tauri::State<'_, Mutex<AppState>>) -> Result<MastersStatus, String> {
    let (storage, game, game_id, profile_name) = {
        let s = lock(&state)?;
        (
            s.storage.clone(),
            s.game().map_err(|e| e.to_string())?,
            s.game_id.clone(),
            s.profile_name.clone(),
        )
    };
    tauri::async_runtime::spawn_blocking(move || {
        let ppath = storage.profile_path(&game_id, &profile_name);
        let profile = Profile::load(&ppath).map_err(|e| format!("{e:#}"))?;
        // Masters del juego base (no son "faltantes").
        let settings =
            settings::Settings::load().map_err(|e| format!("settings: {e:#}"))?;
        let (install, _) = steam::resolve_install(
            settings.install_overrides.get(&game_id).map(|p| p.as_path()),
            game.definition().install_dir_name,
        );
        let mut base: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut base_unknown = true;
        if let Some(dir) = &install {
            let data = dir.join(game.definition().data_rel_path);
            if let Ok(rd) = std::fs::read_dir(&data) {
                base_unknown = false;
                for e in rd.filter_map(|e| e.ok()) {
                    let n = e.file_name().to_string_lossy().to_ascii_lowercase();
                    if n.ends_with(".esm") || n.ends_with(".esp") || n.ends_with(".esl") {
                        base.insert(n);
                    }
                }
            }
        }
        // Orden de carga real (explícito del perfil + derivado), no alfabético.
        let ordered_infos = ordered_plugin_infos(&storage, &game, &game_id, &profile);

        // Skyrim VR: `.esl` no carga sin el mod "Skyrim VR ESL Support".
        let esl_unsupported = game.definition().id == "skyrim_vr"
            && ordered_infos
                .iter()
                .any(|p| p.name.to_ascii_lowercase().ends_with(".esl"))
            && !vr_esl_support_present(&storage, &game_id, &profile.active_mods, install.as_deref());

        let order_violations: Vec<PluginOrderIssue> =
            conflicts::find_order_violations(&ordered_infos)
                .into_iter()
                .map(|(plugin, master)| PluginOrderIssue { plugin, master })
                .collect();

        let active_names: std::collections::HashSet<String> =
            ordered_infos.iter().map(|p| p.name.to_ascii_lowercase()).collect();
        let mut plugins: Vec<PluginStatusDto> = ordered_infos
            .into_iter()
            .map(|p| {
                let missing: Vec<String> = p
                    .masters
                    .iter()
                    .filter(|m| {
                        let k = m.to_ascii_lowercase();
                        !active_names.contains(&k) && !base.contains(&k)
                    })
                    .cloned()
                    .collect();
                PluginStatusDto {
                    name: p.name,
                    mod_id: p.mod_id,
                    kind: match p.kind {
                        conflicts::PluginKind::Full => "full".into(),
                        conflicts::PluginKind::Light => "light".into(),
                    },
                    enabled: true,
                    masters: p.masters,
                    missing,
                }
            })
            .collect();
        // Añade los apagados (sin masters: no están en el overlay lógico).
        for d in &profile.disabled_plugins {
            if !plugins.iter().any(|p| p.name.to_ascii_lowercase() == *d) {
                plugins.push(PluginStatusDto {
                    name: d.clone(),
                    mod_id: String::new(),
                    kind: String::new(),
                    enabled: false,
                    masters: Vec::new(),
                    missing: Vec::new(),
                });
            }
        }
        let full_count = plugins
            .iter()
            .filter(|p| p.enabled && p.kind == "full")
            .count();
        tracing::info!(
            "masters_status [{game_id}/{profile_name}]: {} plugins ({} full), {} violaciones de orden{:?}",
            plugins.len(),
            full_count,
            order_violations.len(),
            order_violations
                .iter()
                .map(|v| format!("{}<-{}", v.plugin, v.master))
                .collect::<Vec<_>>()
        );
        Ok(MastersStatus {
            over_limit: full_count > conflicts::FULL_PLUGIN_LIMIT,
            full_count,
            full_limit: conflicts::FULL_PLUGIN_LIMIT,
            base_unknown,
            plugins,
            order_violations,
            order_custom: !profile.plugin_order.is_empty(),
            esl_unsupported,
        })
    })
    .await
    .map_err(|e| format!("tarea masters: {e}"))?
}

/// Activa/apaga un plugin individual (por nombre, global).
#[tauri::command]
fn set_plugin_enabled(
    state: tauri::State<'_, Mutex<AppState>>,
    plugin: String,
    enabled: bool,
) -> Result<(), String> {
    let mut s = lock(&state)?;
    auto_unmount_if_mounted(&mut s)?;
    let key = plugin.to_ascii_lowercase();
    let ppath = s.storage.profile_path(&s.game_id, &s.profile_name);
    let mut profile = Profile::load(&ppath).map_err(|e| e.to_string())?;
    if enabled {
        profile.disabled_plugins.retain(|d| d != &key);
    } else if !profile.disabled_plugins.contains(&key) {
        profile.disabled_plugins.push(key.clone());
    }
    profile.save(&ppath).map_err(|e| e.to_string())?;
    tracing::info!("set_plugin_enabled [{}/{}] {key} -> {enabled}", s.game_id, s.profile_name);
    Ok(())
}

/// Núcleo testeable de `set_all_plugins_enabled`.
pub fn apply_all_plugins_enabled(
    storage: &Storage,
    game: &BethesdaGame,
    game_id: &str,
    profile_name: &str,
    enabled: bool,
) -> Result<usize, String> {
    let ppath = storage.profile_path(game_id, profile_name);
    let mut profile = Profile::load(&ppath).map_err(|e| e.to_string())?;
    if enabled {
        profile.disabled_plugins.clear();
    } else {
        let none = std::collections::HashSet::new();
        let visible = conflicts::collect_plugins(
            storage,
            game,
            game_id,
            &profile.active_mods,
            &none,
        );
        profile.disabled_plugins = visible
            .iter()
            .map(|p| p.name.to_ascii_lowercase())
            .collect();
    }
    let n = profile.disabled_plugins.len();
    profile.save(&ppath).map_err(|e| e.to_string())?;
    Ok(n)
}

/// Enciende o apaga TODOS los plugins visibles del perfil de una sola vez.
/// Apagar = marcar todos los nombres visibles en `disabled_plugins`.
/// Devuelve el número de plugins que quedan apagados.
#[tauri::command]
fn set_all_plugins_enabled(
    state: tauri::State<'_, Mutex<AppState>>,
    enabled: bool,
) -> Result<usize, String> {
    let mut s = lock(&state)?;
    auto_unmount_if_mounted(&mut s)?;
    let game = s.game().map_err(|e| e.to_string())?;
    let game_id = s.game_id.clone();
    let profile = s.profile_name.clone();
    let n = apply_all_plugins_enabled(&s.storage, &game, &game_id, &profile, enabled)?;
    tracing::info!("set_all_plugins_enabled [{game_id}/{profile}] -> {enabled} ({n} apagados)");
    Ok(n)
}

/// Guarda el orden de carga de plugins del perfil (núcleo testeable).
/// Normaliza a minúsculas y elimina duplicados/vacíos conservando el orden.
pub fn save_plugin_order(
    storage: &Storage,
    game_id: &str,
    profile_name: &str,
    plugins: Vec<String>,
) -> Result<usize, String> {
    let ppath = storage.profile_path(game_id, profile_name);
    let mut profile = Profile::load(&ppath).map_err(|e| e.to_string())?;
    let mut seen = std::collections::HashSet::new();
    let mut norm = Vec::with_capacity(plugins.len());
    for p in plugins {
        let k = p.trim().to_ascii_lowercase();
        if !k.is_empty() && seen.insert(k.clone()) {
            norm.push(k);
        }
    }
    let n = norm.len();
    profile.plugin_order = norm;
    profile.save(&ppath).map_err(|e| e.to_string())?;
    Ok(n)
}

/// Fija el orden de carga de plugins (persistido en el perfil).
#[tauri::command]
fn set_plugin_order(
    state: tauri::State<'_, Mutex<AppState>>,
    plugins: Vec<String>,
) -> Result<usize, String> {
    let mut s = lock(&state)?;
    auto_unmount_if_mounted(&mut s)?;
    let game_id = s.game_id.clone();
    let profile = s.profile_name.clone();
    let n = save_plugin_order(&s.storage, &game_id, &profile, plugins)?;
    tracing::info!("set_plugin_order [{game_id}/{profile}]: {n} plugins");
    Ok(n)
}

/// Reordena los plugins visibles con los masters antes que sus dependientes
/// (fijando los del juego base al principio) y lo guarda en el perfil.
#[tauri::command]
fn sort_plugins_masters_first(state: tauri::State<'_, Mutex<AppState>>) -> Result<usize, String> {
    let mut s = lock(&state)?;
    let game = s.game().map_err(|e| e.to_string())?;
    auto_unmount_if_mounted(&mut s)?;
    let game_id = s.game_id.clone();
    let profile_name = s.profile_name.clone();
    let profile = Profile::load(&s.storage.profile_path(&game_id, &profile_name))
        .map_err(|e| format!("{e:#}"))?;
    let infos = ordered_plugin_infos(&s.storage, &game, &game_id, &profile);
    let pinned = pinned_base_plugins(&game, &game_id);
    let order = conflicts::masters_first_order(&infos, &pinned);
    let n = save_plugin_order(&s.storage, &game_id, &profile_name, order)?;
    tracing::info!("sort_plugins_masters_first [{game_id}/{profile_name}]: {n} plugins");
    Ok(n)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct OverwriteDto {
    pub path: String,
    pub size: u64,
}

/// Archivos generados en `overwrite/` del perfil actual.
#[tauri::command]
fn list_overwrite(state: tauri::State<'_, Mutex<AppState>>) -> Result<Vec<OverwriteDto>, String> {
    let s = lock(&state)?;
    let dir = s.storage.profile_overwrite_dir(&s.game_id, &s.profile_name);
    Ok(conflicts::list_overwrite(&dir)
        .into_iter()
        .map(|f| OverwriteDto {
            path: f.rel_path,
            size: f.size,
        })
        .collect())
}

/// Promueve archivos de `overwrite/` a un mod nuevo (con mod.json).
/// No toca el perfil (la UI lo activa después si quiere).
#[tauri::command]
fn promote_overwrite(
    state: tauri::State<'_, Mutex<AppState>>,
    paths: Vec<String>,
    mod_id: String,
    name: String,
) -> Result<ModMetadata, String> {
    let mod_id = mod_id.trim().to_string();
    if !Storage::valid_mod_id(&mod_id) {
        return Err("id de mod inválido".into());
    }
    if paths.is_empty() {
        return Err("nada que promover".into());
    }
    let s = lock(&state)?;
    let over = s.storage.profile_overwrite_dir(&s.game_id, &s.profile_name);
    let over_canon = over.canonicalize().map_err(|e| e.to_string())?;
    let dest = s.storage.mod_dir(&s.game_id, &mod_id);
    if dest.exists() {
        return Err(format!("ya existe el mod {mod_id}"));
    }
    std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    let mut n = 0u64;
    for rel in &paths {
        let src = over.join(rel);
        let canon = src.canonicalize().map_err(|e| format!("{rel}: {e}"))?;
        if !canon.starts_with(&over_canon) {
            let _ = std::fs::remove_dir_all(&dest);
            return Err(format!("ruta fuera de overwrite: {rel}"));
        }
        if !canon.is_file() {
            continue;
        }
        let target = dest.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::copy(&canon, &target).map_err(|e| e.to_string())?;
        n += 1;
    }
    if n == 0 {
        let _ = std::fs::remove_dir_all(&dest);
        return Err("ningún archivo válido".into());
    }
    ingest::finalize_installed_mod(&dest, &mod_id, &name, "1.0", None)
        .map_err(|e| format!("{e:#}"))?;
    let meta = ModMetadata::load(&dest).map_err(|e| format!("{e:#}"))?;
    tracing::info!("promote_overwrite [{}/{}] {mod_id}: {n} archivos", s.game_id, s.profile_name);
    Ok(meta)
}

// ---------- Herramientas externas ----------

/// Herramientas registradas del juego actual.
#[tauri::command]
fn get_tools(state: tauri::State<'_, Mutex<AppState>>) -> Result<Vec<settings::ToolDef>, String> {
    let s = lock(&state)?;
    let settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    Ok(settings.tools.get(&s.game_id).cloned().unwrap_or_default())
}

/// Registra una herramienta (exe + args). El exe debe existir.
#[tauri::command]
fn add_tool(
    state: tauri::State<'_, Mutex<AppState>>,
    name: String,
    path: String,
    args: String,
) -> Result<(), String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("indica un nombre".into());
    }
    let pb = PathBuf::from(&path);
    if !pb.is_file() {
        return Err(format!("no existe: {path}"));
    }
    let s = lock(&state)?;
    let mut settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    let entry = settings.tools.entry(s.game_id.clone()).or_default();
    if entry.iter().any(|t| t.name == name) {
        return Err(format!("ya existe la herramienta {name}"));
    }
    entry.push(settings::ToolDef { name: name.clone(), path: pb, args });
    settings.save().map_err(|e| format!("{e:#}"))?;
    tracing::info!("tool registrada [{}/{}]", s.game_id, name);
    Ok(())
}

/// Elimina una herramienta del registro (no borra su exe).
#[tauri::command]
fn remove_tool(state: tauri::State<'_, Mutex<AppState>>, name: String) -> Result<(), String> {
    let s = lock(&state)?;
    let mut settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    if let Some(entry) = settings.tools.get_mut(&s.game_id) {
        entry.retain(|t| t.name != name);
    }
    settings.save().map_err(|e| format!("{e:#}"))?;
    Ok(())
}

/// Edita una herramienta: renombra (`new_name`) y/o cambia args (`args`).
/// Al menos uno debe venir. El nombre nuevo debe ser único y no vacío.
#[tauri::command]
fn update_tool(
    state: tauri::State<'_, Mutex<AppState>>,
    name: String,
    new_name: Option<String>,
    args: Option<String>,
) -> Result<(), String> {
    let new_name = new_name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());
    if new_name.is_none() && args.is_none() {
        return Err("nada que cambiar".into());
    }
    let s = lock(&state)?;
    let mut settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    let game_id = s.game_id.clone();
    let updated = update_tool_def(&mut settings, &game_id, &name, new_name, args)?;
    settings.save().map_err(|e| format!("{e:#}"))?;
    tracing::info!("tool actualizada [{game_id}/{updated}]");
    Ok(())
}

/// Núcleo testeable: aplica el cambio sobre el registro en memoria.
/// Devuelve el nombre final.
pub fn update_tool_def(
    settings: &mut settings::Settings,
    game_id: &str,
    name: &str,
    new_name: Option<String>,
    args: Option<String>,
) -> Result<String, String> {
    let entry = settings.tools.entry(game_id.to_string()).or_default();
    let idx = entry
        .iter()
        .position(|t| t.name == name)
        .ok_or_else(|| format!("herramienta desconocida: {name}"))?;
    if let Some(nn) = &new_name {
        if *nn != name && entry.iter().any(|t| &t.name == nn) {
            return Err(format!("ya existe la herramienta {nn}"));
        }
    }
    if let Some(nn) = new_name {
        entry[idx].name = nn;
    }
    if let Some(a) = args {
        entry[idx].args = a;
    }
    Ok(entry[idx].name.clone())
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ToolRunDto {
    pub code: Option<i32>,
    pub log: String,
    pub new_files: usize,
}

/// Ejecuta una herramienta con el overlay montado (vía Proton).
/// Devuelve código de salida, log y archivos nuevos en overwrite/.
#[tauri::command]
async fn run_tool_cmd(
    state: tauri::State<'_, Mutex<AppState>>,
    name: String,
) -> Result<ToolRunDto, String> {
    let (storage, game, game_id, profile, tool) = {
        let s = lock(&state)?;
        let settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
        let tool = settings
            .tools
            .get(&s.game_id)
            .and_then(|v| v.iter().find(|t| t.name == name))
            .cloned()
            .ok_or_else(|| format!("herramienta desconocida: {name}"))?;
        (
            s.storage.clone(),
            s.game().map_err(|e| e.to_string())?,
            s.game_id.clone(),
            s.profile_name.clone(),
            tool,
        )
    };
    tauri::async_runtime::spawn_blocking(move || {
        let r = tools::run_tool(&storage, &game, &game_id, &profile, &tool, true)
            .map_err(|e| format!("{e:#}"))?;
        Ok(ToolRunDto {
            code: r.code,
            log: r.log_path.to_string_lossy().into_owned(),
            new_files: r.new_files,
        })
    })
    .await
    .map_err(|e| format!("tarea tool: {e}"))?
}

/// Selector de ejecutables (.exe) con diálogos del escritorio.
#[tauri::command]
async fn pick_exe_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // kdialog/zenity primero (aspecto nativo).
        let home = dirs::home_dir().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
        let pick = || -> Option<String> {
            let out = std::process::Command::new("kdialog")
                .args(["--getopenfilename", &home, "Ejecutables (*.exe)", "--title", "Seleccionar herramienta"])
                .output();
            if let Ok(o) = out {
                if o.status.success() {
                    let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    if !p.is_empty() && std::path::Path::new(&p).is_file() {
                        return Some(p);
                    }
                    return None;
                }
            }
            let out = std::process::Command::new("zenity")
                .args(["--file-selection", "--title=Seleccionar herramienta", "--file-filter=Ejecutables | *.exe *.EXE"])
                .output();
            if let Ok(o) = out {
                if o.status.success() {
                    let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    if !p.is_empty() && std::path::Path::new(&p).is_file() {
                        return Some(p);
                    }
                }
            }
            None
        };
        if let Some(p) = pick() {
            return Ok(Some(p));
        }
        use tauri_plugin_dialog::DialogExt;
        Ok(app
            .dialog()
            .file()
            .add_filter("Ejecutables", &["exe"])
            .blocking_pick_file()
            .and_then(|p| p.as_path().map(|x| x.to_string_lossy().into_owned())))
    })
    .await
    .map_err(|e| format!("diálogo: {e}"))?
}

#[tauri::command]
fn set_launch_via(_state: tauri::State<'_, Mutex<AppState>>, via: String) -> Result<(), String> {
    if via != "skse" && via != "steam" {
        return Err("vía inválida (skse|steam)".into());
    }
    let mut settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    settings.launch_via = via;
    settings.save().map_err(|e| format!("{e:#}"))?;
    Ok(())
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SteamAskStatus {
    pub enabled: bool,
    pub vr_enabled: bool,
    pub custom: bool,
    pub custom_value: Option<String>,
    pub steam_running: bool,
    pub script: String,
    pub vr_script: String,
}

/// Estado de las integraciones con Steam ("Preguntar en Steam" e "Inicio
/// desde SteamVR") para un juego.
#[tauri::command]
fn steam_ask_status(
    _state: tauri::State<'_, Mutex<AppState>>,
    game_id: String,
) -> Result<SteamAskStatus, String> {
    let game = BethesdaGame::by_id(&game_id).map_err(|e| e.to_string())?;
    let script = steam::ask_script_path(&game_id).map_err(|e| format!("{e:#}"))?;
    let vr_script = steam::vr_script_path(&game_id).map_err(|e| format!("{e:#}"))?;
    let mut enabled = false;
    let mut vr_enabled = false;
    let mut custom = false;
    let mut custom_value: Option<String> = None;
    for cfg in steam::userdata_localconfigs() {
        let Some(v) = steam::get_launch_options(&cfg, game.definition().steam_app_id) else {
            continue;
        };
        if v.contains(steam::ASK_MARKER) {
            enabled = true;
        }
        if v.contains(steam::VR_MARKER) {
            vr_enabled = true;
        }
        // Opciones propias del usuario, quitando nuestro script si está
        // combinado con ellas (p. ej. "VAR=1 \"<script>\" %command%").
        let without_ask = steam::strip_our_script(&v, &script);
        let custom_part = steam::strip_our_script(&without_ask, &vr_script);
        if !custom_part.is_empty() {
            custom = true;
            if custom_value.is_none() {
                custom_value = Some(custom_part);
            }
        }
    }
    // Mantener los scripts activos al día con la build actual (útil tras
    // actualizar Northforge sin tener que desactivar/reactivar la integración).
    if enabled {
        if let Err(e) = steam::write_ask_script(&game_id) {
            tracing::warn!("no se pudo regenerar el script de pregunta: {e:#}");
        }
    }
    if vr_enabled {
        if let Err(e) = steam::write_vr_script(&game_id) {
            tracing::warn!("no se pudo regenerar el script de inicio VR: {e:#}");
        }
    }
    Ok(SteamAskStatus {
        enabled,
        vr_enabled,
        custom,
        custom_value,
        steam_running: steam::steam_running(),
        script: script.to_string_lossy().into_owned(),
        vr_script: vr_script.to_string_lossy().into_owned(),
    })
}

/// Activa/desactiva la pregunta en Steam. Exige Steam cerrado (reescribe el
/// archivo al salir) y jamás toca LaunchOptions ajenos.
#[tauri::command]
fn steam_ask_set(
    _state: tauri::State<'_, Mutex<AppState>>,
    game_id: String,
    enable: bool,
) -> Result<String, String> {
    let game = BethesdaGame::by_id(&game_id).map_err(|e| e.to_string())?;
    if steam::steam_running() {
        return Err("cierra Steam antes de cambiar esto (reescribe el archivo al salir)".into());
    }
    let cfgs = steam::userdata_localconfigs();
    if cfgs.is_empty() {
        return Err("no se encontró localconfig.vdf de Steam".into());
    }
    let app_id = game.definition().steam_app_id;
    let r: Result<String, String> = (|| {
        let ask_script = steam::ask_script_path(&game_id).map_err(|e| format!("{e:#}"))?;
        let vr_script = steam::vr_script_path(&game_id).map_err(|e| format!("{e:#}"))?;
        if enable {
            steam::write_ask_script(&game_id).map_err(|e| format!("{e:#}"))?;
            let mut touched = 0;
            for cfg in &cfgs {
                let cur = steam::get_launch_options(cfg, app_id);
                let custom = cur.as_deref().map(|v| {
                    let a = steam::strip_our_script(v, &ask_script);
                    steam::strip_our_script(&a, &vr_script)
                });
                let custom = custom.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let value = steam::compose_launch_value(&ask_script, custom)
                    .map_err(|e| format!("{e:#}"))?;
                steam::backup_once(cfg).map_err(|e| format!("{e:#}"))?;
                if steam::set_launch_options(cfg, app_id, Some(&value))
                    .map_err(|e| format!("{e:#}"))?
                {
                    tracing::info!("steam-ask: LaunchOptions escrito en {}", cfg.display());
                    touched += 1;
                }
            }
            Ok(format!(
                "integrado en {touched} perfil(es): Steam preguntará Normal o SKSE al pulsar Jugar (se conservan tus opciones personalizadas)"
            ))
        } else {
            let mut touched = 0;
            for cfg in &cfgs {
                let cur = steam::get_launch_options(cfg, app_id);
                if matches!(&cur, Some(v) if v.contains(steam::ASK_MARKER)) {
                    let v = cur.as_deref().unwrap_or("");
                    let a = steam::strip_our_script(v, &ask_script);
                    let custom = steam::strip_our_script(&a, &vr_script);
                    let new_val = if custom.is_empty() { None } else { Some(custom.as_str()) };
                    if steam::set_launch_options(cfg, app_id, new_val)
                        .map_err(|e| format!("{e:#}"))?
                    {
                        tracing::info!("steam-ask: LaunchOptions retirado de {}", cfg.display());
                        touched += 1;
                    }
                }
            }
            let _ = std::fs::remove_file(&ask_script);
            Ok(if touched > 0 {
                "eliminado: Steam lanzará directo (se restauran tus opciones personalizadas si las había)".into()
            } else {
                "no había nada que quitar".into()
            })
        }
    })();
    log_cmd("steam_ask_set", &format!("{game_id} enable={enable}"), &r);
    r
}

/// Activa/desactiva "Inicio desde SteamVR": apunta el LaunchOptions del juego
/// a un script que monta el overlay del perfil activo y lanza con SKSE sin
/// preguntar. Pensado para pulsar Jugar desde Steam Link en el visor.
#[tauri::command]
fn steam_vr_set(
    _state: tauri::State<'_, Mutex<AppState>>,
    game_id: String,
    enable: bool,
) -> Result<String, String> {
    let game = BethesdaGame::by_id(&game_id).map_err(|e| e.to_string())?;
    if steam::steam_running() {
        return Err("cierra Steam antes de cambiar esto (reescribe el archivo al salir)".into());
    }
    let cfgs = steam::userdata_localconfigs();
    if cfgs.is_empty() {
        return Err("no se encontró localconfig.vdf de Steam".into());
    }
    let app_id = game.definition().steam_app_id;
    let r: Result<String, String> = (|| {
        let vr_script = steam::vr_script_path(&game_id).map_err(|e| format!("{e:#}"))?;
        let ask_script = steam::ask_script_path(&game_id).map_err(|e| format!("{e:#}"))?;
        if enable {
            steam::write_vr_script(&game_id).map_err(|e| format!("{e:#}"))?;
            let mut touched = 0;
            for cfg in &cfgs {
                let cur = steam::get_launch_options(cfg, app_id);
                let custom = cur.as_deref().map(|v| {
                    let a = steam::strip_our_script(v, &ask_script);
                    steam::strip_our_script(&a, &vr_script)
                });
                let custom = custom.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let value = steam::compose_launch_value(&vr_script, custom)
                    .map_err(|e| format!("{e:#}"))?;
                steam::backup_once(cfg).map_err(|e| format!("{e:#}"))?;
                if steam::set_launch_options(cfg, app_id, Some(&value))
                    .map_err(|e| format!("{e:#}"))?
                {
                    tracing::info!("steam-vr: LaunchOptions escrito en {}", cfg.display());
                    touched += 1;
                }
            }
            Ok(format!(
                "inicio desde SteamVR activado en {touched} perfil(es): al pulsar Jugar en Steam se monta el overlay y se lanza con SKSE (se conservan tus opciones personalizadas)"
            ))
        } else {
            let mut touched = 0;
            for cfg in &cfgs {
                let cur = steam::get_launch_options(cfg, app_id);
                if matches!(&cur, Some(v) if v.contains(steam::VR_MARKER)) {
                    let v = cur.as_deref().unwrap_or("");
                    let a = steam::strip_our_script(v, &ask_script);
                    let custom = steam::strip_our_script(&a, &vr_script);
                    let new_val = if custom.is_empty() { None } else { Some(custom.as_str()) };
                    if steam::set_launch_options(cfg, app_id, new_val)
                        .map_err(|e| format!("{e:#}"))?
                    {
                        tracing::info!("steam-vr: LaunchOptions retirado de {}", cfg.display());
                        touched += 1;
                    }
                }
            }
            let _ = std::fs::remove_file(&vr_script);
            Ok(if touched > 0 {
                "inicio desde SteamVR eliminado: Steam lanzará directo (se restauran tus opciones personalizadas si las había)".into()
            } else {
                "no había nada que quitar".into()
            })
        }
    })();
    log_cmd("steam_vr_set", &format!("{game_id} enable={enable}"), &r);
    r
}

/// Borra las opciones de lanzamiento personalizadas del usuario
/// (`LaunchOptions`) en todos los perfiles de Steam, conservando la
/// integración de Northforge (pregunta/inicio SteamVR) si estaba activa.
/// Exige Steam cerrado y guarda un respaldo previo.
#[tauri::command]
fn steam_clear_launch_options(
    _state: tauri::State<'_, Mutex<AppState>>,
    game_id: String,
) -> Result<String, String> {
    let game = BethesdaGame::by_id(&game_id).map_err(|e| e.to_string())?;
    if steam::steam_running() {
        return Err("cierra Steam antes de cambiar esto (reescribe el archivo al salir)".into());
    }
    let cfgs = steam::userdata_localconfigs();
    if cfgs.is_empty() {
        return Err("no se encontró localconfig.vdf de Steam".into());
    }
    let app_id = game.definition().steam_app_id;
    let r: Result<String, String> = (|| {
        let ask_script = steam::ask_script_path(&game_id).map_err(|e| format!("{e:#}"))?;
        let vr_script = steam::vr_script_path(&game_id).map_err(|e| format!("{e:#}"))?;
        let mut cleared = 0;
        for cfg in &cfgs {
            let Some(cur) = steam::get_launch_options(cfg, app_id) else {
                continue;
            };
            if cur.trim().is_empty() {
                continue;
            }
            let a = steam::strip_our_script(&cur, &ask_script);
            let custom = steam::strip_our_script(&a, &vr_script);
            if custom.trim().is_empty() {
                continue; // solo estaba nuestro script: nada personalizado que borrar
            }
            // Si hay una integración nuestra activa, conservarla sin las
            // opciones personalizadas; si no, retirar LaunchOptions.
            let keep: Option<String> = if cur.contains(steam::VR_MARKER) {
                Some(format!("\"{}\" %command%", vr_script.display()))
            } else if cur.contains(steam::ASK_MARKER) {
                Some(format!("\"{}\" %command%", ask_script.display()))
            } else {
                None
            };
            steam::backup_once(cfg).map_err(|e| format!("{e:#}"))?;
            if steam::set_launch_options(cfg, app_id, keep.as_deref())
                .map_err(|e| format!("{e:#}"))?
            {
                tracing::info!(
                    "steam-clear: opciones personalizadas borradas de {}",
                    cfg.display()
                );
                cleared += 1;
            }
        }
        Ok(if cleared > 0 {
            format!("opciones personalizadas borradas en {cleared} perfil(es) de Steam")
        } else {
            "no había opciones personalizadas que borrar".into()
        })
    })();
    log_cmd("steam_clear_launch_options", &game_id, &r);
    r
}

/// Abre la carpeta de un mod instalado en el explorador del sistema.
#[tauri::command]
fn open_mod_dir(state: tauri::State<'_, Mutex<AppState>>, id: String) -> Result<String, String> {
    let s = lock(&state)?;
    let dir = resolve_mod_opendir(&s.storage, &s.game_id, &id)?;
    open_dir_path(&dir)
}

/// Núcleo testeable: valida el id y resuelve `mods/<id>/` (debe existir).
pub fn resolve_mod_opendir(storage: &Storage, game_id: &str, id: &str) -> Result<PathBuf, String> {
    if !Storage::valid_mod_id(id) {
        return Err(format!("id de mod inválido: {id}"));
    }
    let dir = storage.mod_dir(game_id, id);
    if !dir.is_dir() {
        return Err(format!("mod no instalado: {id}"));
    }
    Ok(dir)
}

/// Abre la carpeta de logs en el explorador del sistema.
#[tauri::command]
fn open_logs_dir() -> Result<String, String> {
    let dir = crate::log::log_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    open_dir_path(&dir)
}

/// Abre una carpeta conocida de la app en el explorador predeterminado
/// del sistema (`xdg-open`: Dolphin, Nautilus… según la distro).
/// `kind`: mods_root | profile | inis | saves | config | install | prefix.
/// La lista es cerrada a propósito: el frontend nunca manda rutas libres.
#[tauri::command]
fn open_app_dir(state: tauri::State<'_, Mutex<AppState>>, kind: String) -> Result<String, String> {
    let s = lock(&state)?;
    let game = s.game().map_err(|e| e.to_string())?;
    let dir = resolve_app_dir(&s.storage, &game, &s.game_id, &s.profile_name, &kind)?;
    if !dir.is_dir() {
        return Err(format!("no existe: {}", dir.display()));
    }
    open_dir_path(&dir)
}

/// Resuelve la carpeta de una clave conocida (núcleo testeable).
/// Claves: mods_root | profile | inis | saves | config | install | prefix.
pub fn resolve_app_dir(
    storage: &Storage,
    game: &BethesdaGame,
    game_id: &str,
    profile_name: &str,
    kind: &str,
) -> Result<PathBuf, String> {
    match kind {
        "mods_root" => Ok(storage.root.clone()),
        "profile" => Ok(storage.profile_home(game_id, profile_name)),
        "inis" => Ok(storage.profile_inis_dir(game_id, profile_name)),
        "saves" => Ok(storage.profile_saves_dir(game_id, profile_name)),
        "config" => settings::Settings::config_path()
            .map_err(|e| format!("{e:#}"))?
            .parent()
            .map(|p| p.to_path_buf())
            .ok_or_else(|| "ruta de config inválida".to_string()),
        "install" | "prefix" => {
            let settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
            let (opt, what) = if kind == "install" {
                let (p, _) = steam::resolve_install(
                    settings.install_overrides.get(game_id).map(|p| p.as_path()),
                    game.definition().install_dir_name,
                );
                (p, "instalación")
            } else {
                let (p, _) = steam::resolve_prefix(
                    settings.prefix_overrides.get(game_id).map(|p| p.as_path()),
                    game.definition().steam_app_id,
                );
                (p, "prefix")
            };
            opt.ok_or_else(|| format!("{what} no encontrado"))
        }
        other => Err(format!("carpeta desconocida: {other}")),
    }
}

/// Abre `dir` con el explorador predeterminado. No crea nada ni valida
/// contenido: abrir es abrir, bajo responsabilidad del usuario.
fn open_dir_path(dir: &Path) -> Result<String, String> {
    std::process::Command::new("xdg-open")
        .arg(dir)
        .spawn()
        .map_err(|e| format!("xdg-open: {e}"))?;
    Ok(dir.to_string_lossy().into_owned())
}

/// Monta el overlay del perfil activo sobre `target`.
/// Monta sobre un `target` libre (vía de pruebas). Para jugar de verdad,
/// usa `mount_game`, que aparta el `Data/` original y lo restaura al salir.
#[tauri::command]
fn mount_overlay(state: tauri::State<'_, Mutex<AppState>>, target: String) -> Result<String, String> {
    let mut s = lock(&state)?;
    if s.mount.is_some() {
        return Err("ya hay un overlay montado".into());
    }
    let game_id = s.game_id.clone();
    let profile = s.load_profile().map_err(|e| e.to_string())?;
    // Sin mods también se permite (overlay solo-base).
    let lower_dirs = s.storage.resolve_lowerdirs(&game_id, &profile.active_mods);
    for d in &lower_dirs {
        if !d.is_dir() {
            return Err(format!("mod no instalado: {}", d.display()));
        }
    }
    let upper = s.storage.profile_overwrite_dir(&game_id, &s.profile_name);
    let work = s.storage.profile_work_dir(&game_id, &s.profile_name);
    // work debe estar vacío: limpiar restos de montajes previos.
    if work.is_dir() {
        std::fs::remove_dir_all(&work).map_err(|e| e.to_string())?;
    }
    std::fs::create_dir_all(&upper).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let target_pb = PathBuf::from(&target);
    let config = OverlayConfig::new(lower_dirs, upper, work, target_pb);
    let mount = config.mount().map_err(|e| format!("{e:#}"))?;
    let msg = format!("montado (prueba) en {}", mount.target().display());
    s.mount = Some(ActiveMount::Manual(mount));
    Ok(msg)
}

/// Monta el overlay de PRODUCCIÓN sobre el `Data/` real del juego
/// (aparta el original y lo restaura al desmontar). Sincroniza
/// `plugins.txt` en best-effort tras montar.
#[tauri::command]
fn mount_game(state: tauri::State<'_, Mutex<AppState>>) -> Result<String, String> {
    let mut s = lock(&state)?;
    if s.mount.is_some() {
        return Err("ya hay un overlay montado".into());
    }
    let game = s.game().map_err(|e| e.to_string())?;
    let game_id = s.game_id.clone();
    let profile = s.profile_name.clone();
    tracing::info!("mount_game {} ...", game_id);
    let mount = gamemount::mount_game(&s.storage, &game, &game_id, &profile).map_err(|e| {
        let e = format!("{e:#}");
        tracing::warn!("mount_game ERROR [{game_id}]: {e}");
        e
    })?;
    let target = mount.target().to_string_lossy().into_owned();
    s.mount = Some(mount);
    drop(s);

    // plugins.txt en best-effort: el montaje ya es válido sin él. Con 0 mods
    // no se escribe (deja que el juego genere el suyo en el primer arranque).
    let s2 = lock(&state)?;
    let game2 = s2.game().map_err(|e| e.to_string())?;
    let storage = s2.storage.clone();
    let game_id2 = s2.game_id.clone();
    let profile2 = s2.profile_name.clone();
    drop(s2);
    let has_mods = Profile::load(&storage.profile_path(&game_id2, &profile2))
        .map(|p| !p.active_mods.is_empty())
        .unwrap_or(false);
    let sync_note = if has_mods {
        sync_plugins_best_effort(&storage, &game2, &game_id2, &profile2)
            .map(|n| format!(", {n} plugins sincronizados"))
            .unwrap_or_else(|e| format!(" (⚠ plugins.txt: {e})"))
    } else {
        String::new()
    };
    tracing::info!("mount_game ok [{game_id2}] en {target}{sync_note}");
    Ok(format!("juego montado en {target}{sync_note}"))
}

// ---------- Ingesta FOMOD / preparada ----------

#[derive(Debug, Clone, serde::Serialize)]
pub struct ModSuggest {
    pub id: String,
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PreparedIngest {
    pub staging_id: String,
    pub kind: String, // "plain" | "fomod"
    pub suggest: ModSuggest,
    pub fomod: Option<fomod::FomodWizardDto>,
}

fn slugify(s: &str) -> String {
    let slug: Vec<String> = s
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_string())
        .collect();
    let out = slug.join("-");
    if out.is_empty() {
        "mod".into()
    } else {
        out
    }
}

fn pretty_name(stem: &str) -> String {
    let s: Vec<String> = stem
        .split(|c: char| c == '_' || c == '.' || c == '-' || c == ' ')
        .filter(|w| !w.is_empty())
        .map(|w| w.to_string())
        .collect();
    let mut name = s.join(" ");
    if name.is_empty() {
        return "Mod".into();
    }
    let mut chars: Vec<char> = name.chars().collect();
    chars[0] = chars[0].to_ascii_uppercase();
    name = chars.into_iter().collect();
    name
}

fn suggest_from_filename(archive: &Path) -> ModSuggest {
    let stem = archive
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("mod");
    // Quita sufijos tipo "-272-4-2-6a-1772996477" de Nexus en la sugerencia de nombre.
    ModSuggest {
        id: slugify(stem),
        name: pretty_name(stem),
        version: crate::version::from_archive_stem(stem).unwrap_or_else(|| "1.0".into()),
    }
}

/// Descomprime a un staging persistente y detecta si es FOMOD.
/// El llamante debe terminar con finish_*/cancel_ingest.
#[tauri::command]
async fn prepare_ingest(
    state: tauri::State<'_, Mutex<AppState>>,
    archive: String,
) -> Result<PreparedIngest, String> {
    let (storage, game_id) = {
        let s = lock(&state)?;
        (s.storage.clone(), s.game_id.clone())
    };
    let archive_c = archive.clone();
    let r = tauri::async_runtime::spawn_blocking(move || {
        (|| -> anyhow::Result<PreparedIngest> {
            storage.ensure_layout(&game_id)?;
            let archive_pb = PathBuf::from(&archive);
            anyhow::ensure!(archive_pb.is_file(), "archivo no existe: {archive}");
            let (staging_id, staging) = storage.new_staging()?;
            let cleanup = |r: anyhow::Result<PreparedIngest>| {
                if r.is_err() {
                    let _ = std::fs::remove_dir_all(&staging);
                }
                r
            };
            cleanup((|| {
                ingest::decompress(&archive_pb, &staging)
                    .map_err(|e| anyhow::anyhow!("descomprimir: {e:#}"))?;
                // Registro en downloads/ desde ya (best-effort).
                if let Some(fname) = archive_pb.file_name() {
                    let _ = std::fs::copy(&archive_pb, storage.downloads_dir(&game_id).join(fname));
                }
                if let Some(loc) = fomod::find_fomod(&staging) {
                    let cfg = fomod::module_config_path(&loc).ok_or_else(|| {
                        anyhow::anyhow!("ModuleConfig.xml no encontrado")
                    })?;
                    let data = fomod::parse_module_config(&cfg)?;
                    let info = fomod::read_info_meta(&loc.fomod_dir);
                    // Nombres de pasos/grupos para detectar moduleName basura
                    // (algunos autores ponen el título del paso, p.ej. "Select plugin type").
                    let mut step_names = Vec::new();
                    for s in &data.steps {
                        step_names.push(s.name.clone());
                        for g in &s.groups {
                            step_names.push(g.name.clone());
                        }
                    }
                    let mut suggest = suggest_from_filename(&archive_pb);
                    if let Some(v) = info.as_ref().and_then(|i| i.version.clone()).filter(|v| !v.trim().is_empty()) {
                        suggest.version = v.trim().to_string();
                    } else if suggest.version == "1.0" {
                        // info.xml sin <Version>: mirar meta.ini (MO2) dentro del archive.
                        if let Some(v) = crate::version::from_meta_ini(&staging) {
                            suggest.version = v;
                        }
                    }
                    suggest.name = fomod::suggest_display_name(
                        &data.name,
                        &step_names,
                        info.as_ref().and_then(|i| i.name.as_deref()),
                        &suggest.name,
                    );
                    suggest.id = slugify(&suggest.name);
                    tracing::info!(
                        "prepare_ingest fomod [{}] '{}' ({} pasos)",
                        suggest.id,
                        suggest.name,
                        data.steps.len()
                    );
                    Ok(PreparedIngest {
                        staging_id,
                        kind: "fomod".into(),
                        suggest,
                        fomod: Some(fomod::wizard_dto(&data)),
                    })
                } else {
                    let mut suggest = suggest_from_filename(&archive_pb);
                    if suggest.version == "1.0" {
                        if let Some(v) = crate::version::from_meta_ini(&staging) {
                            suggest.version = v;
                        }
                    }
                    Ok(PreparedIngest {
                        staging_id,
                        kind: "plain".into(),
                        suggest,
                        fomod: None,
                    })
                }
            })())
        })()
        .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| format!("tarea prepare: {e}"))?;
    match &r {
        Ok(p) => tracing::info!(
            "prepare_ingest ok [{archive_c}] -> {} ({}, {} pasos)",
            p.staging_id,
            p.kind,
            p.fomod.as_ref().map(|f| f.steps.len()).unwrap_or(0)
        ),
        Err(e) => tracing::warn!("prepare_ingest ERROR [{archive_c}]: {e}"),
    }
    r
}

/// Completa una ingesta plain desde un staging preparado.
#[tauri::command]
async fn finish_plain_ingest(
    state: tauri::State<'_, Mutex<AppState>>,
    staging_id: String,
    mod_id: String,
    name: String,
    version: String,
) -> Result<ModMetadata, String> {
    let (storage, game_id) = {
        let mut s = lock(&state)?;
        auto_unmount_if_mounted(&mut s)?;
        (s.storage.clone(), s.game_id.clone())
    };
    let mid_c = mod_id.clone();
    let r = tauri::async_runtime::spawn_blocking(move || {
        let staging = Storage::resolve_staging(&staging_id).map_err(|e| format!("{e:#}"))?;
        let r = ingest::ingest_staged(&storage, &game_id, &mod_id, &name, &version, &staging, None)
            .map_err(|e| format!("{e:#}"));
        let _ = std::fs::remove_dir_all(&staging);
        r
    })
    .await
    .map_err(|e| format!("tarea ingest: {e}"))?;
    log_cmd("finish_plain_ingest", &mid_c, &r);
    r
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct FomodFinishResult {
    pub meta: ModMetadata,
    pub files_copied: u64,
    pub plugins: Vec<String>,
    pub skipped_unsupported_conditionals: usize,
    pub skipped_missing_sources: usize,
    pub pruned_hidden: usize,
}

/// Completa una ingesta FOMOD con las selecciones del wizard.
/// `selections`: gid de grupo -> índices de opciones.
#[tauri::command]
async fn finish_fomod_ingest(
    state: tauri::State<'_, Mutex<AppState>>,
    staging_id: String,
    mod_id: String,
    name: String,
    version: String,
    selections: std::collections::HashMap<usize, Vec<usize>>,
) -> Result<FomodFinishResult, String> {
    let (storage, game_id) = {
        let mut s = lock(&state)?;
        auto_unmount_if_mounted(&mut s)?;
        (s.storage.clone(), s.game_id.clone())
    };
    let mid_c = mod_id.clone();
    let r = tauri::async_runtime::spawn_blocking(move || {
        let (meta, summary) = fomod::install_with_selections(
            &storage, &game_id, &mod_id, &name, &version, &staging_id, &selections,
        )
        .map_err(|e| format!("{e:#}"))?;
        Ok(FomodFinishResult {
            meta,
            files_copied: summary.files_copied,
            plugins: summary.plugins,
            skipped_unsupported_conditionals: summary.skipped_unsupported_conditionals,
            skipped_missing_sources: summary.skipped_missing_sources,
            pruned_hidden: summary.pruned_hidden,
        })
    })
    .await
    .map_err(|e| format!("tarea fomod: {e}"))?;
    match &r {
        Ok(f) => tracing::info!(
            "finish_fomod_ingest ok [{}] ops={} plugins={:?} omit_cond={} omit_src={}",
            mid_c, f.files_copied, f.plugins,
            f.skipped_unsupported_conditionals, f.skipped_missing_sources
        ),
        Err(e) => tracing::warn!("finish_fomod_ingest ERROR [{mid_c}]: {e}"),
    }
    r
}

/// Aborta una ingesta preparada (borra el staging).
#[tauri::command]
fn cancel_ingest(staging_id: String) -> Result<(), String> {
    let staging = Storage::resolve_staging(&staging_id).map_err(|e| format!("{e:#}"))?;
    std::fs::remove_dir_all(&staging).map_err(|e| e.to_string())?;
    Ok(())
}

/// Imagen de un FOMOD como data-URI (para el wizard).
#[tauri::command]
async fn fomod_image(staging_id: String, rel: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        fomod::fomod_image(&staging_id, &rel).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| format!("tarea imagen: {e}"))?
}

fn sync_plugins_best_effort(
    storage: &Storage,
    game: &BethesdaGame,
    game_id: &str,
    profile_name: &str,
) -> Result<usize, String> {
    let settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    let ppath = storage.profile_path(game_id, profile_name);
    let profile = Profile::load(&ppath).map_err(|e| format!("{e:#}"))?;
    let lower_dirs = storage.resolve_lowerdirs(game_id, &profile.active_mods);
    let plugins = bethesda::scan_plugins(&lower_dirs, game, &profile.disabled_plugins, &profile.plugin_order);
    let (prefix, _) = steam::resolve_prefix(
        settings.prefix_overrides.get(game_id).map(|p| p.as_path()),
        game.definition().steam_app_id,
    );
    let prefix = prefix.ok_or_else(|| "sin prefix (lanza el juego una vez)".to_string())?;
    bethesda::write_plugins_and_enable(&prefix, game, &plugins)
        .map_err(|e| format!("{e:#}"))?;
    Ok(plugins.len())
}

#[tauri::command]
fn unmount_overlay(state: tauri::State<'_, Mutex<AppState>>) -> Result<String, String> {
    // Sin handle pero con resto colgado (crash): recuperar.
    let stale = {
        let s = lock(&state)?;
        if s.mount.is_none() {
            let game = s.game().map_err(|e| e.to_string())?;
            Some((s.storage.clone(), game, s.game_id.clone()))
        } else {
            None
        }
    };
    if let Some((storage, game, game_id)) = stale {
        // NOTE: el resto puede ser de otro perfil: barrer todos.
        let profiles = {
            let mut ps = storage.list_profiles(&game_id);
            let s = lock(&state).map(|s| s.profile_name.clone()).unwrap_or_default();
            ps.retain(|p| p != &s);
            let mut ordered = vec![s];
            ordered.extend(ps);
            ordered
        };
        let mut recovered = false;
        let mut last_err = String::new();
        for profile in &profiles {
            match gamemount::recover_stale(&storage, &game, &game_id, profile) {
                Ok(true) => {
                    recovered = true;
                    break;
                }
                Ok(false) => {}
                Err(e) => last_err = format!("{e:#}"),
            }
        }
        tracing::info!("unmount_overlay recovery [{game_id}] -> {recovered}");
        return if recovered {
            Ok("resto colgado recuperado: Data original restaurado".into())
        } else if last_err.is_empty() {
            Err("no hay ningún overlay montado".into())
        } else {
            Err(last_err)
        };
    }
    let (storage, game_id, profile, mount) = {
        let mut s = lock(&state)?;
        let m = s.mount.take().ok_or("no hay ningún overlay montado")?;
        (s.storage.clone(), s.game_id.clone(), s.profile_name.clone(), m)
    };
    let r = gamemount::unmount_active(&storage, &game_id, &profile, mount).map_err(|e| format!("{e:#}"));
    log_cmd("unmount_overlay", &game_id, &r);
    r.map(|_| "desmontado (Data original restaurado)".into())
}

// ---------- Diagnóstico del runtime VC++ (Proton) ----------

#[derive(Debug, Clone, serde::Serialize)]
pub struct VcredistStatusDto {
    /// Plugins SKSE que enlazan dinámicamente el runtime MSVC/UCRT.
    pub needed: Vec<vcredist::RuntimeNeed>,
    pub installed: bool,
    pub protontricks: bool,
    pub steam_running: bool,
    pub prefix: Option<String>,
}

/// Detecta plugins con dependencia dinámica del runtime y el estado del prefix.
#[tauri::command]
async fn vcredist_status(
    state: tauri::State<'_, Mutex<AppState>>,
) -> Result<VcredistStatusDto, String> {
    let (storage, game, game_id) = {
        let s = lock(&state)?;
        (
            s.storage.clone(),
            s.game().map_err(|e| e.to_string())?,
            s.game_id.clone(),
        )
    };
    tauri::async_runtime::spawn_blocking(move || {
        let needed = vcredist::mods_needing_runtime(&storage, &game_id);
        let settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
        let (prefix, _) = steam::resolve_prefix(
            settings.prefix_overrides.get(&game_id).map(|p| p.as_path()),
            game.definition().steam_app_id,
        );
        let installed = prefix
            .as_deref()
            .map(vcredist::vcredist_installed)
            .unwrap_or(false);
        Ok(VcredistStatusDto {
            needed,
            installed,
            protontricks: vcredist::protontricks_available(),
            steam_running: steam::steam_running(),
            prefix: prefix.map(|p| p.to_string_lossy().into_owned()),
        })
    })
    .await
    .map_err(|e| format!("tarea vcredist: {e}"))?
}

/// Instala el VC++ 2015-2022 en el prefix del juego con `protontricks`.
/// Exige Steam cerrado (protontricks modifica el prefix).
#[tauri::command]
async fn install_vcredist(state: tauri::State<'_, Mutex<AppState>>) -> Result<String, String> {
    let app_id = {
        let s = lock(&state)?;
        s.game().map_err(|e| e.to_string())?.definition().steam_app_id
    };
    if steam::steam_running() {
        return Err("cierra Steam antes de instalar el VC++ (protontricks toca el prefix)".into());
    }
    if !vcredist::protontricks_available() {
        return Err("protontricks no está instalado".into());
    }
    let r = tauri::async_runtime::spawn_blocking(move || {
        vcredist::install_vcredist(app_id).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| format!("tarea protontricks: {e}"))?;
    log_cmd("install_vcredist", "", &r);
    r
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SkseLogStatus {
    pub path: Option<String>,
    /// true si el log de SKSE contiene `init complete`.
    pub loaded: Option<bool>,
}

/// ¿Está corriendo el proceso del juego actual? (para el indicador de arranque).
#[tauri::command]
fn is_game_running(state: tauri::State<'_, Mutex<AppState>>) -> Result<bool, String> {
    let s = lock(&state)?;
    let game = s.game().map_err(|e| e.to_string())?;
    Ok(gamemount::game_running(&game))
}

/// Estado del log de SKSE del juego actual (para confirmar que cargó).
#[tauri::command]
fn skse_log_status(state: tauri::State<'_, Mutex<AppState>>) -> Result<SkseLogStatus, String> {
    let s = lock(&state)?;
    let game = s.game().map_err(|e| e.to_string())?;
    let settings = settings::Settings::load().map_err(|e| format!("{e:#}"))?;
    let (prefix, _) = steam::resolve_prefix(
        settings.prefix_overrides.get(&s.game_id).map(|p| p.as_path()),
        game.definition().steam_app_id,
    );
    let Some(prefix) = prefix else {
        return Ok(SkseLogStatus { path: None, loaded: None });
    };
    // skse64_loader.exe -> skse64.log; sksevr_loader.exe -> sksevr.log; f4se_loader.exe -> f4se.log
    let name = game.definition().skse_loader.replace("_loader.exe", ".log");
    let path = inis::my_games_dir(&prefix, &game).join("SKSE").join(&name);
    if !path.is_file() {
        return Ok(SkseLogStatus {
            path: Some(path.to_string_lossy().into_owned()),
            loaded: Some(false),
        });
    }
    let loaded = std::fs::read_to_string(&path)
        .map(|c| c.contains("init complete"))
        .unwrap_or(false);
    Ok(SkseLogStatus {
        path: Some(path.to_string_lossy().into_owned()),
        loaded: Some(loaded),
    })
}

pub fn run_gui() -> anyhow::Result<()> {
    let state = Mutex::new(AppState::load()?);
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            get_overview,
            list_mods,
            set_full_order,
            set_active,
            switch_game,
            list_profiles,
            create_profile,
            switch_profile,
            delete_profile,
            set_all_active,
            remove_mod,
            remove_mods,
            set_mods_active,
            set_mod_version,
            redetect_mod_versions,
            pick_archive_file,
            pick_folder,
            set_path_override,
            ingest_mod,
            mod_exists,
            rename_mod,
            prepare_ingest,
            finish_plain_ingest,
            finish_fomod_ingest,
            cancel_ingest,
            fomod_image,
            sync_plugins_cmd,
            sync_status,
            launch_game,
            set_launch_via,
            read_display_settings,
            write_display_settings,
            steam_ask_status,
            steam_ask_set,
            steam_vr_set,
            steam_clear_launch_options,
            get_tools,
            add_tool,
            remove_tool,
            update_tool,
            run_tool_cmd,
            pick_exe_file,
            mount_overlay,
            mount_game,
            unmount_overlay,
            scan_conflicts,
            masters_status,
            set_plugin_enabled,
            set_all_plugins_enabled,
            set_plugin_order,
            sort_plugins_masters_first,
            list_overwrite,
            promote_overwrite,
            open_logs_dir,
            open_app_dir,
            open_mod_dir,
            vcredist_status,
            install_vcredist,
            is_game_running,
            skse_log_status,
        ])
        .on_window_event(|win, ev| {
            let tauri::WindowEvent::CloseRequested { api, .. } = ev else {
                return;
            };
            if win.label() != "main" {
                return;
            }
            // ¿Hay overlay propio o externo vivo?
            let (has_own, has_external, game_running, game_name) = {
                let Some(st) = win.try_state::<Mutex<AppState>>() else {
                    return;
                };
                let Ok(s) = st.lock() else {
                    return;
                };
                let own = s.mount.is_some();
                let mut external = false;
                let mut running = false;
                let mut name = String::new();
                if let Ok(game) = s.game() {
                    name = game.definition().display_name.to_string();
                    running = gamemount::game_running(&game);
                    if !own {
                        let prof = s.profile_name.clone();
                        // Externo vivo en cualquier perfil del juego.
                        let mut profs = s.storage.list_profiles(&s.game_id);
                        if !profs.contains(&prof) {
                            profs.push(prof.clone());
                        }
                        external = profs.iter().any(|p| {
                            matches!(
                                gamemount::read_marker(&s.storage, &s.game_id, p),
                                Some(mk) if gamemount::pid_alive(mk.pid)
                                    && overlay::is_mounted(&mk.target)
                            )
                        });
                    }
                }
                (own, external, running, name)
            };
            if !has_own && !has_external {
                return; // cierre directo
            }
            api.prevent_close();
            let handle = win.app_handle().clone();
            std::thread::spawn(move || close_flow(handle, has_own, game_running, game_name));
        })
        .run(tauri::generate_context!())
        .map_err(|e| anyhow::anyhow!("tauri: {e}"))?;
    Ok(())
}

/// Flujo de cierre con overlay montado (hilo aparte: diálogos bloqueantes).
/// own=true: ofrece desmontar+restaurar; si no, solo salir-dejando o cancelar.
fn close_flow(handle: tauri::AppHandle, can_unmount: bool, game_running: bool, game_name: String) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult};
    let warn = if game_running {
        format!("\n\n⚠ {game_name} parece estar corriendo: desmontar ahora puede romper la partida.")
    } else {
        String::new()
    };
    if can_unmount {
        const YES_LABEL: &str = "Desmontar y salir";
        const NO_LABEL: &str = "Salir dejando montado";
        let r = handle
            .dialog()
            .message(format!(
                "Hay un overlay montado sobre el Data del juego.{warn}\n\n¿Qué quieres hacer?"
            ))
            .title("Cerrar Northforge")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::YesNoCancelCustom(
                YES_LABEL.into(),
                NO_LABEL.into(),
                "Cancelar".into(),
            ))
            .blocking_show_with_result();
        // OJO: rfd devuelve Custom(texto) con botones personalizados, no Yes/No.
        let is_yes = matches!(&r, MessageDialogResult::Yes)
            || matches!(&r, MessageDialogResult::Custom(s) if s == YES_LABEL);
        let is_no = matches!(&r, MessageDialogResult::No)
            || matches!(&r, MessageDialogResult::Custom(s) if s == NO_LABEL);
        if is_yes {
                let res = (|| -> Result<(), String> {
                    let st = handle.state::<Mutex<AppState>>();
                    let (storage, game_id, profile, mount) = {
                        let mut s = st.lock().map_err(|e| format!("estado: {e}"))?;
                        let m = s.mount.take().ok_or("ya se desmontó")?;
                        (s.storage.clone(), s.game_id.clone(), s.profile_name.clone(), m)
                    };
                    gamemount::unmount_active(&storage, &game_id, &profile, mount)
                        .map_err(|e| format!("{e:#}"))?;
                    Ok(())
                })();
                match res {
                    Ok(()) => handle.exit(0),
                    Err(e) => {
                        handle
                            .dialog()
                            .message(format!("No se pudo desmontar:\n{e}\n\nLa app sigue abierta."))
                            .title("Error al desmontar")
                            .kind(MessageDialogKind::Error)
                            .blocking_show();
                    }
                }
            } else if is_no {
                handle.exit(0);
            }
            // Cancelar/X: sigue abierto, no hace nada.
    } else {
        let stay = handle
            .dialog()
            .message(format!(
                "Hay un overlay montado por otro proceso (CLI).{warn}\n\n¿Salir dejándolo montado?\nPodrás recuperarlo al reabrir."
            ))
            .title("Cerrar Northforge")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Salir dejando montado".into(),
                "Cancelar".into(),
            ))
            .blocking_show();
        if stay {
            handle.exit(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_installed_mod_cleans_disk_and_profile() {
        let root = std::path::PathBuf::from("/tmp/nf_remove_test");
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        let storage = Storage::with_root(root);
        let game_id = "skyrim_se";
        storage.ensure_layout(game_id).unwrap();
        let dir = storage.mod_dir(game_id, "victim");
        std::fs::create_dir_all(dir.join("textures")).unwrap();
        std::fs::write(dir.join("mod.esp"), "x").unwrap();
        Profile {
            name: PROFILE_NAME.into(),
            game_id: game_id.into(),
            active_mods: vec!["victim".into(), "other".into()],
            last_full_order: vec!["victim".into(), "other".into()],
            disabled_plugins: Vec::new(),
            plugin_order: Vec::new(),
        }
        .save(&storage.profile_path(game_id, PROFILE_NAME))
        .unwrap();

        remove_installed_mod(&storage, game_id, PROFILE_NAME, "victim").unwrap();
        assert!(!storage.mod_dir(game_id, "victim").exists());
        let p = Profile::load(&storage.profile_path(game_id, PROFILE_NAME)).unwrap();
        assert_eq!(p.active_mods, vec!["other".to_string()]);

        // Repetir falla limpio (ya no existe).
        assert!(remove_installed_mod(&storage, game_id, PROFILE_NAME, "victim").is_err());

        std::fs::remove_dir_all("/tmp/nf_remove_test").unwrap();
    }

    #[test]
    fn alias_roundtrip_and_effective_name() {
        use crate::data::ModMetadata;
        let root = std::path::PathBuf::from("/tmp/nf_alias_test");
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        let dir = root.join("some-mod");
        std::fs::create_dir_all(&dir).unwrap();
        ModMetadata {
            id: "some-mod".into(),
            name: "Nombre Original".into(),
            version: "1.0".into(),
            author: None,
            display_name: None,
        }
        .save(&dir)
        .unwrap();

        // Sin alias: nombre original.
        let m = ModMetadata::load(&dir).unwrap();
        assert_eq!(m.effective_name(), "Nombre Original");

        // Con alias: manda el alias; el id no cambia.
        let mut m2 = m.clone();
        m2.display_name = Some("Mi etiqueta".into());
        m2.save(&dir).unwrap();
        let m3 = ModMetadata::load(&dir).unwrap();
        assert_eq!(m3.effective_name(), "Mi etiqueta");
        assert_eq!(m3.id, "some-mod");
        assert_eq!(m3.name, "Nombre Original");

        // Alias vacío/blanco = como si no hubiera.
        let mut m4 = m3.clone();
        m4.display_name = Some("   ".into());
        assert_eq!(m4.effective_name(), "Nombre Original");

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn remove_mod_and_profile_reject_traversal() {
        let root = std::path::PathBuf::from("/tmp/nf_trav_test");
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        let storage = Storage::with_root(root.clone());
        let game_id = "skyrim_se";
        storage.ensure_layout(game_id).unwrap();
        storage.ensure_profile(game_id, "default").unwrap();
        // Víctima fuera de mods/: no debe tocarse.
        let victim = root.join("victim-outside");
        std::fs::write(&victim, "intacto").unwrap();

        for bad in ["../victim-outside", "..", "a/b", ""] {
            assert!(remove_installed_mod(&storage, game_id, "default", bad).is_err());
            assert!(remove_profile_home(&storage, game_id, bad).is_err());
        }
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "intacto");
        assert!(storage.mod_dir(game_id, "victim-outside").exists() == false);
        assert!(storage.profile_home(game_id, "default").is_dir());

        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Reordenar y togglear no borra los plugins apagados individualmente.
    #[test]
    fn update_profile_keeps_disabled_plugins() {
        let root = std::path::PathBuf::from("/tmp/nf_keepdis_test");
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        let storage = Storage::with_root(root);
        let game_id = "skyrim_se";
        storage.ensure_layout(game_id).unwrap();
        for m in ["a", "b"] {
            std::fs::create_dir_all(storage.mod_dir(game_id, m)).unwrap();
        }
        let state = AppState {
            storage,
            game_id: game_id.into(),
            profile_name: PROFILE_NAME.into(),
            mount: None,
        };
        state
            .update_profile(vec!["a".into(), "b".into()], false)
            .unwrap();
        // Apagar un plugin y luego reordenar/togglear.
        let mut p = state.load_profile().unwrap();
        p.disabled_plugins = vec!["a.esp".into()];
        p.save(&state.ppath()).unwrap();

        let p2 = state.update_profile(vec!["b".into(), "a".into()], true).unwrap();
        assert_eq!(p2.disabled_plugins, vec!["a.esp".to_string()]);
        let p3 = state.update_profile(vec!["a".into()], false).unwrap();
        assert_eq!(p3.disabled_plugins, vec!["a.esp".to_string()]);

        std::fs::remove_dir_all("/tmp/nf_keepdis_test").unwrap();
    }

    fn tool_settings() -> crate::settings::Settings {
        crate::settings::Settings {
            mods_root: "/tmp/nf_tools_test".into(),
            install_overrides: Default::default(),
            prefix_overrides: Default::default(),
            launch_via: "skse".into(),
            last_profile: Default::default(),
            last_game: "skyrim_se".into(),
            sync_saves: false,
            tools: [(
                "skyrim_se".to_string(),
                vec![
                    crate::settings::ToolDef {
                        name: "LOOT".into(),
                        path: "/tmp/loot.exe".into(),
                        args: String::new(),
                    },
                    crate::settings::ToolDef {
                        name: "Nemesis".into(),
                        path: "/tmp/nemesis.exe".into(),
                        args: "--old".into(),
                    },
                ],
            )]
            .into_iter()
            .collect(),
        }
    }

    #[test]
    fn vr_esl_support_detection() {
        use crate::storage::Storage;
        let root = std::path::PathBuf::from("/tmp/nf_vresl_test");
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        let storage = Storage::with_root(root.clone());
        let gid = "skyrim_vr";
        storage.ensure_layout(gid).unwrap();
        let mod_dir = storage.mod_dir(gid, "eslmod");
        std::fs::create_dir_all(mod_dir.join("skse/plugins")).unwrap();
        assert!(!vr_esl_support_present(&storage, gid, &["eslmod".into()], None));
        std::fs::write(mod_dir.join("skse/plugins/skyrimvresl.dll"), "x").unwrap();
        assert!(vr_esl_support_present(&storage, gid, &["eslmod".into()], None));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn update_tool_def_edits_and_guards() {
        let mut s = tool_settings();
        // Cambiar args.
        assert_eq!(
            update_tool_def(&mut s, "skyrim_se", "Nemesis", None, Some("--new".into())).unwrap(),
            "Nemesis"
        );
        assert_eq!(s.tools["skyrim_se"][1].args, "--new");
        // Renombrar.
        assert_eq!(
            update_tool_def(&mut s, "skyrim_se", "LOOT", Some("Loot 2".into()), None).unwrap(),
            "Loot 2"
        );
        // Renombrar a nombre existente: error, sin cambios.
        assert!(update_tool_def(&mut s, "skyrim_se", "Loot 2", Some("Nemesis".into()), None).is_err());
        assert!(s.tools["skyrim_se"].iter().any(|t| t.name == "Loot 2"));
        // Desconocida: error.
        assert!(update_tool_def(&mut s, "skyrim_se", "Nope", None, Some("x".into())).is_err());
    }

    #[test]
    fn resolve_app_dir_keys_stay_inside_roots() {
        use crate::storage::Storage;
        let root = std::path::PathBuf::from("/tmp/nf_opendir_test");
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        let storage = Storage::with_root(root.clone());
        storage.ensure_profile("skyrim_se", "default").unwrap();
        let game = BethesdaGame::skyrim_se();
        for (kind, expect) in [
            ("mods_root", root.clone()),
            ("profile", storage.profile_home("skyrim_se", "default")),
            ("inis", storage.profile_inis_dir("skyrim_se", "default")),
            ("saves", storage.profile_saves_dir("skyrim_se", "default")),
        ] {
            let p = resolve_app_dir(&storage, &game, "skyrim_se", "default", kind).unwrap();
            assert_eq!(p, expect, "kind={kind}");
            assert!(p.starts_with(&root), "kind={kind} escapó del root");
        }
        // Clave desconocida y traversal: error sin tocar Steam.
        assert!(resolve_app_dir(&storage, &game, "skyrim_se", "default", "nope").is_err());
        assert!(resolve_app_dir(&storage, &game, "skyrim_se", "default", "../../etc").is_err());
        assert!(resolve_app_dir(&storage, &game, "skyrim_se", "default", "/etc").is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn resolve_mod_opendir_guards_and_resolves() {
        use crate::storage::Storage;
        let root = std::path::PathBuf::from("/tmp/nf_openmod_test");
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        let storage = Storage::with_root(root.clone());
        storage.ensure_layout("skyrim_se").unwrap();
        std::fs::create_dir_all(storage.mod_dir("skyrim_se", "coolsword")).unwrap();
        // Existe: resuelve dentro de mods/.
        let p = resolve_mod_opendir(&storage, "skyrim_se", "coolsword").unwrap();
        assert_eq!(p, storage.mod_dir("skyrim_se", "coolsword"));
        // No existe, traversal e inválidos: error.
        assert!(resolve_mod_opendir(&storage, "skyrim_se", "ausente").is_err());
        assert!(resolve_mod_opendir(&storage, "skyrim_se", "../evil").is_err());
        assert!(resolve_mod_opendir(&storage, "skyrim_se", "..").is_err());
        assert!(resolve_mod_opendir(&storage, "skyrim_se", "a/b").is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Apagar todos los plugins marca los visibles en `disabled_plugins`;
    /// encenderlos lo vacía. Un toggle individual posterior se respeta.
    #[test]
    fn all_plugins_toggle_roundtrip() {
        use crate::storage::Storage;
        let root = std::path::PathBuf::from("/tmp/nf_allplugs_test");
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        let storage = Storage::with_root(root.clone());
        let game = BethesdaGame::skyrim_se();
        let gid = "skyrim_se";
        storage.ensure_layout(gid).unwrap();
        storage.ensure_profile(gid, "default").unwrap();
        // Dos mods con un plugin cada uno.
        for (id, plug) in [("m1", "a.esp"), ("m2", "b.esp")] {
            let d = storage.mod_dir(gid, id);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(plug), "fake").unwrap();
        }
        Profile {
            name: "default".into(),
            game_id: gid.into(),
            active_mods: vec!["m1".into(), "m2".into()],
            last_full_order: vec!["m1".into(), "m2".into()],
            disabled_plugins: Vec::new(),
            plugin_order: Vec::new(),
        }
        .save(&storage.profile_path(gid, "default"))
        .unwrap();

        // Apagar todos: los 2 visibles quedan apagados.
        let n = apply_all_plugins_enabled(&storage, &game, gid, "default", false).unwrap();
        assert_eq!(n, 2);
        let p = Profile::load(&storage.profile_path(gid, "default")).unwrap();
        assert_eq!(p.disabled_plugins, vec!["a.esp".to_string(), "b.esp".to_string()]);

        // Encender todos: lista vacía.
        let n = apply_all_plugins_enabled(&storage, &game, gid, "default", true).unwrap();
        assert_eq!(n, 0);
        let p = Profile::load(&storage.profile_path(gid, "default")).unwrap();
        assert!(p.disabled_plugins.is_empty());

        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Guarda el orden normalizando: minúsculas, sin duplicados ni vacíos,
    /// y se conserva en el perfil.
    #[test]
    fn save_plugin_order_normalizes_and_persists() {
        use crate::storage::Storage;
        let root = std::path::PathBuf::from("/tmp/nf_plugorder_test");
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        let storage = Storage::with_root(root.clone());
        let gid = "skyrim_se";
        storage.ensure_layout(gid).unwrap();
        storage.ensure_profile(gid, "default").unwrap();
        Profile {
            name: "default".into(),
            game_id: gid.into(),
            active_mods: Vec::new(),
            last_full_order: Vec::new(),
            disabled_plugins: Vec::new(),
            plugin_order: Vec::new(),
        }
        .save(&storage.profile_path(gid, "default"))
        .unwrap();

        let n = save_plugin_order(
            &storage,
            gid,
            "default",
            vec![
                "  Child.ESP ".into(),
                "".into(),
                "child.esp".into(), // duplicado (case-insensitive)
                "parent.esm".into(),
            ],
        )
        .unwrap();
        assert_eq!(n, 2);
        let p = Profile::load(&storage.profile_path(gid, "default")).unwrap();
        assert_eq!(p.plugin_order, vec!["child.esp".to_string(), "parent.esm".to_string()]);

        std::fs::remove_dir_all(&root).unwrap();
    }
}
