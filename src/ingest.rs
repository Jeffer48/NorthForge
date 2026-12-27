use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use walkdir::WalkDir;

use crate::data::ModMetadata;
use crate::storage::Storage;

/// Extensiones de plugin Bethesda y carpetas típicas para smart-root.
const PLUGIN_EXTS: &[&str] = &["esp", "esm", "esl"];
const KNOWN_DIRS: &[&str] = &[
    "textures", "meshes", "scripts", "skse", "interface", "sound", "music", "strings",
    "video", "data",
];

/// Pipeline de ingesta: archivo -> staging -> smart root -> normalizado en
/// `mods/<mod_id>/` + `mod.json`. Los archivos FOMOD se rechazan aquí con
/// guía (usan el instalador de la GUI: prepare/finish).
pub fn ingest_archive(
    storage: &Storage,
    game_id: &str,
    mod_id: &str,
    name: &str,
    version: &str,
    archive: &Path,
) -> Result<ModMetadata> {
    storage.ensure_layout(game_id)?;
    anyhow::ensure!(Storage::valid_mod_id(mod_id), "id de mod inválido: {mod_id}");
    anyhow::ensure!(archive.is_file(), "archivo no existe: {}", archive.display());

    let (_staging_id, staging) = storage.new_staging()?;

    decompress(archive, &staging)
        .with_context(|| format!("descomprimir {}", archive.display()))?;

    if crate::fomod::find_fomod(&staging).is_some() {
        let _ = fs::remove_dir_all(&staging);
        anyhow::bail!(
            "es un mod FOMOD (instalador con opciones): usa Seleccionar/arrastrar en la GUI para elegir sus opciones"
        );
    }

    let meta = ingest_staged(storage, game_id, mod_id, name, version, &staging, Some(archive))?;
    let _ = fs::remove_dir_all(&staging);
    Ok(meta)
}

/// Completa la ingesta desde un staging ya descomprimido (sin FOMOD):
/// smart root -> copia -> lowercase -> mod.json.
pub fn ingest_staged(
    storage: &Storage,
    game_id: &str,
    mod_id: &str,
    name: &str,
    version: &str,
    staged: &Path,
    archive: Option<&Path>,
) -> Result<ModMetadata> {
    anyhow::ensure!(Storage::valid_mod_id(mod_id), "id de mod inválido: {mod_id}");
    let root = find_mod_root(staged);
    tracing::info!("raíz detectada: {}", root.display());

    let dest = storage.mod_dir(game_id, mod_id);
    if dest.exists() {
        fs::remove_dir_all(&dest)?;
    }
    fs::create_dir_all(&dest)?;

    // Si la raíz contiene un subdir `Data/` con contenido de mod, el payload
    // real es SU contenido (mods/<id>/ se monta directo sobre el Data/ del
    // juego). El resto de hermanos (readme, ini, carpetas extra) se copia tal cual.
    if let Some(data_dir) = data_child(&root) {
        tracing::info!("descendiendo a {}", data_dir.display());
        copy_contents(&data_dir, &dest)?;
        copy_siblings_except(&root, &data_dir, &dest)?;
    } else {
        copy_contents(&root, &dest)?;
    }

    finalize_installed_mod(&dest, mod_id, name, version, None)?;

    // Copiar el archivo original a downloads/ como registro (best-effort).
    if let Some(archive) = archive {
        if let Some(fname) = archive.file_name() {
            let dst = storage.downloads_dir(game_id).join(fname);
            let _ = fs::copy(archive, &dst);
        }
    }

    Ok(ModMetadata {
        id: mod_id.to_string(),
        name: name.to_string(),
        version: version.to_string(),
        author: None,
        display_name: None,
    })
}

/// Normaliza a minúsculas + escribe `mod.json` en un mod ya copiado.
pub fn finalize_installed_mod(
    dest: &Path,
    mod_id: &str,
    name: &str,
    version: &str,
    author: Option<String>,
) -> Result<()> {
    normalize_lowercase(dest)?;
    ModMetadata {
        id: mod_id.to_string(),
        name: name.to_string(),
        version: version.to_string(),
        author,
        display_name: None,
    }
    .save(dest)?;
    Ok(())
}

