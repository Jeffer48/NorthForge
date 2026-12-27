use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use walkdir::WalkDir;

use crate::games::{BethesdaGame, GameAdapter};
use crate::storage::Storage;

/// Diagnóstico: conflictos de archivos, masters de plugins y límites.
///
/// Todo case-insensitive en nombres (los mods van normalizados a minúsculas).

/// Límite clásico de plugins completos (ESM+ESP) en Bethesda.
pub const FULL_PLUGIN_LIMIT: usize = 254;

/// Un plugin detectado con su mod proveedor y sus masters.
#[derive(Debug, Clone)]
pub struct PluginInfo {
    pub name: String,
    pub mod_id: String,
    pub path: PathBuf,
    pub kind: PluginKind,
    pub masters: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginKind {
    Full, // esm/esp
    Light, // esl
}

impl PluginKind {
    fn of(name: &str) -> Option<Self> {
        let ext = Path::new(name)
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "esm" | "esp" => Some(PluginKind::Full),
            "esl" => Some(PluginKind::Light),
            _ => None,
        }
    }
}

/// Lee los masters (MAST) de la cabecera TES4 de un plugin.
/// Parser tolerante: solo recorre la cabecera (DataSize del TES4).
///
/// Lee ÚNICAMENTE la cabecera, no el plugin entero (los .esm grandes harían
/// esto carísimo; se llama por cada plugin en cada refresco de la UI).
pub fn read_masters(path: &Path) -> Result<Vec<String>> {
    /// Tope defensivo para un DataSize corrupto/absurdo (las cabeceras reales
    /// son de unos pocos KB).
    const MAX_HEADER: usize = 16 * 1024 * 1024;

    use std::io::Read;
    let mut f = std::fs::File::open(path)
        .with_context(|| format!("abrir {}", path.display()))?;
    let mut head = [0u8; 24];
    f.read_exact(&mut head)
        .with_context(|| format!("leer cabecera de {}", path.display()))?;
    anyhow::ensure!(&head[0..4] == b"TES4", "sin cabecera TES4");
    let data_size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    let want = data_size.min(MAX_HEADER);
    let mut body = vec![0u8; want];
    let mut got = 0usize;
    while got < want {
        let n = f
            .read(&mut body[got..])
            .with_context(|| format!("leer cabecera de {}", path.display()))?;
        if n == 0 {
            break;
        }
        got += n;
    }
    body.truncate(got);
    let mut bytes = head.to_vec();
    bytes.extend_from_slice(&body);

    let end = bytes.len();
    let mut masters = Vec::new();
    let mut pos = 24usize;
    while pos + 6 <= end {
        let tag = &bytes[pos..pos + 4];
        if tag == b"XXXX" {
            // Subregistro extendido: XXXX + u16(0) + u32 tamaño real + tag real.
            if pos + 14 > end {
                break;
            }
            let real_size =
                u32::from_le_bytes([bytes[pos + 6], bytes[pos + 7], bytes[pos + 8], bytes[pos + 9]])
                    as usize;
            if &bytes[pos + 10..pos + 14] == b"MAST" {
                let s = pos + 14;
                let e = (s + real_size).min(end);
                masters.push(cstr(&bytes[s..e]));
            }
            pos += 14 + real_size;
            continue;
        }
        let size = u16::from_le_bytes([bytes[pos + 4], bytes[pos + 5]]) as usize;
        if tag == b"MAST" {
            let s = pos + 6;
            let e = (s + size).min(end);
            masters.push(cstr(&bytes[s..e]));
        }
        pos += 6 + size;
    }
    Ok(masters)
}

fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().to_string()
}

