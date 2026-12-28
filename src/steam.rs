use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

/// Localizador de Steam y prefijos Proton/Wine.
///
/// Candidatos (en orden): nativo `~/.local/share/Steam`, `~/.steam/*`,
/// y flatpak `~/.var/app/com.valvesoftware.Steam/...`.
pub fn steam_roots() -> Vec<PathBuf> {
    let home = dirs::home_dir();
    let mut out = Vec::new();
    if let Some(h) = home {
        for c in [
            h.join(".local/share/Steam"),
            h.join(".steam/steam"),
            h.join(".steam/root"),
            h.join(".var/app/com.valvesoftware.Steam/data/Steam"),
            h.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        ] {
            if c.is_dir() && !out.contains(&c) {
                // Evita duplicados por symlinks (~/.steam/* -> .local/share/Steam).
                if let Ok(canonical) = c.canonicalize() {
                    if out.iter().any(|p: &PathBuf| {
                        p.canonicalize().map(|x| x == canonical).unwrap_or(false)
                    }) {
                        continue;
                    }
                }
                out.push(c);
            }
        }
    }
    out
}

/// `compatdata/<APP_ID>/pfx` bajo un root Steam.
pub fn compat_prefix(steam_root: &std::path::Path, app_id: u32) -> PathBuf {
    steam_root
        .join("steamapps")
        .join("compatdata")
        .join(app_id.to_string())
        .join("pfx")
}

/// Primer prefix existente para el App ID, o `None` (juego no instalado).
pub fn find_prefix(app_id: u32) -> Option<PathBuf> {
    find_prefix_all(app_id).into_iter().next()
}

