use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::games::BethesdaGame;
use crate::games::GameAdapter;

/// Lanza el juego vía Steam. Usa `steam -applaunch <APP_ID>` si el binario
/// está en PATH, o el flatpak `com.valvesoftware.Steam` como fallback.
pub fn launch_via_steam(app_id: u32, dry_run: bool) -> Result<()> {
    let (bin, args): (&str, Vec<String>) = if has_bin("steam") {
        ("steam", vec!["-applaunch".into(), app_id.to_string()])
    } else if has_bin("flatpak") {
        (
            "flatpak",
            vec![
                "run".into(),
                "com.valvesoftware.Steam".into(),
                "-applaunch".into(),
                app_id.to_string(),
            ],
        )
    } else {
        anyhow::bail!("ni `steam` ni `flatpak` encontrados en PATH");
    };

    println!("[launch] {bin} {}", args.join(" "));
    tracing::info!("steam launch: {bin} {}", args.join(" "));
    if dry_run {
        return Ok(());
    }
    crate::procenv::command(bin)
        .args(&args)
        .spawn()
        .with_context(|| format!("ejecutar {bin}"))?;
    // No esperamos: Steam queda corriendo con el juego.
    Ok(())
}

fn has_bin(name: &str) -> bool {
    crate::procenv::command("which")
        .arg(name)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

// ---------- SKSE ----------

/// Ruta al loader del script extender si está instalado en `install_dir`.
pub fn skse_loader_path(install_dir: &Path, game: &BethesdaGame) -> Option<PathBuf> {
    let p = install_dir.join(game.definition().skse_loader);
    p.is_file().then(|| p)
}

/// Proton instalados (`steamapps/common/Proton*` con binario `proton`),
/// excluyendo runtimes anti-cheat. Ordenados: Experimental, numéricos
/// desc, resto.
pub fn available_protons() -> Vec<PathBuf> {
    use crate::steam;
    let mut out: Vec<PathBuf> = Vec::new();
    for root in steam::steam_roots() {
        for lib in steam::library_paths(&root) {
            let common = lib.join("steamapps").join("common");
            let Ok(entries) = std::fs::read_dir(&common) else {
                continue;
            };
            for e in entries.filter_map(|e| e.ok()) {
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if !p.is_dir() || !name.starts_with("Proton") {
                    continue;
                }
                if name.contains("BattlEye") || name.contains("EasyAntiCheat") {
                    continue;
                }
                if p.join("proton").is_file() && !out.contains(&p) {
                    out.push(p);
                }
            }
        }
    }
    out.sort_by(|a, b| proton_rank(&name_of(b)).cmp(&proton_rank(&name_of(a))));
    out
}

fn name_of(p: &Path) -> String {
    p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string()
}

/// Mayor = preferido. Experimental > numéricos desc > Hotfix > resto.
fn proton_rank(name: &str) -> (u8, u32) {
    let lower = name.to_ascii_lowercase();
    if lower.contains("experimental") {
        return (3, u32::MAX);
    }
    if lower.contains("hotfix") {
        return (1, u32::MAX);
    }
    // Primer X.Y del nombre ("Proton 9.0 (Beta)" -> 9000).
    let mut parts: Vec<u32> = Vec::new();
    let mut cur = String::new();
    for c in name.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_digit() {
            cur.push(c);
        } else if !cur.is_empty() {
            parts.push(cur.parse().unwrap_or(0));
            cur.clear();
            if parts.len() == 2 {
                break;
            }
        }
    }
    if parts.is_empty() {
        return (0, 0);
    }
    (2, parts[0] * 1000 + parts.get(1).copied().unwrap_or(0))
}

/// Contexto resuelto para lanzar el loader vía Proton.
#[derive(Debug, Clone)]
pub struct SkseLaunch {
    pub proton_bin: PathBuf,
    pub loader: PathBuf,
    /// `<lib>/steamapps/compatdata/<APP_ID>` (padre del pfx).
    pub compatdata_dir: PathBuf,
    pub steam_client: PathBuf,
    pub install_dir: PathBuf,
    /// Steam App ID del juego (necesario para que SKSEVR se inyecte).
    pub app_id: u32,
}