/// Plugins visibles por el overlay (el de mayor prioridad gana),
/// con su mod proveedor. Respeta `disabled` (nombres en minúsculas).
pub fn collect_plugins(
    storage: &Storage,
    game: &BethesdaGame,
    game_id: &str,
    active_mods: &[String],
    disabled: &HashSet<String>,
) -> Vec<PluginInfo> {
    let exts = game.plugin_extensions();
    // De menor a mayor prioridad: el último visto gana (coherente overlay).
    let lower: Vec<PathBuf> = active_mods
        .iter()
        .map(|id| storage.mod_dir(game_id, id))
        .collect();
    let mut by_name: HashMap<String, PluginInfo> = HashMap::new();
    for dir in lower.iter() {
        let mod_id = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("?")
            .to_string();
        let Ok(entries) = WalkDir::new(dir).into_iter().collect::<Result<Vec<_>, _>>() else {
            continue;
        };
        let mut found: Vec<PathBuf> = entries
            .into_iter()
            .filter(|e| e.file_type().is_file())
            .map(|e| e.path().to_path_buf())
            .filter(|p| {
                p.extension()
                    .and_then(|x| x.to_str())
                    .map(|x| exts.contains(&x.to_ascii_lowercase().as_str()))
                    .unwrap_or(false)
            })
            .collect();
        found.sort();
        for p in found {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("?").to_string();
            if disabled.contains(&name.to_ascii_lowercase()) {
                by_name.remove(&name.to_ascii_lowercase());
                continue;
            }
            let kind = match PluginKind::of(&name) {
                Some(k) => k,
                None => continue,
            };
            let masters = read_masters(&p).unwrap_or_default();
            by_name.insert(
                name.to_ascii_lowercase(),
                PluginInfo {
                    name,
                    mod_id: mod_id.clone(),
                    path: p,
                    kind,
                    masters,
                },
            );
        }
    }
    let mut out: Vec<PluginInfo> = by_name.into_values().collect();
    out.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    out
}

/// Orden de carga canónico de los masters oficiales de Bethesda (los que
/// deben ir siempre primero). Otros plugins base/CC no reconocidos se dejan
/// en su orden actual.
fn official_master_rank(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "skyrim.esm" => Some(0),
        "update.esm" => Some(1),
        "dawnguard.esm" => Some(2),
        "hearthfires.esm" => Some(3),
        "dragonborn.esm" => Some(4),
        // Contenido de Creation Club: tras los DLC, antes de los mods.
        n if n.starts_with("cc") && (n.ends_with(".esl") || n.ends_with(".esm")) => Some(100),
        _ => None,
    }
}

/// Masters visibles que aparecen DESPUÉS de su dependiente (riesgo de CTD).
/// Devuelve pares `(plugin, master_desordenado)`.
pub fn find_order_violations(plugins: &[PluginInfo]) -> Vec<(String, String)> {
    let pos: HashMap<String, usize> = plugins
        .iter()
        .enumerate()
        .map(|(i, p)| (p.name.to_ascii_lowercase(), i))
        .collect();
    let mut out = Vec::new();
    for (i, p) in plugins.iter().enumerate() {
        for m in &p.masters {
            let key = m.to_ascii_lowercase();
            if let Some(&mi) = pos.get(&key) {
                if mi > i {
                    out.push((p.name.clone(), m.clone()));
                }
            }
        }
    }
    out
}

/// Orden de carga con los masters antes que sus dependientes.
///
/// - `pinned` (masters oficiales/base del juego) van primero: los
///   reconocidos por [`official_master_rank`] en orden canónico y el resto
///   conservando su orden actual.
/// - El resto se ordena topológicamente de forma estable (Kahn); los masters
///   ausentes se ignoran y un ciclo no cuelga (los sobrantes al final).
pub fn masters_first_order(plugins: &[PluginInfo], pinned: &HashSet<String>) -> Vec<String> {
    let key = |s: &str| s.to_ascii_lowercase();

    // Partición: fijados al frente (oficiales por rango, resto estable).
    let mut pinned_list: Vec<&PluginInfo> = plugins
        .iter()
        .filter(|p| pinned.contains(&key(&p.name)))
        .collect();
    pinned_list.sort_by_key(|p| {
        (
            official_master_rank(&p.name).unwrap_or(999),
            plugins.iter().position(|x| x.name == p.name).unwrap_or(0),
        )
    });

    let free: Vec<&PluginInfo> = plugins
        .iter()
        .filter(|p| !pinned.contains(&key(&p.name)))
        .collect();
    let free_pos: HashMap<String, usize> = free
        .iter()
        .enumerate()
        .map(|(i, p)| (key(&p.name), i))
        .collect();

    // Dependencias internas entre los no fijados.
    let mut deps: Vec<Vec<usize>> = vec![Vec::new(); free.len()];
    let mut indeg = vec![0usize; free.len()];
    for (i, p) in free.iter().enumerate() {
        for m in &p.masters {
            if let Some(&j) = free_pos.get(&key(m)) {
                if j != i && !deps[j].contains(&i) {
                    deps[j].push(i);
                    indeg[i] += 1;
                }
            }
        }
    }
    // Kahn estable: entre los listos, el de menor índice original.
    let mut ready: Vec<usize> = (0..free.len()).filter(|&i| indeg[i] == 0).collect();
    ready.sort_unstable();
    let mut sorted: Vec<usize> = Vec::with_capacity(free.len());
    while !ready.is_empty() {
        let i = ready.remove(0);
        sorted.push(i);
        for &d in &deps[i] {
            indeg[d] -= 1;
            if indeg[d] == 0 {
                ready.push(d);
                ready.sort_unstable();
            }
        }
    }
    // Ciclos: el resto en orden original.
    for i in 0..free.len() {
        if !sorted.contains(&i) {
            sorted.push(i);
        }
    }

    let mut out: Vec<String> = pinned_list.iter().map(|p| p.name.clone()).collect();
    out.extend(sorted.into_iter().map(|i| free[i].name.clone()));
    out
}