/// Todos los prefixes existentes (en cliente y en librerías externas:
/// Steam moderno guarda `compatdata` junto a la librería del juego).
pub fn find_prefix_all(app_id: u32) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in steam_roots() {
        for lib in library_paths(&root) {
            let p = lib
                .join("steamapps")
                .join("compatdata")
                .join(app_id.to_string())
                .join("pfx");
            if p.is_dir() && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// Librerías de un cliente Steam: su propio dir + las de `libraryfolders.vdf`
/// (discos externos, p.ej. `/mnt/disco/Steam`).
pub fn library_paths(steam_root: &std::path::Path) -> Vec<PathBuf> {
    let mut libs = vec![steam_root.to_path_buf()];
    let vdf = steam_root.join("steamapps").join("libraryfolders.vdf");
    if let Ok(raw) = std::fs::read_to_string(&vdf) {
        for line in raw.lines() {
            let t = line.trim();
            if t.starts_with("\"path\"") {
                if let Some(p) = t.split('"').nth(3) {
                    let pb = PathBuf::from(p.replace("\\\\", "\\"));
                    if pb.is_dir() {
                        libs.push(pb);
                    }
                }
            }
        }
    }
    // Dedupe por ruta canónica (symlinks tipo ~/.steam -> .local/share/Steam).
    let mut out = Vec::new();
    for l in libs {
        let canon = l.canonicalize().unwrap_or_else(|_| l.clone());
        if !out.iter().any(|p: &PathBuf| p.canonicalize().map(|c| c == canon).unwrap_or(false)) {
            out.push(l);
        }
    }
    out
}

/// Nombre del "compat tool" (Proton) que Steam usa para el appid, según
/// `CompatToolMapping` de `config/config.vdf` (p.ej. `proton_10`,
/// `proton_experimental`, `GE-Proton11-3`). `None` = usar el que elija Steam.
pub fn configured_proton_name(app_id: u32) -> Option<String> {
    let appid = app_id.to_string();
    for root in steam_roots() {
        let cfg = root.join("config").join("config.vdf");
        let Ok(raw) = std::fs::read_to_string(&cfg) else {
            continue;
        };
        if let Some(n) = compat_tool_in_vdf(&raw, &appid) {
            return Some(n);
        }
    }
    None
}

/// Extrae `CompatToolMapping -> "<appid>" -> name` de un VDF (parser por
/// bloques con pila, igual que el de `localconfig.vdf`).
fn compat_tool_in_vdf(raw: &str, appid: &str) -> Option<String> {
    let mut stack: Vec<String> = Vec::new();
    let mut pending: Option<String> = None;
    for line in raw.lines() {
        let toks = quoted_tokens(line);
        let d = brace_delta(line);
        let t = line.trim();
        if toks.len() == 1 && !t.contains('{') && !t.contains('}') {
            pending = Some(toks[0].clone());
        }
        if d > 0 {
            for _ in 0..d {
                stack.push(pending.take().unwrap_or_default());
            }
            continue;
        }
        if d < 0 {
            for _ in 0..(-d) {
                stack.pop();
            }
            continue;
        }
        let in_app = stack.len() >= 2
            && stack[stack.len() - 2] == "CompatToolMapping"
            && stack[stack.len() - 1] == appid;
        if in_app && toks.first().map(String::as_str) == Some("name") && toks.len() >= 2 {
            return Some(toks[1].clone());
        }
    }
    None
}

/// Todas las instalaciones encontradas en todas las librerías.
pub fn find_install_dir_all(install_dir_name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in steam_roots() {
        for lib in library_paths(&root) {
            let cand = lib.join("steamapps").join("common").join(install_dir_name);
            if cand.is_dir() && !out.contains(&cand) {
                out.push(cand);
            }
        }
    }
    out
}

/// Directorio de instalación (`steamapps/common/<nombre>`) o `None`.
pub fn find_install_dir(install_dir_name: &str) -> Option<PathBuf> {
    find_install_dir_all(install_dir_name).into_iter().next()
}

/// Resuelve instalación: override manual primero, luego auto-scan.
/// Devuelve (ruta, "manual" | "auto" | "none").
pub fn resolve_install(
    override_path: Option<&std::path::Path>,
    install_dir_name: &str,
) -> (Option<PathBuf>, &'static str) {
    if let Some(p) = override_path {
        if p.is_dir() {
            return (Some(p.to_path_buf()), "manual");
        }
        // Override roto: se reporta como none para que la UI lo marque rojo.
        return (None, "manual-missing");
    }
    match find_install_dir(install_dir_name) {
        Some(p) => (Some(p), "auto"),
        None => (None, "none"),
    }
}

/// Resuelve prefix: override manual primero, luego auto-scan.
pub fn resolve_prefix(
    override_path: Option<&std::path::Path>,
    app_id: u32,
) -> (Option<PathBuf>, &'static str) {
    if let Some(p) = override_path {
        if p.is_dir() {
            return (Some(p.to_path_buf()), "manual");
        }
        return (None, "manual-missing");
    }
    match find_prefix(app_id) {
        Some(p) => (Some(p), "auto"),
        None => (None, "none"),
    }
}

/// `Data/` del juego instalado, si existe.
#[allow(dead_code)]
pub fn suggested_data_dir(install_dir_name: &str, data_rel_path: &str) -> Option<PathBuf> {
    find_install_dir(install_dir_name).map(|d| d.join(data_rel_path))
}

// ---------- Pregunta en Steam (LaunchOptions) ----------

/// Marca que identifica nuestros LaunchOptions (nunca tocar otros).
pub const ASK_MARKER: &str = "northforge-steam-ask-";

/// Marca del script de inicio directo (monta overlay + SKSE sin preguntar).
pub const VR_MARKER: &str = "northforge-steam-vr-";

/// ¿Está Steam corriendo? Best-effort (nativo + flatpak).
pub fn steam_running() -> bool {
    let native = Command::new("pgrep")
        .arg("-x")
        .arg("steam")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    let flatpak = Command::new("pgrep")
        .arg("-f")
        .arg("com.valvesoftware.Steam")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    native || flatpak
}

/// Todos los `localconfig.vdf` (uno por cliente × uid de userdata).
pub fn userdata_localconfigs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in steam_roots() {
        let userdata = root.join("userdata");
        let Ok(uids) = std::fs::read_dir(&userdata) else {
            continue;
        };
        for uid in uids.filter_map(|e| e.ok()).filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false)) {
            let cfg = uid.path().join("config").join("localconfig.vdf");
            if cfg.is_file() && !out.contains(&cfg) {
                out.push(cfg);
            }
        }
    }
    out
}