/// Descomprime `.zip`, `.7z` o `.rar` en `dest`, y después elimina symlinks
/// del árbol extraído: los archives pueden traerlos y el resto del pipeline
/// (`copy_rec`, FOMOD, scans) los seguiría fuera del staging.
pub fn decompress(archive: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    let ext = archive
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match ext.as_str() {
        "zip" => {
            // Vía Rust primero (sin dependencias). Algunos zips con LZMA:eos
            // (p.ej. FSMP) tumban su decodificador: fallback a `7z` CLI.
            let file = fs::File::open(archive)?;
            let mut zip = zip::ZipArchive::new(file)?;
            // zip 2.x ya sanea `..`/absolutas (safe_prepare_path).
            if let Err(rust_err) = zip.extract(dest) {
                match find_7z() {
                    Some(bin) => {
                        tracing::warn!(
                            "zip nativo falló en {} ({rust_err:#}), reintentando con {bin}",
                            archive.display()
                        );
                        extract_with_7z(&bin, archive, dest).with_context(|| {
                            format!("descomprimir con Rust ({rust_err:#}) ni con {bin}")
                        })?;
                    }
                    None => {
                        anyhow::bail!(
                            "descomprimir {}: {rust_err:#} (instala p7zip para reintentar con `7z`)",
                            archive.display()
                        );
                    }
                }
            }
        }
        "7z" => {
            // sevenz-rust 0.6 NO sanea: `dest.join(entry.name())` tal cual
            // (ZipSlip). Validar cada entrada ANTES de escribir.
            let file = fs::File::open(archive)?;
            sevenz_rust::decompress_with_extract_fn(file, dest, |entry, reader, out| {
                if !archive_entry_safe(entry.name()) {
                    return Err(sevenz_rust::Error::other(format!(
                        "entrada 7z fuera del destino: {}",
                        entry.name()
                    )));
                }
                sevenz_rust::default_entry_extract_fn(entry, reader, out)
            })
            .with_context(|| "descomprimir 7z")?;
        }
        // RAR es propietario: sin crate fiable, se usan herramientas del
        // sistema (`unrar` -> `unar` -> `7z`). El usuario no instala nada si
        // ya tiene cualquiera de ellas (unrar/unar son lo habitual).
        "rar" => extract_rar(archive, dest)?,
        other => anyhow::bail!(
            "formato no soportado: .{other} (solo .zip, .7z o .rar en Fase 2)"
        ),
    }
    let swept = sweep_symlinks(dest)?;
    if swept > 0 {
        tracing::warn!(
            "symlinks eliminados de {}: {swept} (los mods no deben traerlos)",
            archive.display()
        );
    }
    Ok(())
}

/// ¿Es seguro extraer esta entrada dentro del destino? (sin absolutas
/// ni `..`; en Linux la `\` es un carácter normal, no separador).
/// Vale para entradas 7z y nombres listados por `7z l` de un .zip.
pub(crate) fn archive_entry_safe(name: &str) -> bool {
    let p = Path::new(name);
    !p.is_absolute()
        && !p
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
}

/// Localiza el primer binario disponible en PATH (sin depender de `which`).
fn find_in_path(names: &[&str]) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for bin in names {
            let cand = dir.join(bin);
            if cand.is_file() {
                return Some(bin.to_string());
            }
        }
    }
    None
}

fn find_7z() -> Option<String> {
    find_in_path(&["7z", "7zz"])
}