/// Conflicto de un archivo: quién lo provee (en orden de carga) y quién gana.
#[derive(Debug, Clone)]
pub struct FileConflict {
    pub rel_path: String,
    pub winner_mod: String,
    /// Proveedores en orden de carga (el último gana).
    pub providers: Vec<String>,
}

/// Escanea archivos superpuestos entre los lowerdirs activos (orden de carga:
/// índice 0 carga primero). Solo cuenta archivos con 2+ proveedores.
pub fn scan_conflicts(lower_dirs: &[PathBuf]) -> Vec<FileConflict> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for dir in lower_dirs.iter() {
        let mod_id = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("?")
            .to_string();
        let Ok(entries) = WalkDir::new(dir).into_iter().collect::<Result<Vec<_>, _>>() else {
            continue;
        };
        let mut files: Vec<String> = entries
            .into_iter()
            .filter(|e| e.file_type().is_file())
            .filter_map(|e| {
                e.path()
                    .strip_prefix(dir)
                    .ok()
                    .map(|r| r.to_string_lossy().to_ascii_lowercase())
            })
            .collect();
        files.sort();
        for f in files {
            // mod.json es metadato nuestro, no del juego.
            if f == "mod.json" {
                continue;
            }
            map.entry(f).or_default().push(mod_id.clone());
        }
    }
    let mut out: Vec<FileConflict> = map
        .into_iter()
        .filter(|(_, v)| v.len() > 1)
        .map(|(rel_path, providers)| {
            let winner_mod = providers.last().cloned().unwrap_or_default();
            FileConflict {
                rel_path,
                winner_mod,
                providers,
            }
        })
        .collect();
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out
}

/// Archivos generados en tiempo de ejecución (upperdir).
#[derive(Debug, Clone)]
pub struct OverwriteFile {
    pub rel_path: String,
    pub size: u64,
}