/// Variables de entorno de Steam que el loader de SKSE necesita para
/// inyectarse por el `steam loader`. En VR, sin `SteamAppId`/`SteamGameId`/
/// `SteamOverlayGameId`, `sksevr_1_4_15.dll` no llega a inicializar.
pub fn steam_env_vars(app_id: u32) -> [(&'static str, String); 3] {
    let id = app_id.to_string();
    [
        ("SteamAppId", id.clone()),
        ("SteamGameId", id.clone()),
        ("SteamOverlayGameId", id),
    ]
}

/// Entorno Proton resuelto para ejecutar un exe de Windows.
#[derive(Debug, Clone)]
pub struct ProtonEnv {
    pub proton_bin: PathBuf,
    /// `<lib>/steamapps/compatdata/<APP_ID>` (padre del pfx).
    pub compatdata_dir: PathBuf,
    pub steam_client: PathBuf,
}

/// Mapea un nombre de compat tool de Steam a un Proton instalado:
/// `proton_10` -> "Proton 10.0", `proton_experimental` -> "Proton - Experimental",
/// `GE-Proton11-3` -> carpeta homónima, `proton_hotfix` -> "Proton Hotfix".
pub fn proton_dir_for_tool(name: &str, protons: &[PathBuf]) -> Option<PathBuf> {
    // Coincidencia exacta por nombre de carpeta (cubre GE-Proton*).
    if let Some(p) = protons.iter().find(|p| name_of(p) == name) {
        return Some(p.clone());
    }
    let lower = name.to_ascii_lowercase();
    if lower.contains("experimental") {
        return protons
            .iter()
            .find(|p| name_of(p).to_ascii_lowercase().contains("experimental"))
            .cloned();
    }
    if lower.contains("hotfix") {
        return protons
            .iter()
            .find(|p| name_of(p).to_ascii_lowercase().contains("hotfix"))
            .cloned();
    }
    // proton_<n> -> "Proton <n>..." (excluyendo Experimental/Hotfix).
    let digits: String = lower
        .strip_prefix("proton_")
        .unwrap_or("")
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    let needle = format!("proton {digits}");
    protons
        .iter()
        .find(|p| {
            let nm = name_of(p).to_ascii_lowercase();
            nm.starts_with(&needle) && !nm.contains("experimental") && !nm.contains("hotfix")
        })
        .cloned()
}

/// Proton que Steam tiene configurado para el juego (o el preferido si no hay
/// config) + rutas de compatibilidad para un prefix.
pub fn resolve_proton_env(prefix: &Path, app_id: u32) -> Result<ProtonEnv> {
    use crate::steam;
    let protons = available_protons();
    let configured = steam::configured_proton_name(app_id);
    let proton_dir = configured
        .as_deref()
        .and_then(|n| {
            let d = proton_dir_for_tool(n, &protons);
            if d.is_none() {
                tracing::warn!("Proton configurado '{n}' no encontrado entre los instalados");
            }
            d
        })
        .or_else(|| protons.first().cloned())
        .context("no se encontró ningún Proton instalado")?;
    tracing::info!(
        "Proton para appid {app_id}: config Steam {:?} -> {}",
        configured,
        proton_dir.display()
    );
    let proton_bin = proton_dir.join("proton");
    // compatdata/<APP_ID>/pfx -> compatdata/<APP_ID>
    let compatdata_dir = prefix
        .parent()
        .context("prefix con forma inesperada")?
        .to_path_buf();
    // Cliente Steam dueño de la librería que contiene el compatdata.
    let mut steam_client = steam::steam_roots().into_iter().next().context("sin Steam")?;
    'outer: for root in steam::steam_roots() {
        for lib in steam::library_paths(&root) {
            if compatdata_dir.starts_with(&lib) {
                steam_client = root;
                break 'outer;
            }
        }
    }
    Ok(ProtonEnv {
        proton_bin,
        compatdata_dir,
        steam_client,
    })
}

pub fn resolve_skse_launch(
    install_dir: &Path,
    prefix: &Path,
    game: &BethesdaGame,
) -> Result<SkseLaunch> {
    let loader = skse_loader_path(install_dir, game).with_context(|| {
        format!(
            "SKSE no instalado: no existe {} en la carpeta del juego",
            game.definition().skse_loader
        )
    })?;
    let env = resolve_proton_env(prefix, game.definition().steam_app_id)?;
    Ok(SkseLaunch {
        proton_bin: env.proton_bin,
        loader,
        compatdata_dir: env.compatdata_dir,
        steam_client: env.steam_client,
        install_dir: install_dir.to_path_buf(),
        app_id: game.definition().steam_app_id,
    })
}

/// Asegura `d3dx9_42=n,b` en `WINEDLLOVERRIDES` para que Proton cargue el
/// preloader nativo de Engine Fixes (Parte 2, en la raíz del juego) en vez de
/// su propia DLL del prefix. Respeta overrides existentes del usuario.
pub fn dll_overrides_with_d3dx9(existing: Option<&str>) -> String {
    match existing.map(str::trim).filter(|s| !s.is_empty()) {
        None => "d3dx9_42=n,b".to_string(),
        Some(v) if v.to_ascii_lowercase().contains("d3dx9_42") => v.to_string(),
        Some(v) => format!("{v};d3dx9_42=n,b"),
    }
}

