use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result};

use crate::storage::Storage;

/// Diagnóstico del runtime Visual C++ en el prefix de Proton.
///
/// Algunos plugins SKSE enlazan el runtime MSVC/UCRT **dinámicamente**
/// (importan `VCRUNTIME140.dll`, `MSVCP140.dll`, `api-ms-win-crt-*`…). En un
/// prefix de Proton solo con el runtime *builtin* de Wine eso puede fallar al
/// cargar (`LoadLibrary` → error 998). Este módulo detecta esos plugins para
/// avisar y ofrecer instalar el redistributable nativo con `protontricks`.

/// Fragmentos de nombres de DLL del runtime que delatan enlace dinámico.
const RUNTIME_MARKERS: &[&str] = &[
    "vcruntime140",
    "msvcp140",
    "concrt140",
    "ucrtbase",
    "api-ms-win-crt",
];

/// ¿El nombre de DLL es parte del runtime MSVC/UCRT?
pub fn is_runtime_dll(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    RUNTIME_MARKERS.iter().any(|m| n.contains(m))
}

/// DLLs importadas por un PE (imports normales + delay imports), en minúsculas.
pub fn dll_imports(path: &Path) -> Result<Vec<String>> {
    let bytes = std::fs::read(path).with_context(|| format!("leer {}", path.display()))?;
    let pe = goblin::pe::PE::parse(&bytes)
        .with_context(|| format!("parsear PE {}", path.display()))?;
    let mut out: BTreeSet<String> = BTreeSet::new();
    for lib in &pe.libraries {
        out.insert(lib.to_ascii_lowercase());
    }
    for imp in &pe.imports {
        out.insert(imp.dll.to_ascii_lowercase());
    }
    Ok(out.into_iter().collect())
}

/// Un plugin con dependencia dinámica del runtime.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RuntimeNeed {
    pub mod_id: String,
    pub dll: String,
    /// DLLs del runtime que importa (p.ej. `vcruntime140_1.dll`).
    pub imports: Vec<String>,
}

/// Plugins SKSE instalados (activos o no) que importan el runtime MSVC.
pub fn mods_needing_runtime(storage: &Storage, game_id: &str) -> Vec<RuntimeNeed> {
    let mods_dir = storage.mods_dir(game_id);
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&mods_dir) else {
        return out;
    };
    for e in entries.filter_map(|e| e.ok()) {
        if !e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let mod_id = e.file_name().to_string_lossy().into_owned();
        let plugins = storage
            .mod_dir(game_id, &mod_id)
            .join("skse")
            .join("plugins");
        collect_dlls(&plugins, &mod_id, &mut out);
    }
    out.sort_by(|a, b| (&a.mod_id, &a.dll).cmp(&(&b.mod_id, &b.dll)));
    out
}

fn collect_dlls(dir: &Path, mod_id: &str, out: &mut Vec<RuntimeNeed>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.filter_map(|e| e.ok()) {
        let p = e.path();
        if p.is_dir() {
            collect_dlls(&p, mod_id, out);
            continue;
        }
        let is_dll = p
            .extension()
            .and_then(|x| x.to_str())
            .map(|x| x.eq_ignore_ascii_case("dll"))
            .unwrap_or(false);
        if !is_dll {
            continue;
        }
        let Ok(imports) = dll_imports(&p) else {
            continue;
        };
        let runtime: Vec<String> = imports
            .iter()
            .filter(|d| is_runtime_dll(d))
            .cloned()
            .collect();
        if !runtime.is_empty() {
            out.push(RuntimeNeed {
                mod_id: mod_id.to_string(),
                dll: p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                imports: runtime,
            });
        }
    }
}

/// ¿El prefix tiene el VC++ redistributable nativo instalado?
/// `protontricks`/`winetricks` lo registran en `pfx/winetricks.log`.
pub fn vcredist_installed(prefix: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(prefix.join("winetricks.log")) else {
        return false;
    };
    raw.lines().any(|l| l.trim().starts_with("vcrun"))
}

/// ¿Está `protontricks` disponible en PATH?
pub fn protontricks_available() -> bool {
    std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .any(|d| d.join("protontricks").is_file() || d.join("protontricks").is_symlink())
        })
        .unwrap_or(false)
}

/// Instala el runtime VC++ 2015-2022 (`vcrun2022`) en el prefix del juego.
/// El llamante debe comprobar que Steam está cerrado.
pub fn install_vcredist(app_id: u32) -> Result<String> {
    let out = std::process::Command::new("protontricks")
        .arg(app_id.to_string())
        .arg("vcrun2022")
        .output()
        .with_context(|| "ejecutar protontricks (¿está instalado?)")?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        anyhow::bail!(
            "protontricks falló ({}): {}",
            out.status,
            tail(stderr.trim(), 600)
        );
    }
    Ok(tail(format!("{stdout}\n{stderr}").trim(), 800))
}

/// Últimos `max` caracteres (sin cortar UTF-8).
fn tail(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    s.chars().skip(n - max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_markers_recognized() {
        assert!(is_runtime_dll("VCRUNTIME140.dll"));
        assert!(is_runtime_dll("vcruntime140_1.dll"));
        assert!(is_runtime_dll("MSVCP140.dll"));
        assert!(is_runtime_dll("api-ms-win-crt-runtime-l1-1-0.dll"));
        assert!(is_runtime_dll("ucrtbase.dll"));
        assert!(!is_runtime_dll("kernel32.dll"));
        assert!(!is_runtime_dll("skse64_1_7_104.dll"));
    }

    /// Detección real: FSMP enlaza dinámicamente, CBPC no. Se salta si no
    /// están instalados (como el test de USSEP).
    #[test]
    fn detects_dynamic_vs_static_plugins() {
        let Some(data) = dirs::data_dir() else {
            eprintln!("SKIP: sin directorio de datos XDG");
            return;
        };
        let root = data
            .join("northforge")
            .join("games")
            .join("skyrim_se")
            .join("mods");
        let dynamic = root.join("faster-hdt-smp/skse/plugins/hdtsmp64.dll");
        let static_ = root.join("cbpc-physics-with-collisions/skse/plugins/cbp.dll");
        if !dynamic.is_file() || !static_.is_file() {
            eprintln!("SKIP: sin DLLs reales de FSMP/CBPC");
            return;
        }
        let dyn_imports = dll_imports(&dynamic).unwrap();
        assert!(
            dyn_imports.iter().any(|d| is_runtime_dll(d)),
            "hdtsmp64 debería importar el runtime: {dyn_imports:?}"
        );
        let st_imports = dll_imports(&static_).unwrap();
        assert!(
            !st_imports.iter().any(|d| is_runtime_dll(d)),
            "cbp.dll es estático: {st_imports:?}"
        );
    }

    #[test]
    fn vcredist_installed_reads_winetricks_log() {
        let root = std::path::PathBuf::from("/tmp/nf_vcredist_test/pfx");
        if Path::new("/tmp/nf_vcredist_test").exists() {
            std::fs::remove_dir_all("/tmp/nf_vcredist_test").unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        assert!(!vcredist_installed(&root));
        std::fs::write(root.join("winetricks.log"), "win7\n").unwrap();
        assert!(!vcredist_installed(&root));
        std::fs::write(root.join("winetricks.log"), "win7\nvcrun2022\n").unwrap();
        assert!(vcredist_installed(&root));
        std::fs::remove_dir_all("/tmp/nf_vcredist_test").unwrap();
    }
}
