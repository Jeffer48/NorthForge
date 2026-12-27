use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result};

use crate::conflicts;
use crate::games::{BethesdaGame, GameAdapter};
use crate::launch;
use crate::overlay::is_mounted;
use crate::settings::ToolDef;
use crate::steam;
use crate::storage::Storage;

/// Herramientas externas (LOOT, Nemesis, BodySlide…): se ejecutan con el
/// overlay montado para que vean el `Data` modeado; su output cae en
/// `overwrite/` y se promueve desde el visor.

#[derive(Debug, Clone)]
pub struct ToolRunResult {
    pub code: Option<i32>,
    pub log_path: PathBuf,
    pub new_files: usize,
}

/// Divide args estilo shell (comillas simples/dobles + escapes básicos).
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote = None::<char>;
    let mut chars = s.chars().peekable();
    let mut in_token = false;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
                in_token = true;
            } else {
                cur.push(c);
                in_token = true;
            }
        } else if c == '"' || c == '\'' {
            quote = Some(c);
            in_token = true;
        } else if c.is_whitespace() {
            if in_token {
                out.push(std::mem::take(&mut cur));
                in_token = false;
            }
        } else {
            cur.push(c);
            in_token = true;
        }
    }
    if in_token {
        out.push(cur);
    }
    out
}

fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() {
        "tool".into()
    } else {
        s
    }
}

/// Rutas resueltas para ejecutar (inyectables en tests).
#[derive(Debug, Clone)]
pub struct ToolPaths {
    pub install_dir: PathBuf,
    pub compatdata_dir: PathBuf,
    pub steam_client: PathBuf,
    pub proton_bin: PathBuf,
}

/// Ejecuta una herramienta vía Proton. Exige overlay montado en
/// `install/Data` (salvo `require_mount=false`, solo tests) y deja log
/// en el perfil. Devuelve código, log y nº de archivos nuevos en overwrite/.
pub fn run_tool_raw(
    storage: &Storage,
    game_id: &str,
    profile: &str,
    tool: &ToolDef,
    paths: &ToolPaths,
    require_mount: bool,
) -> Result<ToolRunResult> {
    let target = paths.install_dir.join("Data");
    if require_mount && !is_mounted(&target) {
        anyhow::bail!("monta el overlay primero (la herramienta debe ver el Data modeado)");
    }
    anyhow::ensure!(tool.path.is_file(), "herramienta no encontrada: {}", tool.path.display());
    anyhow::ensure!(paths.proton_bin.is_file(), "proton no encontrado");

    let before: std::collections::HashSet<String> = conflicts::list_overwrite(
        &storage.profile_overwrite_dir(game_id, profile),
    )
    .into_iter()
    .map(|f| f.rel_path)
    .collect();

    let args = split_args(&tool.args);
    tracing::info!(
        "tool {}: {} run {} {}",
        tool.name,
        paths.proton_bin.display(),
        tool.path.display(),
        args.join(" ")
    );
    let out = Command::new(&paths.proton_bin)
        .arg("run")
        .arg(&tool.path)
        .args(&args)
        .env("STEAM_COMPAT_DATA_PATH", &paths.compatdata_dir)
        .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", &paths.steam_client)
        .current_dir(&paths.install_dir)
        .output()
        .with_context(|| "ejecutar proton")?;

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let log_dir = storage.profile_home(game_id, profile).join("tools");
    std::fs::create_dir_all(&log_dir)?;
    let log_path = log_dir.join(format!("{}-{ts}.log", sanitize(&tool.name)));
    let log = format!(
        "$ {} run {} {}\nCWD: {}\nSTEAM_COMPAT_DATA_PATH={}\n--- stdout ---\n{}\n--- stderr ---\n{}\n--- exit: {} ---\n",
        paths.proton_bin.display(),
        tool.path.display(),
        args.join(" "),
        paths.install_dir.display(),
        paths.compatdata_dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
        out.status.code().map(|c| c.to_string()).unwrap_or_else(|| "?".into()),
    );
    std::fs::write(&log_path, log)?;

    let after: std::collections::HashSet<String> = conflicts::list_overwrite(
        &storage.profile_overwrite_dir(game_id, profile),
    )
    .into_iter()
    .map(|f| f.rel_path)
    .collect();
    let new_files = after.difference(&before).count();

    Ok(ToolRunResult {
        code: out.status.code(),
        log_path,
        new_files,
    })
}

