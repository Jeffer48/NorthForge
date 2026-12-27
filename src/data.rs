use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Metadatos de un mod instalado. Se guarda como `mods/<id>/mod.json`.
/// `id` es inmutable (carpeta); `display_name` es un alias solo visible.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModMetadata {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
}

impl ModMetadata {
    /// Nombre efectivo para mostrar (alias si hay).
    pub fn effective_name(&self) -> &str {
        self.display_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.name)
    }
}

/// Perfil: lista ordenada de IDs activos, de arriba a abajo = orden de carga.
/// El primero (N.º 1) carga primero; el último carga al final y gana conflictos.
/// `last_full_order` recuerda el orden de TODOS los mods conocidos para que
/// desactivar/activar no pierda posiciones.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub game_id: String,
    pub active_mods: Vec<String>,
    #[serde(default)]
    pub last_full_order: Vec<String>,
    /// Plugins desactivados individualmente (nombres en minúsculas).
    /// No salen en `plugins.txt` aunque su mod esté activo.
    #[serde(default)]
    pub disabled_plugins: Vec<String>,
    /// Orden de carga de plugins explícito (nombres en minúsculas), análogo a
    /// `last_full_order` para mods. Vacío = derivar del orden de mods.
    #[serde(default)]
    pub plugin_order: Vec<String>,
}

/// Orden COMPLETO nuevo (DnD sobre toda la lista, activos y desactivados).
/// Conserva el conjunto habilitado actual y recalcula `active_mods` como la
/// subsecuencia habilitada de `full` (mismo orden relativo).
/// Devuelve (active, full).
pub fn apply_full_order(
    ids: Vec<String>,
    installed: &[String],
    old_full: &[String],
    enabled: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut full: Vec<String> = Vec::new();
    for id in ids.iter().chain(old_full.iter()).chain(installed.iter()) {
        if installed.contains(id) && !full.contains(id) {
            full.push(id.clone());
        }
    }
    let active = full
        .iter()
        .filter(|id| enabled.contains(id))
        .cloned()
        .collect();
    (active, full)
}

/// Cambio de conjunto (toggles, activar/desactivar todos, borrar):
/// `enabled` es el conjunto habilitado (sin importar su orden interno).
/// El orden manda `old_full`; lo nuevo va al final (alfabético) y `active`
/// se deriva como subsecuencia de `full`, así desactivar NO mueve de sitio.
/// Devuelve (active, full).
pub fn apply_membership(
    mut enabled: Vec<String>,
    installed: &[String],
    old_full: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut full: Vec<String> = old_full
        .iter()
        .filter(|id| installed.contains(id))
        .cloned()
        .collect();
    let mut fresh: Vec<String> = installed
        .iter()
        .filter(|id| !full.contains(id))
        .cloned()
        .collect();
    fresh.sort();
    full.extend(fresh);
    enabled.retain(|id| installed.contains(id));
    let active = full
        .iter()
        .filter(|id| enabled.contains(id))
        .cloned()
        .collect();
    (active, full)
}

/// Siembra inicial para perfiles antiguos sin `last_full_order`:
/// activos en su orden actual + resto alfabético.
pub fn seed_full_order(active: &[String], installed: &[String]) -> Vec<String> {
    let mut full: Vec<String> = active
        .iter()
        .filter(|id| installed.contains(id))
        .cloned()
        .collect();
    let mut rest: Vec<String> = installed
        .iter()
        .filter(|id| !full.contains(id))
        .cloned()
        .collect();
    rest.sort();
    full.extend(rest);
    full
}

impl ModMetadata {
    pub fn path_for(mod_dir: &Path) -> std::path::PathBuf {
        mod_dir.join("mod.json")
    }

    pub fn save(&self, mod_dir: &Path) -> Result<()> {
        let raw = serde_json::to_string_pretty(self)?;
        std::fs::write(Self::path_for(mod_dir), raw)?;
        Ok(())
    }

    pub fn load(mod_dir: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(Self::path_for(mod_dir))
            .with_context(|| format!("leer {}", Self::path_for(mod_dir).display()))?;
        Ok(serde_json::from_str(&raw)?)
    }
}

impl Profile {
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let raw = serde_json::to_string_pretty(self)?;
        std::fs::write(path, raw)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("leer perfil {}", path.display()))?;
        Ok(serde_json::from_str(&raw)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn deactivate_keeps_position_and_reactivate_restores() {
        // full = [a, b, c], enabled = [a, b, c].
        let installed = s(&["a", "b", "c"]);
        let (active, full) = apply_membership(s(&["a", "b", "c"]), &installed, &[]);
        assert_eq!(active, s(&["a", "b", "c"]));
        assert_eq!(full, s(&["a", "b", "c"]));

        // Desactivar b: active pierde b pero full lo mantiene en su sitio.
        let (active, full) = apply_membership(s(&["a", "c"]), &installed, &full);
        assert_eq!(active, s(&["a", "c"]));
        assert_eq!(full, s(&["a", "b", "c"]));

        // Reactivar b: vuelve al índice 1, NO al final.
        let (active, _) = apply_membership(s(&["a", "c", "b"]), &installed, &full);
        assert_eq!(active, s(&["a", "b", "c"]));

        // Desactivar todo conserva `full`; reactivar todo restaura el orden.
        let (active, full) = apply_membership(vec![], &installed, &full);
        assert!(active.is_empty());
        assert_eq!(full, s(&["a", "b", "c"]));
        let (active, _) = apply_membership(s(&["a", "b", "c"]), &installed, &full);
        assert_eq!(active, s(&["a", "b", "c"]));
    }

    #[test]
    fn new_mod_goes_last_and_keeps_order() {
        let installed = s(&["a", "b", "c"]);
        let (_, full) = apply_membership(s(&["a", "b", "c"]), &installed, &[]);
        // Aparece 'd' instalado: al final.
        let installed2 = s(&["a", "b", "c", "d"]);
        let (active, full) = apply_membership(s(&["a", "b", "c", "d"]), &installed2, &full);
        assert_eq!(full, s(&["a", "b", "c", "d"]));
        assert_eq!(active, s(&["a", "b", "c", "d"]));
    }

    #[test]
    fn full_order_reorder_keeps_enabled_subsequence() {
        let installed = s(&["a", "b", "c"]);
        // full = [a, b, c]; b desactivado.
        let (_, full) = apply_membership(s(&["a", "c"]), &installed, &s(&["a", "b", "c"]));
        assert_eq!(full, s(&["a", "b", "c"]));
        // Reordena todo a [c, b, a]: active sigue el orden de full.
        let (active, full) =
            apply_full_order(s(&["c", "b", "a"]), &installed, &full, &s(&["a", "c"]));
        assert_eq!(full, s(&["c", "b", "a"]));
        assert_eq!(active, s(&["c", "a"]));
    }

    #[test]
    fn old_profiles_without_full_order_still_load() {
        let raw = r#"{"name":"default","game_id":"skyrim_se","active_mods":["x"]}"#;
        let p: Profile = serde_json::from_str(raw).unwrap();
        assert!(p.last_full_order.is_empty());
        assert!(p.disabled_plugins.is_empty());
        assert!(p.plugin_order.is_empty());
        assert_eq!(p.active_mods, vec!["x".to_string()]);
    }
}