/// Extrae un `.rar` con la primera herramienta del sistema disponible.
/// Valida los nombres antes de extraer (ninguna CLI sanea como la librería
/// de zip): `unrar` -> `unar` (libarchive) -> `7z` (si trae codec RAR).
fn extract_rar(archive: &Path, dest: &Path) -> Result<()> {
    if let Some(bin) = find_in_path(&["unrar"]) {
        // `unrar lb` = lista de nombres (bare). `x` preserva rutas; `-o+`
        // sobrescribe; `-p-` no pide contraseña.
        let names = list_lines(&bin, &["lb", "-p-"], archive, |l| l.to_string())?;
        validate_entries(&names, archive)?;
        let out = std::process::Command::new(&bin)
            .args(["x", "-o+", "-p-", "--"])
            .arg(archive)
            .arg(format!("{}/", dest.display()))
            .output()
            .with_context(|| format!("extraer con {bin}"))?;
        anyhow::ensure!(
            out.status.success(),
            "`{bin} x` falló: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        tracing::info!("extraído con {bin}: {}", archive.display());
        return Ok(());
    }
    // `unar` (libarchive) necesita `lsar` para listar/validar.
    if let Some(extract_bin) = find_in_path(&["unar"]) {
        if let Some(list_bin) = find_in_path(&["lsar"]) {
            let names = list_lines(&list_bin, &[], archive, |l| l.to_string())?;
            validate_entries(&names, archive)?;
            // `-D` no crea carpeta contenedora; `-f` sobrescribe.
            let out = std::process::Command::new(&extract_bin)
                .args(["-o", &dest.to_string_lossy(), "-D", "-f", "--"])
                .arg(archive)
                .output()
                .with_context(|| format!("extraer con {extract_bin}"))?;
            anyhow::ensure!(
                out.status.success(),
                "`{extract_bin}` falló: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
            tracing::info!("extraído con {extract_bin}: {}", archive.display());
            return Ok(());
        }
    }
    if let Some(bin) = find_7z() {
        extract_with_7z(&bin, archive, dest)
            .with_context(|| format!("extraer .rar con {bin} (sin codec RAR)"))?;
        return Ok(());
    }
    anyhow::bail!(
        "no hay herramienta para .rar: instala `unrar` o `unar` (p.ej. `sudo dnf install unar`)"
    );
}

/// Ejecuta `bin <args> <archive>` y recoge las líneas de stdout con `f`.
fn list_lines<T>(
    bin: &str,
    args: &[&str],
    archive: &Path,
    f: impl Fn(&str) -> T,
) -> Result<Vec<T>> {
    let out = std::process::Command::new(bin)
        .args(args)
        .arg(archive)
        .output()
        .with_context(|| format!("listar con {bin}"))?;
    anyhow::ensure!(
        out.status.success(),
        "`{bin}` falló al listar {}: {}",
        archive.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .map(|l| f(l))
        .collect())
}

/// ¿Son todas las entradas seguras para extraer en el destino?
fn validate_entries(names: &[String], archive: &Path) -> Result<()> {
    for n in names {
        anyhow::ensure!(
            archive_entry_safe(n),
            "entrada de {} fuera del destino: {n}",
            archive.display()
        );
    }
    Ok(())
}

/// Extrae un `.zip`/`.rar` con el CLI 7-Zip. Antes valida los nombres listados
/// (el CLI no sanea `..`/absolutas igual que la librería Rust).
fn extract_with_7z(bin: &str, archive: &Path, dest: &Path) -> Result<()> {
    let list = std::process::Command::new(bin)
        .args(["l", "-ba", "-slt"])
        .arg(archive)
        .output()
        .with_context(|| format!("listar {bin}"))?;
    anyhow::ensure!(
        list.status.success(),
        "`{bin} l` falló sobre {}",
        archive.display()
    );
    let text = String::from_utf8_lossy(&list.stdout);
    let mut names: Vec<&str> = text
        .lines()
        .filter_map(|l| l.strip_prefix("Path = "))
        .collect();
    // La primera línea es el propio archivo.
    if !names.is_empty() {
        names.remove(0);
    }
    for n in &names {
        anyhow::ensure!(
            archive_entry_safe(n),
            "entrada zip fuera del destino: {n}"
        );
    }
    let out = std::process::Command::new(bin)
        .args(["x", "-y"])
        .arg(format!("-o{}", dest.display()))
        .arg("--")
        .arg(archive)
        .output()
        .with_context(|| format!("extraer con {bin}"))?;
    anyhow::ensure!(
        out.status.success(),
        "`{bin} x` falló: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    tracing::info!("extraído con {bin}: {}", archive.display());
    Ok(())
}

/// Elimina symlinks bajo `root` sin seguirlos (devuelve cuántos quitó).
fn sweep_symlinks(root: &Path) -> Result<usize> {
    let mut n = 0;
    for e in WalkDir::new(root).into_iter().filter_map(|e| e.ok()) {
        let p = e.path();
        if fs::symlink_metadata(p)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            fs::remove_file(p)
                .or_else(|_| fs::remove_dir(p))
                .with_context(|| format!("quitar symlink {}", p.display()))?;
            n += 1;
        }
    }
    Ok(n)
}

/// Smart Root Detection: recorre el árbol extraído y devuelve el nivel con
/// más señales de "raíz real de mod" (plugins o carpetas típicas).
/// Si no hay señales, devuelve el propio `staged`.
pub fn find_mod_root(staged: &Path) -> PathBuf {
    let mut best: Option<(i32, usize, PathBuf)> = None; // (score, depth, path)

    for entry in WalkDir::new(staged)
        .max_depth(4)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_dir())
    {
        let dir = entry.path();
        let depth = entry.depth();
        let score = score_dir(dir);
        if score > 0 {
            let replace = match &best {
                None => true,
                Some((bs, bd, _)) => score > *bs || (score == *bs && depth < *bd),
            };
            if replace {
                best = Some((score, depth, dir.to_path_buf()));
            }
        }
    }

    best.map(|(_, _, p)| p).unwrap_or_else(|| staged.to_path_buf())
}

fn score_dir(dir: &Path) -> i32 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut score = 0;
    for e in entries.filter_map(|e| e.ok()) {
        let p = e.path();
        let name_lc = e.file_name().to_string_lossy().to_ascii_lowercase();
        if p.is_file() {
            if let Some(ext) = p.extension().and_then(|x| x.to_str()) {
                if PLUGIN_EXTS.contains(&ext.to_ascii_lowercase().as_str()) {
                    score += 10;
                }
            }
        } else if p.is_dir() && KNOWN_DIRS.contains(&name_lc.as_str()) {
            score += 5;
        }
    }
    score
}

