use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use walkdir::WalkDir;

use crate::data::Profile;
use crate::games::{BethesdaGame, GameAdapter};
use crate::steam;
use crate::storage::Storage;

/// Usuario Wine estándar en prefijos Proton.
const PREFIX_USER: &str = "steamuser";

/// `plugins.txt` dentro del prefix:
/// `pfx/drive_c/users/steamuser/AppData/Local/<juego>/plugins.txt`
///
/// En ext4 el casing importa: si el juego ya creó el archivo (Skyrim SE
/// escribe `Plugins.txt` con mayúscula), se reutiliza SU nombre exacto;
/// si no, se crea `plugins.txt`.
pub fn plugins_txt_path(prefix: &Path, game: &BethesdaGame) -> PathBuf {
    let dir = prefix
        .join("drive_c")
        .join("users")
        .join(PREFIX_USER)
        .join("AppData")
        .join("Local")
        .join(game.definition().local_appdata_dir);
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.filter_map(|e| e.ok()) {
            if e.file_name().to_string_lossy().to_ascii_lowercase() == "plugins.txt" {
                return e.path();
            }
        }
    }
    dir.join("plugins.txt")
}

/// Escanea los `lower_dirs` y devuelve los plugins en orden de carga.
///
/// Recibe lowerdirs en orden FUSE (índice 0 = gana conflictos) y los recorre
/// al revés para emitir orden de carga: el primero del perfil queda primero
/// en `plugins.txt` (carga primero) y el que gana queda ÚLTIMO (en Bethesda,
/// lo último cargado gana). Deduplica por nombre en minúsculas: si dos mods
/// traen el mismo plugin, queda en la posición del que carga ÚLTIMO
/// (coherente con lo que verá el juego vía overlay).
/// `disabled` excluye plugins apagados individualmente (en minúsculas).
/// `preferred` impone el orden explícito del perfil (nombres en minúsculas);
/// los plugins visibles no listados se añaden al final en el orden derivado.
pub fn scan_plugins(
    lower_dirs: &[PathBuf],
    game: &BethesdaGame,
    disabled: &[String],
    preferred: &[String],
) -> Vec<String> {
    let exts = game.plugin_extensions();
    let mut ordered: Vec<String> = Vec::new();
    // Orden FUSE (gana primero) -> orden de carga (gana último).
    for dir in lower_dirs.iter().rev() {
        let mut found: Vec<String> = WalkDir::new(dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                let ext = e.path().extension()?.to_str()?.to_ascii_lowercase();
                if exts.contains(&ext.as_str()) {
                    Some(name)
                } else {
                    None
                }
            })
            .collect();
        found.sort();
        for name in found {
            let key = name.to_ascii_lowercase();
            if disabled.contains(&key) {
                ordered.retain(|n| n.to_ascii_lowercase() != key);
                continue;
            }
            if let Some(pos) = ordered.iter().position(|n| n.to_ascii_lowercase() == key) {
                ordered.remove(pos);
            }
            ordered.push(name);
        }
    }
    apply_preferred_order(ordered, preferred)
}

/// Reordena una lista de plugins según `preferred` (en minúsculas), dejando
/// al final los no listados en su orden original. Si `preferred` está vacío
/// devuelve la lista tal cual (comportamiento derivado clásico).
pub fn apply_preferred_order(ordered: Vec<String>, preferred: &[String]) -> Vec<String> {
    if preferred.is_empty() {
        return ordered;
    }
    let mut used = vec![false; ordered.len()];
    let mut out: Vec<String> = Vec::with_capacity(ordered.len());
    for want in preferred {
        let want = want.to_ascii_lowercase();
        if let Some(i) = ordered
            .iter()
            .enumerate()
            .find(|(i, n)| !used[*i] && n.to_ascii_lowercase() == want)
            .map(|(i, _)| i)
        {
            used[i] = true;
            out.push(ordered[i].clone());
        }
    }
    for (i, n) in ordered.into_iter().enumerate() {
        if !used[i] {
            out.push(n);
        }
    }
    out
}