/// Tokens entre comillas de una línea VDF (maneja `\"`).
fn quoted_tokens(line: &str) -> Vec<String> {
    let mut toks = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_q {
            if c == '\\' {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            } else if c == '"' {
                in_q = false;
                toks.push(std::mem::take(&mut cur));
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            in_q = true;
        }
    }
    toks
}

/// Balance de llaves fuera de comillas.
fn brace_delta(line: &str) -> i32 {
    let mut in_q = false;
    let mut d = 0;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if in_q {
            if c == '\\' {
                chars.next();
            } else if c == '"' {
                in_q = false;
            }
        } else if c == '"' {
            in_q = true;
        } else if c == '{' {
            d += 1;
        } else if c == '}' {
            d -= 1;
        }
    }
    d
}

/// Bloque de un appid bajo una sección "apps" (hay varias en el archivo;
/// la buena es la que tiene datos de juego: LaunchOptions/LastPlayed).
struct AppBlock {
    brace_idx: usize,
    brace_indent: String,
    launch_idx: Option<usize>,
    launch_value: Option<String>,
    has_lastplayed: bool,
}

/// Todos los bloques candidatos para un appid (padre "apps"/"Apps").
fn find_app_blocks(lines: &[String], app_id: u32) -> Vec<AppBlock> {
    let appid = app_id.to_string();
    // Fase 1: localizar (key_idx, brace_idx) con pila de bloques.
    let mut stack: Vec<String> = Vec::new();
    let mut pending: Option<String> = None;
    let mut cands: Vec<(usize, String)> = Vec::new(); // (brace_idx, indent)
    for (idx, line) in lines.iter().enumerate() {
        let toks = quoted_tokens(line);
        let d = brace_delta(line);
        let t = line.trim();
        if toks.len() == 1 && !t.contains('{') && !t.contains('}') {
            pending = Some(toks[0].clone());
        }
        if d > 0 {
            for _ in 0..d {
                stack.push(pending.take().unwrap_or_default());
            }
            if stack.len() >= 2
                && stack[stack.len() - 2].eq_ignore_ascii_case("apps")
                && stack[stack.len() - 1] == appid
            {
                cands.push((idx, leading_ws(line).to_string()));
            }
        }
        if d < 0 {
            for _ in 0..(-d) {
                stack.pop();
            }
        }
    }
    // Fase 2: inspeccionar cada bloque (rango hasta su `}` de cierre).
    let mut out = Vec::new();
    for (brace_idx, brace_indent) in cands {
        let mut depth = 0i32;
        let mut launch_idx = None;
        let mut launch_value = None;
        let mut has_lastplayed = false;
        for (idx, line) in lines.iter().enumerate().skip(brace_idx) {
            depth += brace_delta(line);
            if depth <= 0 {
                break;
            }
            if depth == 1 {
                let toks = quoted_tokens(line);
                match toks.first().map(|s| s.as_str()) {
                    Some("LaunchOptions") if toks.len() >= 2 => {
                        launch_idx = Some(idx);
                        launch_value = Some(toks[1].clone());
                    }
                    Some("LastPlayed") => has_lastplayed = true,
                    _ => {}
                }
            }
        }
        out.push(AppBlock {
            brace_idx,
            brace_indent,
            launch_idx,
            launch_value,
            has_lastplayed,
        });
    }
    out
}

/// Elige el bloque "de juego": con LaunchOptions, si no con LastPlayed,
/// si no el primero.
fn pick_block(blocks: &[AppBlock]) -> Option<usize> {
    blocks
        .iter()
        .position(|b| b.launch_idx.is_some())
        .or_else(|| blocks.iter().position(|b| b.has_lastplayed))
        .or(if blocks.is_empty() { None } else { Some(0) })
}