/// Hijo `data/` (case-insensitive) con contenido de mod, si existe.
fn data_child(root: &Path) -> Option<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return None;
    };
    for e in entries.filter_map(|e| e.ok()) {
        let p = e.path();
        if p.is_dir() && e.file_name().to_string_lossy().to_ascii_lowercase() == "data" {
            let non_empty = fs::read_dir(&p).map(|mut it| it.next().is_some()).unwrap_or(false);
            if non_empty {
                return Some(p);
            }
        }
    }
    None
}

/// Copia todos los hermanos del `Data/` (archivos y carpetas) tal cual.
fn copy_siblings_except(root: &Path, data_dir: &Path, dest: &Path) -> Result<()> {
    let Ok(entries) = fs::read_dir(root) else {
        return Ok(());
    };
    for e in entries.filter_map(|e| e.ok()) {
        let p = e.path();
        if p == *data_dir {
            continue;
        }
        copy_rec(&p, &dest.join(e.file_name()))?;
    }
    Ok(())
}

/// Convierte TODO el árbol a minúsculas (archivos y carpetas), de más
/// profundo a menos profundo para no invalidar rutas padre.
pub fn normalize_lowercase(root: &Path) -> Result<()> {
    // Recolectar primero, renombrar después (de más profundo a raíz).
    let mut entries: Vec<PathBuf> = WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .filter_map(|e| e.ok())
        .map(|e| e.path().to_path_buf())
        .collect();
    entries.sort_by_key(|p| std::cmp::Reverse(p.components().count()));

    for path in entries {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower == name {
            continue;
        }
        let Some(parent) = path.parent() else {
            continue;
        };
        let target = parent.join(&lower);
        if target == path {
            continue;
        }
        if !target.exists() {
            fs::rename(&path, &target)
                .with_context(|| format!("renombrar {} -> {}", path.display(), target.display()))?;
        } else if path.is_dir() && target.is_dir() {
            // Fusión case-only: `Textures/` + `textures/` -> mover hijos.
            merge_dirs(&path, &target)?;
            let _ = fs::remove_dir_all(&path);
        } else {
            anyhow::bail!(
                "colisión al normalizar: {} ya existe (origen {})",
                target.display(),
                path.display()
            );
        }
    }
    Ok(())
}

fn merge_dirs(src: &Path, dst: &Path) -> Result<()> {
    for e in fs::read_dir(src)? {
        let e = e?;
        let from = e.path();
        let to = dst.join(e.file_name());
        if from.is_dir() {
            fs::create_dir_all(&to)?;
            merge_dirs(&from, &to)?;
        } else if !to.exists() {
            fs::rename(&from, &to)?;
        } else {
            anyhow::bail!("colisión al fusionar {}", to.display());
        }
    }
    Ok(())
}

/// Copia el CONTENIDO de `src` dentro de `dst` (no el dir en sí).
pub(crate) fn copy_contents(src: &Path, dst: &Path) -> Result<()> {
    for e in fs::read_dir(src)
        .with_context(|| format!("leer raíz del mod {}", src.display()))?
    {
        let e = e?;
        copy_rec(&e.path(), &dst.join(e.file_name()))?;
    }
    Ok(())
}