/// Escribe `plugins.txt` con el formato estricto del motor: `*Mod.esp` por línea.
/// Conserva las líneas de comentario (`#...`) que el juego escribe al inicio.
pub fn write_plugins_txt(path: &Path, plugins: &[String]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("crear {}", parent.display()))?;
    }
    let mut out = String::new();
    if path.is_file() {
        if let Ok(raw) = fs::read_to_string(path) {
            for line in raw.lines() {
                if line.starts_with('#') {
                    out.push_str(line);
                    out.push('\n');
                } else {
                    break;
                }
            }
        }
    }
    for p in plugins {
        out.push('*');
        out.push_str(p);
        out.push('\n');
    }
    fs::write(path, out).with_context(|| format!("escribir {}", path.display()))?;
    Ok(())
}

/// Escribe `plugins.txt` y asegura `bEnableFileSelection=1` (best-effort:
/// sin eso el juego puede ignorar `plugins.txt`; lo piden las guías de VR).
pub fn write_plugins_and_enable(
    prefix: &Path,
    game: &BethesdaGame,
    plugins: &[String],
) -> Result<PathBuf> {
    let dest = plugins_txt_path(prefix, game);
    write_plugins_txt(&dest, plugins)?;
    let prefs = crate::inis::my_games_dir(prefix, game).join(game.definition().prefs_file);
    if let Err(e) = crate::inis::ensure_file_selection(&prefs) {
        tracing::warn!("no se pudo asegurar bEnableFileSelection: {e:#}");
    }
    Ok(dest)
}

/// Flujo completo: perfil -> lowerdirs -> scan -> `plugins.txt` en el prefix.
///
/// `prefix_override` permite inyectar un prefix falso (tests/demo). Si es
/// `None`, se busca el prefix real del juego instalado.
pub fn sync_plugins(
    storage: &Storage,
    game: &BethesdaGame,
    profile_name: &str,
    prefix_override: Option<PathBuf>,
) -> Result<PathBuf> {
    let game_id = game.definition().id;
    let ppath = storage.profile_path(game_id, profile_name);
    let profile = Profile::load(&ppath)?;
    anyhow::ensure!(
        profile.game_id == game_id,
        "el perfil {} es de {} pero se pidió {}",
        profile_name,
        profile.game_id,
        game_id
    );

    let lower_dirs = storage.resolve_lowerdirs(game_id, &profile.active_mods);
    for d in &lower_dirs {
        anyhow::ensure!(d.is_dir(), "mod no instalado: {}", d.display());
    }

    let prefix = match prefix_override {
        Some(p) => p,
        None => steam::find_prefix(game.definition().steam_app_id)
            .with_context(|| format!("prefix no encontrado para {} (¿juego instalado en Steam?)", game.definition().display_name))?,
    };

    let plugins = scan_plugins(&lower_dirs, game, &profile.disabled_plugins, &profile.plugin_order);
    let dest = write_plugins_and_enable(&prefix, game, &plugins)?;
    println!(
        "[bethesda] {} plugins -> {}",
        plugins.len(),
        dest.display()
    );
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::apply_preferred_order;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn empty_preferred_keeps_derived_order() {
        let derived = s(&["a.esp", "b.esp", "c.esp"]);
        assert_eq!(apply_preferred_order(derived.clone(), &[]), derived);
    }

    #[test]
    fn preferred_reorders_and_appends_unknown() {
        let derived = s(&["a.esp", "b.esp", "c.esp", "d.esp"]);
        // Preferencia: c, a; el resto (b, d) al final en su orden original.
        let out = apply_preferred_order(derived, &s(&["c.esp", "a.esp"]));
        assert_eq!(out, s(&["c.esp", "a.esp", "b.esp", "d.esp"]));
    }

    #[test]
    fn preferred_is_case_insensitive_and_ignores_missing() {
        let derived = s(&["A.ESP", "b.esp"]);
        // Nombres en minúsculas + uno inexistente: no debe fallar ni duplicar.
        let out = apply_preferred_order(derived, &s(&["b.esp", "nope.esp", "a.esp"]));
        assert_eq!(out, s(&["b.esp", "A.ESP"]));
    }
}

#[cfg(test)]
mod vr_tests {
    use super::plugins_txt_path;

    #[test]
    fn plugins_txt_path_vr_uses_skyrim_vr_appdata() {
        let game = crate::games::BethesdaGame::skyrim_vr();
        let pfx = std::path::PathBuf::from("/tmp/nf_vr_pfx_nonexistent");
        let p = plugins_txt_path(&pfx, &game);
        let s = p.to_string_lossy();
        assert!(s.contains("AppData/Local/Skyrim VR"), "{s}");
        assert!(s.ends_with("plugins.txt"), "{s}");
    }
}
