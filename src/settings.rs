use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Config global de Northforge. El root es GENERAL (no por juego);
/// dentro se crean las carpetas por juego (ver `storage`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub mods_root: PathBuf,
    /// Overrides manuales por juego: install dir y prefix Proton.
    /// Clave = game_id (`skyrim_se`). Vacío = autodetección.
    #[serde(default)]
    pub install_overrides: HashMap<String, PathBuf>,
    #[serde(default)]
    pub prefix_overrides: HashMap<String, PathBuf>,
    /// Vía de lanzamiento preferida: "skse" (default) o "steam".
    #[serde(default = "default_launch_via")]
    pub launch_via: String,
    /// Último perfil usado por juego (game_id -> perfil). Default: "default".
    #[serde(default)]
    pub last_profile: HashMap<String, String>,
    /// Último juego abierto (para arrancar donde lo dejaste). Default: skyrim_se.
    #[serde(default = "default_last_game")]
    pub last_game: String,
    /// Intercambiar saves al cambiar de perfil (los INIs siempre se swap).
    /// Default false (los saves pesan mucho).
    #[serde(default)]
    pub sync_saves: bool,
    /// Herramientas externas por juego (LOOT, Nemesis…): se ejecutan con el
    /// overlay montado para que vean el Data modeado.
    #[serde(default)]
    pub tools: HashMap<String, Vec<ToolDef>>,
}

/// Herramienta externa ejecutable vía Proton.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub path: PathBuf,
    pub args: String,
}

fn default_launch_via() -> String {
    "skse".into()
}

fn default_last_game() -> String {
    "skyrim_se".into()
}

impl Settings {
    pub fn config_path() -> Result<PathBuf> {
        let base = dirs::config_dir().context("no se pudo resolver XDG_CONFIG_HOME")?;
        Ok(base.join("northforge").join("settings.json"))
    }

    pub fn default_root() -> Result<PathBuf> {
        let base = dirs::data_dir().context("no se pudo resolver XDG_DATA_HOME")?;
        Ok(base.join("northforge"))
    }

    /// Carga settings.json; si no existe, crea el default y lo guarda.
    pub fn load() -> Result<Self> {
        let path = Self::config_path()?;
        if path.is_file() {
            let raw = std::fs::read_to_string(&path)
                .with_context(|| format!("leer {}", path.display()))?;
            let s: Self =
                serde_json::from_str(&raw).with_context(|| "parsear settings.json")?;
            return Ok(s);
        }
        let s = Self {
            mods_root: Self::default_root()?,
            install_overrides: HashMap::new(),
            prefix_overrides: HashMap::new(),
            launch_via: default_launch_via(),
            last_profile: HashMap::new(),
            last_game: default_last_game(),
            sync_saves: false,
            tools: HashMap::new(),
        };
        s.save()?;
        Ok(s)
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::config_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let raw = serde_json::to_string_pretty(self)?;
        std::fs::write(&path, raw)?;
        Ok(())
    }
}
