use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::games::{BethesdaGame, GameAdapter};
use crate::storage::Storage;

/// Intercambio de INIs (y opcionalmente saves) por perfil.
///
/// El juego lee `Documents/My Games/<Juego>/` dentro del prefix. Al cambiar
/// de perfil: lo actual se guarda en `profiles/<viejo>/{inis,saves}` y se
/// restaura lo guardado de `profiles/<nuevo>/`. Si el perfil nuevo no tiene
/// nada guardado, se deja lo del prefix tal cual (lo adopta).

pub fn my_games_dir(prefix: &Path, game: &BethesdaGame) -> PathBuf {
    prefix
        .join("drive_c")
        .join("users")
        .join("steamuser")
        .join("Documents")
        .join("My Games")
        .join(game.definition().my_games_dir)
}

#[derive(Debug, Default)]
pub struct SwapReport {
    pub inis_saved: usize,
    pub inis_restored: usize,
    pub saves_moved: usize,
    pub skipped_no_prefix: bool,
}

fn copy_tree(src: &Path, dst: &Path) -> Result<usize> {
    let mut n = 0;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let from = e.path();
        let to = dst.join(e.file_name());
        if from.is_dir() {
            std::fs::create_dir_all(&to)?;
            n += copy_tree(&from, &to)?;
        } else {
            if let Some(p) = to.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::copy(&from, &to)?;
            n += 1;
        }
    }
    Ok(n)
}

/// Copia top-level `*.ini` + dir `SKSE/` (si existe) de src a dst.
/// Devuelve nº de archivos copiados.
fn copy_ini_layer(src: &Path, dst: &Path) -> Result<usize> {
    let mut n = 0;
    let Ok(entries) = std::fs::read_dir(src) else {
        return Ok(0);
    };
    for e in entries.filter_map(|e| e.ok()) {
        let from = e.path();
        let name_lc = e.file_name().to_string_lossy().to_ascii_lowercase();
        let is_ini = from.is_file() && name_lc.ends_with(".ini");
        let is_skse = from.is_dir() && name_lc == "skse";
        if !is_ini && !is_skse {
            continue;
        }
        let to = dst.join(e.file_name());
        if from.is_dir() {
            std::fs::create_dir_all(&to)?;
            n += copy_tree(&from, &to)?;
        } else {
            std::fs::create_dir_all(dst)?;
            std::fs::copy(&from, &to)?;
            n += 1;
        }
    }
    Ok(n)
}

fn any_ini_saved(dir: &Path) -> bool {
    std::fs::read_dir(dir).map(|rd| rd.filter_map(|e| e.ok()).next().is_some()).unwrap_or(false)
}

