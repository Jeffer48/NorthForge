use std::path::PathBuf;

use anyhow::Result;

/// Layout en disco bajo un root GENERAL configurable:
///
/// ```text
/// <root>/
///   games/<game_id>/
///     mods/<mod_id>/       # lowerdir listo para FUSE
///     downloads/           # .zip/.7z originales
///     profiles/<nombre>/
///       profile.json       # active_mods + last_full_order
///       overwrite/         # upperdir FUSE (por perfil: lo generado no cruza perfiles)
///       work/              # workdir overlayfs
///       mount.json         # marcador de montaje activo
///       inis/              # INIs del juego por perfil
///       saves/             # saves por perfil (opcional)
/// ```
#[derive(Debug, Clone)]
pub struct Storage {
    pub root: PathBuf,
}

impl Storage {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn from_settings() -> Result<Self> {
        let s = crate::settings::Settings::load()?;
        Ok(Self::new(s.mods_root))
    }

    /// Permite redirigir el root (tests, flag CLI) sin tocar settings.json.
    pub fn with_root(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn game_dir(&self, game_id: &str) -> PathBuf {
        self.root.join("games").join(game_id)
    }

    pub fn mods_dir(&self, game_id: &str) -> PathBuf {
        self.game_dir(game_id).join("mods")
    }

    pub fn mod_dir(&self, game_id: &str, mod_id: &str) -> PathBuf {
        self.mods_dir(game_id).join(mod_id)
    }

    pub fn downloads_dir(&self, game_id: &str) -> PathBuf {
        self.game_dir(game_id).join("downloads")
    }

    /// Casa de un perfil: todo lo suyo vive aquí dentro.
    pub fn profile_home(&self, game_id: &str, profile: &str) -> PathBuf {
        self.profiles_dir(game_id).join(profile)
    }

    pub fn profile_overwrite_dir(&self, game_id: &str, profile: &str) -> PathBuf {
        self.profile_home(game_id, profile).join("overwrite")
    }

    /// workdir de overlayfs (mismo filesystem que overwrite, siempre vacío).
    pub fn profile_work_dir(&self, game_id: &str, profile: &str) -> PathBuf {
        self.profile_home(game_id, profile).join("work")
    }

    pub fn profile_inis_dir(&self, game_id: &str, profile: &str) -> PathBuf {
        self.profile_home(game_id, profile).join("inis")
    }

    pub fn profile_saves_dir(&self, game_id: &str, profile: &str) -> PathBuf {
        self.profile_home(game_id, profile).join("saves")
    }

    pub fn profile_mount_path(&self, game_id: &str, profile: &str) -> PathBuf {
        self.profile_home(game_id, profile).join("mount.json")
    }

    pub fn profiles_dir(&self, game_id: &str) -> PathBuf {
        self.game_dir(game_id).join("profiles")
    }

    pub fn profile_path(&self, game_id: &str, name: &str) -> PathBuf {
        self.profile_home(game_id, name).join("profile.json")
    }

    /// Nombres de perfil válidos (sin separadores ni `..`).
    pub fn valid_profile_name(name: &str) -> bool {
        let t = name.trim();
        !t.is_empty()
            && t.len() <= 64
            && !t.contains('/')
            && !t.contains('\\')
            && t != "."
            && t != ".."
    }

    /// IDs de mod válidos: un solo componente de ruta. Sin esto, un id con
    /// `..` o `/` escaparía de `mods/` (y `remove_dir_all` borraría fuera).
    pub fn valid_mod_id(id: &str) -> bool {
        let t = id.trim();
        !t.is_empty()
            && t.len() <= 128
            && !t.contains('/')
            && !t.contains('\\')
            && !t.contains('\0')
            && t != "."
            && t != ".."
    }

    /// Lista los perfiles existentes de un juego (nombres de dirs con profile.json).
    pub fn list_profiles(&self, game_id: &str) -> Vec<String> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(self.profiles_dir(game_id)) else {
            return out;
        };
        for e in entries.filter_map(|e| e.ok()) {
            let p = e.path();
            if p.is_dir() && p.join("profile.json").is_file() {
                out.push(e.file_name().to_string_lossy().into_owned());
            }
        }
        out.sort();
        out
    }