/// Lee el `LaunchOptions` de un juego en un localconfig.vdf (tolerante).
pub fn get_launch_options(path: &Path, app_id: u32) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let lines: Vec<String> = raw.lines().map(|l| l.to_string()).collect();
    let blocks = find_app_blocks(&lines, app_id);
    let b = blocks.get(pick_block(&blocks)?)?;
    b.launch_idx.and(b.launch_value.clone())
}

fn vdf_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn leading_ws(line: &str) -> &str {
    let i = line.find(|c: char| !c.is_whitespace()).unwrap_or(line.len());
    &line[..i]
}

/// Crea (`Some`) / reemplaza / elimina (`None`) el `LaunchOptions`.
/// Devuelve true si cambió algo.
pub fn set_launch_options(path: &Path, app_id: u32, value: Option<&str>) -> Result<bool> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("leer {}", path.display()))?;
    let appid = app_id.to_string();
    let mut lines: Vec<String> = raw.lines().map(|l| l.to_string()).collect();

    let blocks = find_app_blocks(&lines, app_id);
    let pick = pick_block(&blocks);
    let launch_idx = pick.and_then(|i| blocks[i].launch_idx);

    match (launch_idx, value) {
        (Some(idx), _) => {
            match value {
                Some(v) => {
                    let indent = leading_ws(&lines[idx]).to_string();
                    let new_line = format!("{indent}\"LaunchOptions\"\t\t\"{}\"", vdf_escape(v));
                    if lines[idx] == new_line {
                        return Ok(false);
                    }
                    lines[idx] = new_line;
                }
                None => {
                    lines.remove(idx);
                }
            }
            std::fs::write(path, lines.join("\n") + "\n")?;
            Ok(true)
        }
        (None, None) => Ok(false),
        (None, Some(v)) => {
            let new_line = |indent: &str| {
                format!("{indent}\"LaunchOptions\"\t\t\"{}\"", vdf_escape(v))
            };
            if let Some(i) = pick {
                // Bloque existente sin LaunchOptions: insertar tras su `{`.
                let (bidx, bindent) = (blocks[i].brace_idx, blocks[i].brace_indent.clone());
                lines.insert(bidx + 1, new_line(&format!("{bindent}\t")));
            } else {
                // Sin bloque: crearlo bajo la primera sección "apps".
                let apps_brace = first_apps_brace(&lines)
                    .with_context(|| format!("sección apps no encontrada en {}", path.display()))?;
                let (aidx, aindent) = apps_brace;
                let i = format!("{aindent}\t");
                lines.insert(aidx + 1, format!("{i}\"{appid}\""));
                lines.insert(aidx + 2, format!("{i}{{"));
                lines.insert(aidx + 3, new_line(&format!("{i}\t")));
                lines.insert(aidx + 4, format!("{i}}}"));
            }
            std::fs::write(path, lines.join("\n") + "\n")?;
            Ok(true)
        }
    }
}

/// Primera `{` que abre una sección "apps" (cualquier caja).
fn first_apps_brace(lines: &[String]) -> Option<(usize, String)> {
    let mut stack: Vec<String> = Vec::new();
    let mut pending: Option<String> = None;
    for (idx, line) in lines.iter().enumerate() {
        let toks = quoted_tokens(line);
        let d = brace_delta(line);
        let t = line.trim();
        if toks.len() == 1 && !t.contains('{') && !t.contains('}') {
            pending = Some(toks[0].clone());
        }
        if d > 0 {
            for _ in 0..d {
                stack.push(pending.take().unwrap_or_default());
            }
            if stack.last().map(|s| s.to_ascii_lowercase()).as_deref() == Some("apps") {
                return Some((idx, leading_ws(line).to_string()));
            }
        }
        if d < 0 {
            for _ in 0..(-d) {
                stack.pop();
            }
        }
    }
    None
}