/// Asegura `bEnableFileSelection=1` en la sección `[Launcher]` del prefs INI
/// (sin esto el juego puede ignorar `plugins.txt`; lo piden las guías de VR).
/// Preserva comentarios/orden/CRLF y crea la sección si falta. No hace nada si
/// el archivo no existe. Devuelve true si cambió algo.
pub fn ensure_file_selection(prefs_path: &Path) -> Result<bool> {
    if !prefs_path.is_file() {
        return Ok(false);
    }
    let raw = std::fs::read_to_string(prefs_path)?;
    let crlf = raw.contains("\r\n");
    let mut lines: Vec<String> = raw
        .split('\n')
        .map(|l| l.trim_end_matches('\r').to_string())
        .collect();

    // Localiza la sección [Launcher] (case-insensitive).
    let mut launcher_idx = None;
    let mut next_section = None;
    let mut in_section = false;
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            if in_section {
                next_section = Some(i);
                break;
            }
            in_section = t[1..t.len() - 1].eq_ignore_ascii_case("Launcher");
            if in_section {
                launcher_idx = Some(i);
            }
        }
    }

    let mut changed = false;
    if let Some(l0) = launcher_idx {
        let end = next_section.unwrap_or(lines.len());
        let mut found = false;
        for line in lines.iter_mut().take(end).skip(l0 + 1) {
            if let Some(eq) = line.find('=') {
                if line[..eq].trim().eq_ignore_ascii_case("bEnableFileSelection") {
                    if line[eq + 1..].trim() != "1" {
                        *line = format!("{}1", &line[..=eq]);
                        changed = true;
                    }
                    found = true;
                }
            }
        }
        if !found {
            let at = next_section.unwrap_or(lines.len());
            lines.insert(at, "bEnableFileSelection=1".to_string());
            changed = true;
        }
    } else {
        if !lines.is_empty() && !lines.last().map(|l| l.trim().is_empty()).unwrap_or(true) {
            lines.push(String::new());
        }
        lines.push("[Launcher]".to_string());
        lines.push("bEnableFileSelection=1".to_string());
        changed = true;
    }

    if !changed {
        return Ok(false);
    }
    let mut out = lines.join("\n");
    if crlf {
        out = out.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    std::fs::write(prefs_path, out)?;
    tracing::info!("bEnableFileSelection=1 en {}", prefs_path.display());
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub fn swap_profile_docs(
    storage: &Storage,
    game: &BethesdaGame,
    game_id: &str,
    from_profile: &str,
    to_profile: &str,
    prefix: Option<&Path>,
    sync_saves: bool,
) -> Result<SwapReport> {
    let Some(prefix) = prefix else {
        return Ok(SwapReport {
            skipped_no_prefix: true,
            ..Default::default()
        });
    };
    let live = my_games_dir(prefix, game);
    if !live.is_dir() {
        return Ok(SwapReport {
            skipped_no_prefix: true,
            ..Default::default()
        });
    }
    let from_inis = storage.profile_inis_dir(game_id, from_profile);
    let to_inis = storage.profile_inis_dir(game_id, to_profile);
    std::fs::create_dir_all(&from_inis)?;
    std::fs::create_dir_all(&to_inis)?;

    // 1. Guardar lo actual en el perfil viejo.
    let inis_saved = copy_ini_layer(&live, &from_inis)?;
    let mut saves_moved = 0;
    if sync_saves {
        let live_saves = live.join("Saves");
        if live_saves.is_dir() {
            let dst = storage.profile_saves_dir(game_id, from_profile);
            std::fs::create_dir_all(&dst)?;
            // Limpiar destino para reflejo fiel y copiar.
            let _ = std::fs::remove_dir_all(&dst);
            std::fs::create_dir_all(&dst)?;
            saves_moved += copy_tree(&live_saves, &dst)?;
        }
    }

    // 2. Restaurar lo del perfil nuevo (si tiene algo; si no, adopta lo actual).
    let mut inis_restored = 0;
    if any_ini_saved(&to_inis) {
        inis_restored = copy_ini_layer(&to_inis, &live)?;
    }
    if sync_saves {
        let src_saves = storage.profile_saves_dir(game_id, to_profile);
        if src_saves.is_dir() && any_ini_saved(&src_saves) {
            let live_saves = live.join("Saves");
            let _ = std::fs::remove_dir_all(&live_saves);
            std::fs::create_dir_all(&live_saves)?;
            saves_moved += copy_tree(&src_saves, &live_saves)?;
        }
    }

    tracing::info!(
        "inis swap {from_profile} -> {to_profile}: guardados={inis_saved} restaurados={inis_restored} saves={saves_moved}"
    );
    Ok(SwapReport {
        inis_saved,
        inis_restored,
        saves_moved,
        skipped_no_prefix: false,
    })
}

#[cfg(test)]
mod tests {
    use super::ensure_file_selection;
    use std::path::PathBuf;

    fn tmp(name: &str) -> PathBuf {
        let d = PathBuf::from(format!("/tmp/nf_inis_fs_test/{name}"));
        if let Some(p) = d.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let _ = std::fs::remove_file(&d);
        d
    }

    #[test]
    fn sets_launcher_in_existing_section_preserving_rest() {
        let p = tmp("has_launcher.ini");
        std::fs::write(
            &p,
            "; cabecera\r\n[Display]\r\nbFull Screen=0\r\n[Launcher]\r\nbEnableFileSelection=0\r\n",
        )
        .unwrap();
        assert!(ensure_file_selection(&p).unwrap());
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(raw.contains("bEnableFileSelection=1"));
        assert!(!raw.contains("bEnableFileSelection=0"));
        assert!(raw.contains("; cabecera\r\n"));
        assert!(raw.contains("[Display]\r\nbFull Screen=0"));
        // Idempotente.
        assert!(!ensure_file_selection(&p).unwrap());
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn creates_launcher_section_when_missing() {
        let p = tmp("no_launcher.ini");
        std::fs::write(&p, "[Display]\nbFull Screen=1\n").unwrap();
        assert!(ensure_file_selection(&p).unwrap());
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(raw.contains("[Launcher]"));
        assert!(raw.contains("bEnableFileSelection=1"));
        assert!(raw.contains("[Display]"));
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn missing_file_is_noop() {
        let p = tmp("does_not_exist.ini");
        assert!(!ensure_file_selection(&p).unwrap());
    }
}