/// Lanza `skse64_loader.exe` vía Proton. `dry_run` solo imprime el comando.
pub fn launch_skse(ctx: &SkseLaunch, dry_run: bool) -> Result<()> {
    let steam_env = steam_env_vars(ctx.app_id);
    let steam_env_str = steam_env
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ");
    let winedll = dll_overrides_with_d3dx9(std::env::var("WINEDLLOVERRIDES").ok().as_deref());
    println!(
        "[launch] {} WINEDLLOVERRIDES={} STEAM_COMPAT_DATA_PATH={} STEAM_COMPAT_CLIENT_INSTALL_PATH={} {} run {}",
        steam_env_str,
        winedll,
        ctx.compatdata_dir.display(),
        ctx.steam_client.display(),
        ctx.proton_bin.display(),
        ctx.loader.display()
    );
    if dry_run {
        return Ok(());
    }
    let mut cmd = crate::procenv::command(&ctx.proton_bin);
    cmd.arg("run")
        .arg(&ctx.loader)
        .env("STEAM_COMPAT_DATA_PATH", &ctx.compatdata_dir)
        .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", &ctx.steam_client)
        .env("WINEDLLOVERRIDES", &winedll)
        .current_dir(&ctx.install_dir);
    for (key, value) in steam_env_vars(ctx.app_id) {
        cmd.env(key, value);
    }
    cmd.spawn()
        .with_context(|| "ejecutar proton (¿Steam corriendo?)")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{dll_overrides_with_d3dx9, proton_dir_for_tool, proton_rank, steam_env_vars};
    use std::path::PathBuf;

    #[test]
    fn dll_overrides_ensure_native_preloader() {
        assert_eq!(dll_overrides_with_d3dx9(None), "d3dx9_42=n,b");
        assert_eq!(dll_overrides_with_d3dx9(Some("  ")), "d3dx9_42=n,b");
        assert_eq!(
            dll_overrides_with_d3dx9(Some("ddraw=n,b")),
            "ddraw=n,b;d3dx9_42=n,b"
        );
        assert_eq!(
            dll_overrides_with_d3dx9(Some("D3DX9_42=n,b;foo=1")),
            "D3DX9_42=n,b;foo=1"
        );
    }

    #[test]
    fn steam_env_vars_carry_app_id() {
        let vars = steam_env_vars(611670);
        assert_eq!(
            vars,
            [
                ("SteamAppId", "611670".to_string()),
                ("SteamGameId", "611670".to_string()),
                ("SteamOverlayGameId", "611670".to_string()),
            ]
        );
    }

    #[test]
    fn proton_ranking_prefers_experimental_then_newest() {
        let mut names = vec![
            "Proton Hotfix".to_string(),
            "Proton 9.0 (Beta)".to_string(),
            "Proton - Experimental".to_string(),
            "Proton 10.0".to_string(),
            "Proton 11.0".to_string(),
        ];
        names.sort_by(|a, b| proton_rank(b).cmp(&proton_rank(a)));
        assert_eq!(names[0], "Proton - Experimental");
        assert_eq!(names[1], "Proton 11.0");
        assert_eq!(names[2], "Proton 10.0");
        assert_eq!(names[3], "Proton 9.0 (Beta)");
        assert_eq!(names[4], "Proton Hotfix");
    }

    #[test]
    fn configured_tool_maps_to_installed_proton() {
        let protons: Vec<PathBuf> = [
            "/s/steamapps/common/Proton - Experimental",
            "/m/steamapps/common/Proton 10.0",
            "/m/steamapps/common/Proton 9.0 (Beta)",
            "/m/steamapps/common/Proton 11.0",
            "/m/steamapps/common/Proton Hotfix",
            "/m/steamapps/common/GE-Proton11-3",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();

        let cmp = |p: PathBuf| p.to_string_lossy().into_owned();
        assert_eq!(
            proton_dir_for_tool("proton_10", &protons).map(cmp),
            Some("/m/steamapps/common/Proton 10.0".into())
        );
        assert_eq!(
            proton_dir_for_tool("proton_9", &protons).map(cmp),
            Some("/m/steamapps/common/Proton 9.0 (Beta)".into())
        );
        assert_eq!(
            proton_dir_for_tool("proton_experimental", &protons).map(cmp),
            Some("/s/steamapps/common/Proton - Experimental".into())
        );
        assert_eq!(
            proton_dir_for_tool("proton_hotfix", &protons).map(cmp),
            Some("/m/steamapps/common/Proton Hotfix".into())
        );
        assert_eq!(
            proton_dir_for_tool("GE-Proton11-3", &protons).map(cmp),
            Some("/m/steamapps/common/GE-Proton11-3".into())
        );
        assert!(proton_dir_for_tool("proton_99", &protons).is_none());
    }
}