/// Copia de seguridad (solo la primera vez).
pub fn backup_once(path: &Path) -> Result<PathBuf> {
    let bak = path.with_extension("vdf.northforge.bak");
    if !bak.exists() {
        std::fs::copy(path, &bak)
            .with_context(|| format!("respaldar {}", path.display()))?;
    }
    Ok(bak)
}

/// Ruta del script que pregunta Normal/SKSE para un juego.
pub fn ask_script_path(game_id: &str) -> Result<PathBuf> {
    let base = dirs::data_dir().context("no se pudo resolver XDG_DATA_HOME")?;
    Ok(base.join("northforge").join(format!("northforge-steam-ask-{game_id}.sh")))
}

/// Valor de LaunchOptions que invoca a nuestro script y conserva el
/// comando original del juego en `%command%`.
pub fn our_launch_value(game_id: &str) -> Result<String> {
    Ok(format!("\"{}\" %command%", ask_script_path(game_id)?.display()))
}

/// Dentro de un AppImage, `current_exe()` es una ruta temporal montada; el
/// runtime expone la ruta real del AppImage en `$APPIMAGE`, que es la que
/// debe quedar escrita en los scripts de lanzamiento.
fn launcher_path() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("current_exe")?;
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    Ok(pick_launcher(exe, appimage))
}

fn pick_launcher(exe: PathBuf, appimage: Option<PathBuf>) -> PathBuf {
    match appimage {
        Some(p) if p.is_file() => p,
        _ => exe,
    }
}

/// (Re)genera el script preguntón con kdialog/zenity y fallback a normal.
/// En Skyrim VR, si SteamVR está abierto (lanzando desde el visor), la
/// ventana del escritorio no se vería: se lanza directo con SKSE.
pub fn write_ask_script(game_id: &str) -> Result<PathBuf> {
    let nf_bin = launcher_path()?;
    let content = format!(
        r#"#!/usr/bin/env bash
# Northforge: pregunta Normal o SKSE al pulsar Jugar en Steam ({game_id}).
# Generado automáticamente; se regenera al activar la opción.
set -u
NF_BIN="{bin}"
GAME="{game_id}"
pick() {{
    if command -v kdialog >/dev/null 2>&1; then
        kdialog --menu "¿Cómo quieres jugar?" normal "Juego normal (Steam)" skse "SKSE + mods (Northforge)" 2>/dev/null
    elif command -v zenity >/dev/null 2>&1; then
        zenity --list --title "Northforge" --text "¿Cómo quieres jugar?" --hide-header --column id --column modo normal "Juego normal (Steam)" skse "SKSE + mods (Northforge)" 2>/dev/null
    else
        echo normal
    fi
}}
# En Skyrim VR desde el visor la ventana del escritorio no se ve: si SteamVR
# está abierto, se asume modo mods (SKSE) sin preguntar.
if [ "$GAME" = "skyrim_vr" ] && (pgrep -x vrserver >/dev/null 2>&1 || pgrep -x vrmonitor >/dev/null 2>&1); then
    CHOICE=skse
else
    CHOICE="$(pick)" || exit 0
fi
case "$CHOICE" in
    skse) exec "$NF_BIN" play "$GAME" --via skse ;;
    *) exec "$@" ;;
esac
"#,
        bin = nf_bin.display(),
        game_id = game_id,
    );
    let p = ask_script_path(game_id)?;
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&p, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(p)
}

// ---------- Inicio directo desde SteamVR (sin diálogo) ----------

/// Ruta del script de inicio directo (monta overlay + SKSE, sin preguntar).
pub fn vr_script_path(game_id: &str) -> Result<PathBuf> {
    let base = dirs::data_dir().context("no se pudo resolver XDG_DATA_HOME")?;
    Ok(base.join("northforge").join(format!("northforge-steam-vr-{game_id}.sh")))
}

/// Valor de LaunchOptions para el inicio directo desde Steam/SteamVR.
pub fn our_vr_launch_value(game_id: &str) -> Result<String> {
    Ok(format!("\"{}\" %command%", vr_script_path(game_id)?.display()))
}