pub fn list_overwrite(overwrite_dir: &Path) -> Vec<OverwriteFile> {
    let mut out = Vec::new();
    if !overwrite_dir.is_dir() {
        return out;
    }
    for e in WalkDir::new(overwrite_dir).into_iter().filter_map(|e| e.ok()) {
        if !e.file_type().is_file() {
            continue;
        }
        if let Ok(rel) = e.path().strip_prefix(overwrite_dir) {
            out.push(OverwriteFile {
                rel_path: rel.to_string_lossy().to_string(),
                size: e.metadata().map(|m| m.len()).unwrap_or(0),
            });
        }
    }
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_esp_with_masters(path: &Path, masters: &[&str]) {
        // TES4 mínimo: header 24B + subregistros HEDR/MAST/DATA.
        let mut b = Vec::new();
        b.extend_from_slice(b"TES4");
        b.extend_from_slice(&[0u8; 4]); // data_size (se rellena)
        b.extend_from_slice(&[0u8; 16]); // flags/id/timestamp...
        b.extend_from_slice(b"HEDR");
        b.extend_from_slice(&12u16.to_le_bytes());
        b.extend_from_slice(&[0u8; 12]);
        for m in masters {
            b.extend_from_slice(b"MAST");
            let mut name = m.as_bytes().to_vec();
            name.push(0);
            b.extend_from_slice(&(name.len() as u16).to_le_bytes());
            b.extend_from_slice(&name);
            b.extend_from_slice(b"DATA");
            b.extend_from_slice(&8u16.to_le_bytes());
            b.extend_from_slice(&[0u8; 8]);
        }
        let ds = (b.len() - 24) as u32;
        b[4..8].copy_from_slice(&ds.to_le_bytes());
        std::fs::write(path, b).unwrap();
    }

    #[test]
    fn masters_roundtrip_and_missing_detection() {
        let dir = std::path::PathBuf::from("/tmp/nf_masters_test");
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        tiny_esp_with_masters(&dir.join("child.esp"), &["Skyrim.esm", "Update.esm"]);
        tiny_esp_with_masters(&dir.join("plain.esp"), &[]);
        assert_eq!(
            read_masters(&dir.join("child.esp")).unwrap(),
            vec!["Skyrim.esm".to_string(), "Update.esm".to_string()]
        );
        assert!(read_masters(&dir.join("plain.esp")).unwrap().is_empty());
        assert!(read_masters(&dir.join("child.esp")).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn conflicts_find_winner_in_load_order() {        let root = std::path::PathBuf::from("/tmp/nf_conf_test");
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        for m in ["low", "high"] {
            std::fs::create_dir_all(root.join(m)).unwrap();
        }
        std::fs::write(root.join("low/shared.txt"), "low").unwrap();
        std::fs::write(root.join("high/shared.txt"), "high").unwrap();
        std::fs::write(root.join("low/only.txt"), "x").unwrap();
        // Orden de carga: low primero, high último (gana).
        let out = scan_conflicts(&[root.join("low"), root.join("high")]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].rel_path, "shared.txt");
        assert_eq!(out[0].winner_mod, "high");
        assert_eq!(out[0].providers, vec!["low".to_string(), "high".to_string()]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn masters_of_real_ussep_if_present() {
        let Some(data) = dirs::data_dir() else {
            eprintln!("SKIP: sin directorio de datos XDG");
            return;
        };
        let esp = data
            .join("northforge")
            .join("games")
            .join("skyrim_se")
            .join("mods")
            .join("ussep")
            .join("unofficial skyrim special edition patch.esp");
        if !esp.is_file() {
            eprintln!("SKIP: sin USSEP instalado");
            return;
        }
        let masters = read_masters(&esp).unwrap();
        assert!(
            masters.iter().any(|m| m.eq_ignore_ascii_case("skyrim.esm")),
            "USSEP debe requerir Skyrim.esm, fue: {masters:?}"
        );
        assert!(!masters.is_empty());
    }

    // ---------- orden de carga de plugins ----------

    fn pi(name: &str, masters: &[&str]) -> PluginInfo {
        PluginInfo {
            name: name.into(),
            mod_id: "m".into(),
            path: PathBuf::from(format!("/tmp/{name}")),
            kind: PluginKind::Full,
            masters: masters.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn violations_flag_master_after_dependent() {
        // child antes que su master -> violación.
        let bad = vec![pi("child.esp", &["parent.esp"]), pi("parent.esp", &[])];
        let v = find_order_violations(&bad);
        assert_eq!(v, vec![("child.esp".to_string(), "parent.esp".to_string())]);

        // orden correcto -> sin violaciones.
        let good = vec![pi("parent.esp", &[]), pi("child.esp", &["parent.esp"])];
        assert!(find_order_violations(&good).is_empty());
    }

    #[test]
    fn masters_first_sorts_dependencies() {
        // Orden de entrada desordenado; el topológico debe dejar el master antes.
        let input = vec![
            pi("grandchild.esp", &["child.esp"]),
            pi("child.esp", &["parent.esp"]),
            pi("parent.esp", &[]),
            pi("indep.esp", &[]),
        ];
        let out = masters_first_order(&input, &HashSet::new());
        let pos = |n: &str| out.iter().position(|x| x == n).unwrap();
        assert!(pos("parent.esp") < pos("child.esp"));
        assert!(pos("child.esp") < pos("grandchild.esp"));
        assert!(find_order_violations(&masters_by_name(&input, &out)).is_empty());
    }

    /// Reordena `input` según los nombres de `order` (para validar).
    fn masters_by_name(input: &[PluginInfo], order: &[String]) -> Vec<PluginInfo> {
        order
            .iter()
            .filter_map(|n| input.iter().find(|p| &p.name == n).cloned())
            .collect()
    }

    #[test]
    fn pinned_official_masters_go_first_in_canonical_order() {
        let input = vec![
            pi("mod.esp", &[]),
            pi("Dragonborn.esm", &["Skyrim.esm"]),
            pi("Skyrim.esm", &[]),
            pi("Update.esm", &["Skyrim.esm"]),
        ];
        let pinned: HashSet<String> = ["skyrim.esm", "update.esm", "dragonborn.esm"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let out = masters_first_order(&input, &pinned);
        assert_eq!(&out[0], "Skyrim.esm");
        assert_eq!(&out[1], "Update.esm");
        assert_eq!(&out[2], "Dragonborn.esm");
        assert_eq!(&out[3], "mod.esp");
    }

    #[test]
    fn cycle_does_not_hang() {
        let input = vec![
            pi("a.esp", &["b.esp"]),
            pi("b.esp", &["a.esp"]),
            pi("c.esp", &[]),
        ];
        let out = masters_first_order(&input, &HashSet::new());
        assert_eq!(out.len(), 3, "debe conservar todos los plugins");
    }
}