    /// Staging temporal de ingesta (se borra tras normalizar).
    /// Cada llamada crea un subdir ÚNICO (el llamante lo limpia).
    pub fn new_staging(&self) -> Result<(String, PathBuf)> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static CTR: AtomicU64 = AtomicU64::new(0);
        let base = dirs::cache_dir().unwrap_or_else(std::env::temp_dir);
        let parent = base.join("northforge").join("staging");
        std::fs::create_dir_all(&parent)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let id = format!(
            "ingest-{}-{}-{}",
            std::process::id(),
            nanos,
            CTR.fetch_add(1, Ordering::SeqCst)
        );
        let dir = parent.join(&id);
        std::fs::create_dir_all(&dir)?;
        Ok((id, dir))
    }

    /// Dir padre de todos los stagings (para validar ids y barrer abandonos).
    pub fn staging_parent() -> Result<PathBuf> {
        let base = dirs::cache_dir().unwrap_or_else(std::env::temp_dir);
        Ok(base.join("northforge").join("staging"))
    }

    /// Resuelve un staging_id validando que no escape del padre.
    pub fn resolve_staging(staging_id: &str) -> Result<PathBuf> {
        if staging_id.is_empty()
            || staging_id.contains('/')
            || staging_id.contains('\\')
            || staging_id.contains("..")
        {
            anyhow::bail!("staging_id inválido");
        }
        let p = Self::staging_parent()?.join(staging_id);
        anyhow::ensure!(p.is_dir(), "staging no encontrado o ya procesado");
        Ok(p)
    }

    /// Borra stagings abandonados (p.ej. wizard cancelado cerrando la app).
    /// Devuelve cuántos limpió.
    pub fn sweep_stagings() -> usize {
        let Ok(parent) = Self::staging_parent() else {
            return 0;
        };
        let Ok(entries) = std::fs::read_dir(&parent) else {
            return 0;
        };
        let mut n = 0;
        for e in entries.filter_map(|e| e.ok()) {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false)
                && std::fs::remove_dir_all(e.path()).is_ok()
            {
                n += 1;
            }
        }
        n
    }

    /// Crea toda la estructura para un juego.
    pub fn ensure_layout(&self, game_id: &str) -> Result<()> {
        for d in [
            self.mods_dir(game_id),
            self.downloads_dir(game_id),
            self.profiles_dir(game_id),
        ] {
            std::fs::create_dir_all(&d)?;
        }
        Ok(())
    }

    /// Crea la casa de un perfil (overwrite/work/inis).
    pub fn ensure_profile(&self, game_id: &str, profile: &str) -> Result<()> {
        for d in [
            self.profile_overwrite_dir(game_id, profile),
            self.profile_work_dir(game_id, profile),
            self.profile_inis_dir(game_id, profile),
        ] {
            std::fs::create_dir_all(&d)?;
        }
        Ok(())
    }

    /// Migración al layout por perfil:
    /// - `<name>.json` -> `<name>/profile.json`
    /// - `overwrite/`, `work/` sueltos -> `profiles/default/`
    pub fn migrate_profile_dirs(&self, game_id: &str) -> Result<()> {
        self.ensure_layout(game_id)?;
        let pdir = self.profiles_dir(game_id);
        // 1. Perfiles-archivo a perfiles-directorio.
        if pdir.is_dir() {
            let entries: Vec<_> = std::fs::read_dir(&pdir)
                .map(|rd| rd.filter_map(|e| e.ok()).collect())
                .unwrap_or_default();
            for e in entries {
                let p = e.path();
                if p.is_file() && p.extension().and_then(|x| x.to_str()) == Some("json") {
                    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                        if Self::valid_profile_name(stem) {
                            let home = self.profile_home(game_id, stem);
                            std::fs::create_dir_all(&home)?;
                            let dest = home.join("profile.json");
                            if !dest.exists() {
                                std::fs::rename(&p, &dest)?;
                            }
                        }
                    }
                }
            }
        }
        // 2. overwrite/work sueltos -> default/.
        for (old, new_fn) in [
            (
                self.game_dir(game_id).join("overwrite"),
                self.profile_overwrite_dir(game_id, "default"),
            ),
            (
                self.game_dir(game_id).join("work"),
                self.profile_work_dir(game_id, "default"),
            ),
        ] {
            if old.is_dir() && !new_fn.exists() {
                if let Some(parent) = new_fn.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::rename(&old, &new_fn)?;
            }
        }
        self.ensure_profile(game_id, "default")?;
        Ok(())
    }

    /// Construye `lower_dirs` FUSE a partir del orden de carga del perfil:
    /// el perfil va de arriba (carga primero) a abajo (carga último y gana),
    /// así que se invierte para que `lower_dirs[0]` sea el que gana
    /// (semántica overlayfs: el primero de `lowerdir=a:b:c` prevalece).
    pub fn resolve_lowerdirs(&self, game_id: &str, ordered_ids: &[String]) -> Vec<PathBuf> {
        ordered_ids
            .iter()
            .rev()
            .map(|id| self.mod_dir(game_id, id))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_id_rejects_traversal() {
        for bad in ["", " ", ".", "..", "../x", "a/b", "a\\b", "x\0y", &"m".repeat(129)] {
            assert!(!Storage::valid_mod_id(bad), "debió rechazar {bad:?}");
        }
        for ok in ["coolsword", "mod-2", "mi_mod.1", "a..b", "..."] {
            assert!(Storage::valid_mod_id(ok), "debió aceptar {ok:?}");
        }
    }

    #[test]
    fn profile_name_rejects_traversal() {
        for bad in ["", ".", "..", "../x", "a/b", "a\\b"] {
            assert!(!Storage::valid_profile_name(bad), "debió rechazar {bad:?}");
        }
        assert!(Storage::valid_profile_name("default"));
    }
}