/// (Re)genera el script de inicio directo. Al pulsar Jugar en Steam (p. ej.
/// desde Steam Link/SteamVR en el visor) ejecuta `northforge play <juego>
/// --via skse`: monta el overlay del perfil activo, lanza con SKSE y al salir
/// desmonta y restaura el Data original.
pub fn write_vr_script(game_id: &str) -> Result<PathBuf> {
    let nf_bin = launcher_path()?;
    let content = format!(
        r#"#!/usr/bin/env bash
# Northforge: inicio directo desde Steam/SteamVR ({game_id}).
# Monta el overlay del perfil activo, lanza con SKSE y desmonta al salir.
# Generado automáticamente; se regenera al activar la opción.
set -u
exec "{bin}" play "{game_id}" --via skse
"#,
        bin = nf_bin.display(),
        game_id = game_id,
    );
    let p = vr_script_path(game_id)?;
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&p, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(p)
}

/// Quita la invocación de `script` de un valor de LaunchOptions y devuelve la
/// parte personalizada del usuario (`P "<script>" %command% S` → `P %command% S`).
/// Si el valor solo era nuestro script, devuelve `""`.
pub fn strip_our_script(value: &str, script: &Path) -> String {
    let q = format!("\"{}\"", script.display());
    let token = format!("{q} %command%");
    let rest = if value.contains(&token) {
        value.replace(&token, "%command%")
    } else if value.contains(&q) {
        value.replace(&q, "").trim().to_string()
    } else {
        value.to_string()
    };
    let rest = rest.trim().to_string();
    if rest.is_empty() || rest == "%command%" {
        String::new()
    } else {
        rest
    }
}

/// Combina las opciones personalizadas del usuario con nuestro script:
/// `"<script>" %command%` o `P "<script>" %command% S` (conservando el prefijo
/// de variables de entorno/wrappers y el sufijo). Requiere que las opciones
/// personalizadas incluyan `%command%`.
pub fn compose_launch_value(script: &Path, custom: Option<&str>) -> Result<String> {
    let q = format!("\"{}\"", script.display());
    match custom.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(format!("{q} %command%")),
        Some(raw) if raw.contains(&q) => Ok(raw.to_string()),
        Some(raw) => {
            if !raw.contains("%command%") {
                anyhow::bail!(
                    "las opciones personalizadas no contienen %command%; no se pueden combinar automáticamente"
                );
            }
            Ok(raw.replacen("%command%", &format!("{q} %command%"), 1))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{compat_tool_in_vdf, pick_launcher};
    use std::path::PathBuf;

    #[test]
    fn launcher_prefers_existing_appimage() {
        let exe = PathBuf::from("/tmp/exe-nf");
        let missing = PathBuf::from("/tmp/nf-appimage-inexistente");
        assert_eq!(pick_launcher(exe.clone(), Some(missing)), exe);
        let ai = PathBuf::from("/tmp/nf-appimage-test");
        std::fs::write(&ai, "x").unwrap();
        assert_eq!(pick_launcher(exe.clone(), Some(ai.clone())), ai);
        assert_eq!(pick_launcher(exe.clone(), None), exe);
        let _ = std::fs::remove_file(ai);
    }

    const VDF: &str = r#""InstallConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"CompatToolMapping"
				{
					"611670"
					{
						"name"		"proton_10"
						"config"		""
						"priority"		"250"
					}
					"489830"
					{
						"name"		"proton_9"
					}
				}
			}
		}
	}
}
"#;

    #[test]
    fn compat_tool_lookup_per_appid() {
        assert_eq!(compat_tool_in_vdf(VDF, "611670").as_deref(), Some("proton_10"));
        assert_eq!(compat_tool_in_vdf(VDF, "489830").as_deref(), Some("proton_9"));
        assert!(compat_tool_in_vdf(VDF, "999999").is_none());
    }
}
