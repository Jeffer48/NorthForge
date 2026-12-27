// Seams para Fase 2/3 y futuros juegos: intencionalmente sin usar en Fase 1.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// Definición de un juego soportado.
///
/// Bethesda es la primera implementación; futuros juegos Proton/Nexus-like
/// solo añaden una entrada aquí + su adapter (Fase 3), reutilizando el
/// motor `overlay` sin cambios.
#[derive(Debug, Clone)]
pub struct GameDefinition {
    /// id interno, p.ej. `skyrim_se`, `skyrim_vr`.
    pub id: &'static str,
    pub display_name: &'static str,
    /// Steam App ID para `compatdata/<APP_ID>/pfx` y `steam -applaunch`.
    pub steam_app_id: u32,
    /// Ruta de datos dentro de la instalación, p.ej. `Data`.
    pub data_rel_path: &'static str,
    /// Carpeta bajo `AppData/Local/` donde el juego lee `plugins.txt`
    /// (Bethesda). Ej. Skyrim SE: `Skyrim Special Edition`.
    pub local_appdata_dir: &'static str,
    /// Carpeta bajo `steamapps/common/` con la instalación del juego.
    pub install_dir_name: &'static str,
    /// Carpeta de INIs/saves en `Documents/My Games/` dentro del prefix.
    pub my_games_dir: &'static str,
    /// Prefs con la sección [Display] (resolución, pantalla completa).
    pub prefs_file: &'static str,
    /// Ejecutables del juego (para detectar si está corriendo antes de montar).
    pub exe_names: &'static [&'static str],
    /// Loader del script extender (SKSE/F4SE). Vacío si el juego no tiene.
    pub skse_loader: &'static str,
}

impl GameDefinition {
    /// Skyrim Special Edition (Bethesda, primera implementación).
    pub fn skyrim_se() -> Self {
        Self {
            id: "skyrim_se",
            display_name: "Skyrim Special Edition",
            steam_app_id: 489830,
            data_rel_path: "Data",
            local_appdata_dir: "Skyrim Special Edition",
            install_dir_name: "Skyrim Special Edition",
            my_games_dir: "Skyrim Special Edition",
            prefs_file: "SkyrimPrefs.ini",
            exe_names: &["SkyrimSE.exe"],
            skse_loader: "skse64_loader.exe",
        }
    }

    /// Skyrim VR (SKSEVR; motor 1.4.15, sin soporte ESL de fábrica).
    pub fn skyrim_vr() -> Self {
        Self {
            id: "skyrim_vr",
            display_name: "Skyrim VR",
            steam_app_id: 611670,
            data_rel_path: "Data",
            local_appdata_dir: "Skyrim VR",
            install_dir_name: "SkyrimVR",
            my_games_dir: "Skyrim VR",
            prefs_file: "SkyrimPrefs.ini",
            exe_names: &["SkyrimVR.exe"],
            skse_loader: "sksevr_loader.exe",
        }
    }

    /// Resuelve el `target_mount` (dir `Data/` real del juego) desde la raíz
    /// de instalación.
    pub fn resolve_data_dir(&self, install_root: &Path) -> PathBuf {
        install_root.join(self.data_rel_path)
    }
}

/// Registro de juegos soportados, en el orden que muestra la UI.
/// Punto único para añadir juegos: definición + esta lista.
///
/// Fallout 4 no se incluye todavía: no se ha probado su compatibilidad real
/// (F4SE, plugins, formato de guardado) y no debe ofrecerse como opción.
pub fn supported_games() -> Vec<GameDefinition> {
    vec![GameDefinition::skyrim_se(), GameDefinition::skyrim_vr()]
}

/// Ids soportados (para migraciones/iteraciones).
pub fn supported_game_ids() -> Vec<&'static str> {
    supported_games().iter().map(|g| g.id).collect()
}

/// Seam para Fase 3: cada juego define cómo escribe su load order
/// (`plugins.txt` en Bethesda, otro mecanismo en otros juegos) y cómo se lanza.
pub trait GameAdapter {
    fn definition(&self) -> &GameDefinition;
    /// Extensiones de plugins de este juego (Bethesda: esm/esp/esl).
    fn plugin_extensions(&self) -> &[&str];
}

#[derive(Debug, Clone)]
pub struct BethesdaGame(pub GameDefinition);

impl BethesdaGame {
    pub fn skyrim_se() -> Self {
        Self(GameDefinition::skyrim_se())
    }

    pub fn skyrim_vr() -> Self {
        Self(GameDefinition::skyrim_vr())
    }

    /// Resuelve un juego por id de Northforge.
    /// Punto único de extensión para futuros juegos.
    pub fn by_id(id: &str) -> anyhow::Result<Self> {
        match id {
            "skyrim_se" => Ok(Self::skyrim_se()),
            "skyrim_vr" => Ok(Self::skyrim_vr()),
            other => anyhow::bail!(
                "juego desconocido: {other} (soportados: skyrim_se, skyrim_vr)"
            ),
        }
    }
}

impl GameAdapter for BethesdaGame {
    fn definition(&self) -> &GameDefinition {
        &self.0
    }

    fn plugin_extensions(&self) -> &[&str] {
        &["esm", "esp", "esl"]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skyrim_vr_definition_is_correct() {
        let g = BethesdaGame::by_id("skyrim_vr").unwrap();
        let d = g.definition();
        assert_eq!(d.steam_app_id, 611670);
        assert_eq!(d.install_dir_name, "SkyrimVR");
        assert_eq!(d.local_appdata_dir, "Skyrim VR");
        assert_eq!(d.my_games_dir, "Skyrim VR");
        assert_eq!(d.exe_names, &["SkyrimVR.exe"]);
        assert_eq!(d.skse_loader, "sksevr_loader.exe");
    }

    #[test]
    fn registry_ids_all_resolve() {
        for d in supported_games() {
            let g = BethesdaGame::by_id(d.id).expect("by_id del registro");
            assert_eq!(g.definition().id, d.id);
        }
        assert!(BethesdaGame::by_id("nope").is_err());
    }
}