pub(crate) fn copy_rec(src: &Path, dst: &Path) -> Result<()> {
    if src.is_dir() {
        fs::create_dir_all(dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_rec(&e.path(), &dst.join(e.file_name()))?;
        }
    } else {
        if let Some(p) = dst.parent() {
            fs::create_dir_all(p)?;
        }
        fs::copy(src, dst)?;
    }
    Ok(())
}

/// Crea un `.zip` sintético mal empaquetado para el E2E:
/// `CoolSword/Data/Textures/...` + `CoolSword/CoolSword.ESP` en mayúsculas.
pub fn create_synthetic_zip(path: &Path) -> Result<()> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    let file = fs::File::create(path)?;
    let mut w = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    w.add_directory("CoolSword/", opts)?;
    w.add_directory("CoolSword/Data/", opts)?;
    w.add_directory("CoolSword/Data/Textures/", opts)?;
    w.start_file("CoolSword/CoolSword.ESP", opts)?;
    io::Write::write_all(&mut w, b"fake plugin")?;
    w.start_file("CoolSword/Data/Textures/SWORD.DDS", opts)?;
    io::Write::write_all(&mut w, b"fake dds")?;
    w.start_file("CoolSword/Readme.TXT", opts)?;
    io::Write::write_all(&mut w, b"readme")?;
    w.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sec_root(tag: &str) -> PathBuf {
        let r = PathBuf::from(format!("/tmp/nf_sec_test-{tag}"));
        if r.exists() {
            std::fs::remove_dir_all(&r).unwrap();
        }
        std::fs::create_dir_all(&r).unwrap();
        r
    }

    /// Fixtures opcionales de archives reales: ruta indicada en
    /// `NORTHFORGE_TEST_MODS`. Si no está definida, los tests se omiten.
    fn test_mods_dir() -> Option<PathBuf> {
        std::env::var_os("NORTHFORGE_TEST_MODS").map(PathBuf::from)
    }

    #[test]
    fn archive_entry_safe_rejects_escape() {
        for bad in ["../x", "a/../../b", "/abs/path", ""] {
            // "" es inocuo pero inútil; el extractor lo trataría como dir.
            if bad.is_empty() {
                continue;
            }
            assert!(!archive_entry_safe(bad), "debió rechazar {bad:?}");
        }
        for ok in ["mod/file.txt", "Data/textures/a.dds", "fomod/ModuleConfig.xml"] {
            assert!(archive_entry_safe(ok), "debió aceptar {ok:?}");
        }
    }

    /// Regresión FSMP 3.5.0: zip con LZMA:eos que tumba al decodificador
    /// Rust. La vía nativa debe fallar y `decompress` rescatarlo con `7z`.
    /// Se salta si el archivo no está (igual que el test USSEP).
    #[test]
    fn fsmp_lzma_eos_via_7z_fallback() {
        let Some(dir) = test_mods_dir() else {
            eprintln!("SKIP: define NORTHFORGE_TEST_MODS");
            return;
        };
        let zip = dir.join("FSMP 3.5.0 57339 3.5.0 2026-07-02T20-50Z N2AYL5aEx.zip");
        if !zip.is_file() {
            eprintln!("SKIP: sin FSMP en NORTHFORGE_TEST_MODS");
            return;
        }
        if find_7z().is_none() {
            eprintln!("SKIP: sin `7z` en PATH");
            return;
        }
        // La vía Rust pura falla con este archivo (no vacuo: el fallback trabaja).
        let probe = PathBuf::from("/tmp/nf_fsmp_probe");
        if probe.exists() {
            std::fs::remove_dir_all(&probe).unwrap();
        }
        std::fs::create_dir_all(&probe).unwrap();
        let mut za = zip::ZipArchive::new(fs::File::open(&zip).unwrap()).unwrap();
        assert!(
            za.extract(&probe).is_err(),
            "la vía Rust ya lo abre: el test no prueba el fallback"
        );
        std::fs::remove_dir_all(&probe).unwrap();

        // `decompress` lo rescata y deja el FOMOD visible.
        let root = sec_root("fsmp");
        let dest = root.join("staging");
        decompress(&zip, &dest).unwrap();
        assert!(dest.join("fomod/ModuleConfig.xml").is_file()
            || dest.join("FOMOD/ModuleConfig.xml").is_file()
            || crate::fomod::find_fomod(&dest).is_some());
        // Y el wizard entiende su ModuleConfig (pasos/grupos reales).
        let loc = crate::fomod::find_fomod(&dest).expect("fomod de FSMP");
        let cfg = crate::fomod::module_config_path(&loc).expect("ModuleConfig de FSMP");
        let data = crate::fomod::parse_module_config(&cfg).expect("parse ModuleConfig FSMP");
        assert!(!data.steps.is_empty(), "FSMP sin pasos parseados");
        assert!(
            data.steps.iter().map(|s| s.groups.len()).sum::<usize>() > 0,
            "FSMP sin grupos parseados"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Un zip con `../` no debe escribir fuera del destino (zip 2.x sanea).
    #[test]
    fn zip_traversal_does_not_escape() {
        let root = sec_root("traversal");
        let zpath = root.join("evil.zip");
        let file = fs::File::create(&zpath).unwrap();
        let mut w = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        w.start_file("../../nf_sec_evil_outside.txt", opts).unwrap();
        io::Write::write_all(&mut w, b"evil").unwrap();
        w.start_file("ok.txt", opts).unwrap();
        io::Write::write_all(&mut w, b"ok").unwrap();
        w.finish().unwrap();

        let dest = root.join("staging");
        let _ = decompress(&zpath, &dest); // dé error o sanee: lo que importa es no escapar
        assert!(
            !PathBuf::from("/tmp/nf_sec_evil_outside.txt").exists()
                && !root.join("nf_sec_evil_outside.txt").exists(),
            "el zip escapó del destino"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Los symlinks del archive se eliminan al extraer (no se siguen).
    #[test]
    fn zip_symlinks_are_swept() {
        let root = sec_root("symlink");
        let zpath = root.join("link.zip");
        let file = fs::File::create(&zpath).unwrap();
        let mut w = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        w.add_symlink("evil-link", "/etc/hostname", opts).unwrap();
        w.start_file("real.txt", opts).unwrap();
        io::Write::write_all(&mut w, b"real").unwrap();
        w.finish().unwrap();

        let dest = root.join("staging");
        decompress(&zpath, &dest).unwrap();
        assert!(dest.join("real.txt").is_file());
        assert!(
            !dest.join("evil-link").exists()
                && fs::symlink_metadata(dest.join("evil-link")).is_err(),
            "quedó un symlink en el staging"
        );
        // Prueba no vacua: sin barrido, el zip SÍ deja un symlink real.
        let raw = root.join("raw");
        fs::create_dir_all(&raw).unwrap();
        zip::ZipArchive::new(fs::File::open(&zpath).unwrap()).unwrap()
            .extract(&raw)
            .unwrap();
        assert!(
            fs::symlink_metadata(raw.join("evil-link"))
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "el fixture no traía symlink (test vacuo)"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// mod_id con `..` se rechaza antes de tocar el disco.
    #[test]
    fn ingest_rejects_bad_mod_id() {
        let root = sec_root("modid");
        let storage = Storage::with_root(root.join("nf"));
        let zpath = root.join("m.zip");
        create_synthetic_zip(&zpath).unwrap();
        let r = ingest_archive(&storage, "skyrim_se", "../evil", "Evil", "1.0", &zpath);
        assert!(r.is_err());
        assert!(!root.join("nf").join("games").join("skyrim_se").join("evil").exists());
        assert!(!root.join("evil").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Regresión: un `.rar` real (VRIK) se extrae con las herramientas del
    /// sistema. Se salta si no existe el archivo o no hay `unrar`/`unar`.
    #[test]
    fn rar_real_extract_if_present() {
        let Some(dir) = test_mods_dir() else {
            eprintln!("SKIP: define NORTHFORGE_TEST_MODS");
            return;
        };
        let rar = dir.join("VRIK Player Avatar 23416 0.8.7 2026-09-18T11-54Z tSBIcE7qG.rar");
        if !rar.is_file() {
            eprintln!("SKIP: sin VRIK .rar en NORTHFORGE_TEST_MODS");
            return;
        }
        if find_in_path(&["unrar"]).is_none() && find_in_path(&["unar"]).is_none() {
            eprintln!("SKIP: sin unrar/unar");
            return;
        }
        let root = sec_root("rar");
        let dest = root.join("staging");
        decompress(&rar, &dest).unwrap();
        // decompress preserva el casing original del archive.
        assert!(
            dest.join("SKSE/Plugins/VRIK.dll").is_file() || dest.join("vrik.esp").is_file(),
            "no se extrajo lo esperado del .rar"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