/// Resuelve install/prefix/Proton reales y ejecuta.
pub fn run_tool(
    storage: &Storage,
    game: &BethesdaGame,
    game_id: &str,
    profile: &str,
    tool: &ToolDef,
    require_mount: bool,
) -> Result<ToolRunResult> {
    let settings = crate::settings::Settings::load()?;
    let (install, _) = steam::resolve_install(
        settings.install_overrides.get(game_id).map(|p| p.as_path()),
        game.definition().install_dir_name,
    );
    let install = install.context("instalación no encontrada")?;
    let (prefix, _) = steam::resolve_prefix(
        settings.prefix_overrides.get(game_id).map(|p| p.as_path()),
        game.definition().steam_app_id,
    );
    let prefix = prefix.context("prefix no encontrado")?;
    let env = launch::resolve_proton_env(&prefix, game.definition().steam_app_id)?;
    run_tool_raw(
        storage,
        game_id,
        profile,
        tool,
        &ToolPaths {
            install_dir: install,
            compatdata_dir: env.compatdata_dir,
            steam_client: env.steam_client,
            proton_bin: env.proton_bin,
        },
        require_mount,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_args_quotes() {
        assert_eq!(split_args("--a b 'c d' \"e f\""), vec!["--a", "b", "c d", "e f"]);
        assert!(split_args("").is_empty());
    }

    /// E2E con Proton y herramienta falsos (scripts sh): verifica comando,
    /// log y detección de archivos nuevos en overwrite/.
    #[test]
    fn run_fake_tool_end_to_end() {
        use crate::settings::ToolDef;
        let root = PathBuf::from("/tmp/nf_tool_test");
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        let storage = Storage::with_root(root.join("nf"));
        let game_id = "skyrim_se";
        storage.ensure_profile(game_id, "default").unwrap();
        let over = storage.profile_overwrite_dir(game_id, "default");

        // Proton falso: ignora "run", ejecuta el resto como comando.
        let fake_proton = PathBuf::from("/tmp/nf_tool_test/fake-proton.sh");
        std::fs::write(&fake_proton, "#!/bin/sh\nshift\n\"$@\"\n").unwrap();
        // Herramienta falsa: escribe un archivo donde se le diga.
        let fake_tool = PathBuf::from("/tmp/nf_tool_test/fake-tool.sh");
        std::fs::write(&fake_tool, "#!/bin/sh\necho data > \"$1/out.txt\"\necho tool-stdout\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&fake_proton, &fake_tool] {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }

        let tool = ToolDef {
            name: "Fake Tool".into(),
            path: fake_tool,
            args: over.to_string_lossy().into_owned(),
        };
        let paths = ToolPaths {
            install_dir: PathBuf::from("/tmp/nf_tool_test"),
            compatdata_dir: PathBuf::from("/tmp/nf_tool_test/compat"),
            steam_client: PathBuf::from("/tmp/nf_tool_test/client"),
            proton_bin: fake_proton,
        };
        let r = run_tool_raw(&storage, game_id, "default", &tool, &paths, false).unwrap();
        assert_eq!(r.code, Some(0));
        assert_eq!(r.new_files, 1);
        assert!(over.join("out.txt").is_file());
        let log = std::fs::read_to_string(&r.log_path).unwrap();
        assert!(log.contains("tool-stdout"));
        assert!(log.contains("STEAM_COMPAT_DATA_PATH="));

        // Sin overlay montado y require_mount=true debe fallar.
        let r2 = run_tool_raw(&storage, game_id, "default", &tool, &paths, true);
        assert!(r2.is_err());

        std::fs::remove_dir_all("/tmp/nf_tool_test").unwrap();
    }
}
