//! Detección de la versión de un mod a partir de metadatos disponibles:
//! - nombres de archivo de Nexus (formato antiguo `Nombre-ID-1-2-3-ts` y
//!   formato nuevo `Nombre ID 1.2.3 2026-01-01T00-00Z token`),
//! - `meta.ini` (MO2) incluido dentro del mod,
//! - nombres de descargas en `downloads/` emparejados con el id del mod.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Nombre de archivo de Nexus interpretado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedArchiveName {
    /// Slug del nombre del mod (sin id de Nexus ni versión).
    pub name_slug: String,
    /// Versión extraída, tal como se mostrará (p. ej. "1.5.0", "4.2.6a").
    pub version: String,
}

/// Palabras que pueden aparecer después de la versión en un nombre de Nexus
/// (sufijos de edición/variante) sin invalidar la detección.
const TAIL_SUFFIXES: &[&str] = &[
    "beta", "alpha", "full", "final", "hotfix", "optimized", "loose", "release", "fix",
    "se", "sse", "ae", "vr", "le", "2k", "4k", "optional", "main", "hq", "lq", "patch",
];

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn slug(s: &str) -> String {
    let out: Vec<String> = s
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_string())
        .collect();
    out.join("-")
}

/// Token de versión al estilo cascada (`1`, `10`, `6a`, `4b`, `08`) o ya
/// punteado (`v5.7.3`, `1.5`).
fn is_version_token(tok: &str) -> bool {
    if tok.is_empty() {
        return false;
    }
    let t = tok.trim_start_matches(['v', 'V']);
    if t.contains('.') {
        return looks_dotted_version(t);
    }
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 || digits > 3 {
        return false;
    }
    let rest: String = t.chars().skip(digits).collect();
    rest.len() <= 1 && rest.chars().all(|c| c.is_ascii_alphabetic())
}

/// `4.3.9c`, `0.267.0`, `0.5`... cada componente: 1-3 dígitos y letra opcional.
fn looks_dotted_version(s: &str) -> bool {
    if !s.contains('.') {
        return false;
    }
    s.split('.').all(|p| {
        let digits = p.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 || digits > 3 {
            return false;
        }
        let rest: String = p.chars().skip(digits).collect();
        rest.len() <= 1 && rest.chars().all(|c| c.is_ascii_alphabetic())
    })
}

/// Marca de tiempo ISO compacta de Nexus: `2026-12-26T22-55Z`.
fn is_iso_timestamp(tok: &str) -> bool {
    let b = tok.as_bytes();
    if b.len() < 17 {
        return false;
    }
    let digits = |r: std::ops::Range<usize>| {
        b.get(r)
            .map(|s| s.iter().all(u8::is_ascii_digit))
            .unwrap_or(false)
    };
    if !(digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && digits(8..10)
        && (b[10] == b'T' || b[10] == b't')
        && digits(11..13)
        && (b[13] == b'-' || b[13] == b':')
        && digits(14..16))
    {
        return false;
    }
    let rest = &b[16..];
    if rest.ends_with(b"Z") || rest.ends_with(b"z") {
        let mid = &rest[..rest.len() - 1];
        if mid.is_empty() {
            return true;
        }
        if mid.len() >= 3
            && (mid[0] == b'-' || mid[0] == b':')
            && mid[1..].iter().all(|c| c.is_ascii_digit() || *c == b'.')
        {
            return true;
        }
    }
    false
}

fn is_tail_ok(tok: &str) -> bool {
    if tok.len() >= 9 && is_digits(tok) {
        return true; // timestamp unix
    }
    TAIL_SUFFIXES.contains(&tok.to_ascii_lowercase().as_str())
}

/// Posición del sufijo `-YYYY-MM-DDt...` en un slug (nombres nuevos de Nexus
/// pasados a id de carpeta), o `stem.len()` si no lo hay.
fn iso_cut(stem: &str) -> usize {
    let b = stem.as_bytes();
    let mut i = 1;
    while i + 12 <= b.len() {
        if b[i] == b'-'
            && b[i + 1..i + 5].iter().all(u8::is_ascii_digit)
            && b[i + 5] == b'-'
            && b[i + 6..i + 8].iter().all(u8::is_ascii_digit)
            && b[i + 8] == b'-'
            && b[i + 9..i + 11].iter().all(u8::is_ascii_digit)
            && (b[i + 11] == b't' || b[i + 11] == b'T')
        {
            return i;
        }
        i += 1;
    }
    stem.len()
}

/// Formato nuevo: `Nombre del mod 12345 1.2.3 2026-01-01T00-00Z token`.
fn parse_space_format(stem: &str) -> Option<ParsedArchiveName> {
    let toks: Vec<&str> = stem.split_whitespace().collect();
    for (i, t) in toks.iter().enumerate() {
        if is_iso_timestamp(t) && i >= 2 {
            let ver = toks[i - 1];
            let modid = toks[i - 2];
            if is_digits(modid) && modid.len() <= 7 && looks_dotted_version(ver.trim_start_matches(['v', 'V'])) {
                let name_slug = slug(&toks[..i - 2].join(" "));
                return Some(ParsedArchiveName {
                    name_slug,
                    version: ver.trim_start_matches(['v', 'V']).to_string(),
                });
            }
        }
    }
    // Sin timestamp: `Nombre del mod 12345 1.2.3`
    if toks.len() >= 3 {
        let ver = toks[toks.len() - 1];
        let modid = toks[toks.len() - 2];
        if is_digits(modid)
            && modid.len() >= 3
            && modid.len() <= 7
            && looks_dotted_version(ver.trim_start_matches(['v', 'V']))
        {
            return Some(ParsedArchiveName {
                name_slug: slug(&toks[..toks.len() - 2].join(" ")),
                version: ver.trim_start_matches(['v', 'V']).to_string(),
            });
        }
    }
    None
}

/// Formato clásico: `Nombre-12345-1-2-3-1700000000` (o sin timestamp).
fn parse_hyphen_format(stem: &str) -> Option<ParsedArchiveName> {
    let cut = iso_cut(stem);
    let stem = &stem[..cut];
    let toks: Vec<&str> = stem.split('-').collect();
    // (nº componentes de versión, índice modid, versión)
    let mut best: Option<(usize, usize, String)> = None;
    for i in 0..toks.len() {
        let t = toks[i];
        if !is_digits(t) || t.len() < 3 || t.len() > 7 {
            continue; // modid de Nexus (no un número del nombre ni un timestamp)
        }
        let mut j = i + 1;
        let mut parts: Vec<String> = Vec::new();
        while j < toks.len() && parts.len() < 4 && is_version_token(toks[j]) {
            parts.push(toks[j].to_string());
            j += 1;
        }
        if parts.is_empty() {
            continue;
        }
        if !toks[j..].iter().all(|t| is_tail_ok(t)) {
            continue;
        }
        let version = parts
            .iter()
            .map(|p| p.trim_start_matches(['v', 'V']))
            .collect::<Vec<_>>()
            .join(".");
        let score = parts.len();
        if best.as_ref().map(|b| score > b.0).unwrap_or(true) {
            best = Some((score, i, version));
        }
    }
    let (_, i_modid, version) = best?;
    let name_slug = slug(&toks[..i_modid].join(" "));
    Some(ParsedArchiveName { name_slug, version })
}

/// Interpreta un nombre de archivo/ID de Nexus (sin extensión) con id de mod.
pub fn parse_archive_name(stem: &str) -> Option<ParsedArchiveName> {
    parse_space_format(stem).or_else(|| parse_hyphen_format(stem))
}

/// Versión embebida como sufijo `v1-2-3` (p. ej. ids de FOMOD tipo
/// `bijin-npcs-v1-2-1` o `skyui-v1-2-2`).
fn from_v_suffix(stem: &str) -> Option<String> {
    let toks: Vec<&str> = stem.split('-').collect();
    let mut start = toks.len();
    while start > 0 {
        let t = toks[start - 1];
        if is_version_token(t) && !(t.starts_with('v') || t.starts_with('V')) {
            start -= 1;
        } else {
            break;
        }
    }
    if start == 0 || start >= toks.len() {
        return None;
    }
    let prev = toks[start - 1];
    let stripped = prev.strip_prefix('v').or_else(|| prev.strip_prefix('V'))?;
    if !is_version_token(prev) || stripped.is_empty() {
        return None;
    }
    let mut parts = vec![stripped.trim_start_matches(['v', 'V']).to_string()];
    for p in &toks[start..] {
        parts.push(p.trim_start_matches(['v', 'V']).to_string());
    }
    Some(parts.join("."))
}

/// Versión punteada precedida de `v` en cualquier parte (p. ej. `SkyUI.v1.2.2`).
fn from_dotted_v(stem: &str) -> Option<String> {
    let b = stem.as_bytes();
    let mut i = 0;
    while i + 2 < b.len() {
        if (b[i] == b'v' || b[i] == b'V')
            && b[i + 1].is_ascii_digit()
            && (i == 0 || !b[i - 1].is_ascii_alphanumeric())
        {
            let mut j = i + 1;
            while j < b.len() && (b[j].is_ascii_digit() || b[j] == b'.' || b[j].is_ascii_alphabetic()) {
                j += 1;
            }
            let cand = &stem[i + 1..j];
            if looks_dotted_version(cand) {
                return Some(cand.to_string());
            }
        }
        i += 1;
    }
    None
}

/// Extrae la versión de un nombre de archivo/ID de Nexus (sin extensión).
pub fn from_archive_stem(stem: &str) -> Option<String> {
    if let Some(p) = parse_archive_name(stem) {
        return Some(p.version);
    }
    from_v_suffix(stem).or_else(|| from_dotted_v(stem))
}

/// Versión de MO2 (`meta.ini`): normaliza `1.6.1.0` → `1.6.1`,
/// `4.2.6.0a` → `4.2.6a`, `d2020.1.10.0` → `2020.1.10`.
pub fn normalize_meta_version(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let s = match raw.strip_prefix('d') {
        Some(rest) if rest.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) => rest,
        _ => raw,
    };
    let mut parts: Vec<String> = s.split('.').map(|p| p.trim().to_string()).collect();
    if parts.len() == 4 {
        let last = parts.pop().unwrap();
        let digits: String = last.chars().take_while(|c| c.is_ascii_digit()).collect();
        let letters: String = last.chars().skip_while(|c| c.is_ascii_digit()).collect();
        if letters.is_empty() {
            if digits != "0" {
                parts.push(last);
            }
        } else if digits.is_empty() || digits == "0" {
            if let Some(prev) = parts.last_mut() {
                prev.push_str(&letters);
            }
        } else {
            parts.push(last);
        }
    }
    let out = parts.join(".");
    if out.is_empty() || out == "0" || out == "1.0" {
        None
    } else {
        Some(out)
    }
}

/// Lee `meta.ini` dentro del mod (raíz o subcarpetas) y devuelve su versión.
pub fn from_meta_ini(mod_dir: &Path) -> Option<String> {
    for entry in walkdir::WalkDir::new(mod_dir)
        .max_depth(3)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if !name.eq_ignore_ascii_case("meta.ini") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            if k.trim().eq_ignore_ascii_case("version") {
                if let Some(norm) = normalize_meta_version(v) {
                    return Some(norm);
                }
            }
        }
    }
    None
}

/// Quita sufijos de edición/versión al final de un slug de nombre
/// (`realistic-water-two-se-v5-7-3` → `realistic-water-two`).
fn strip_name_suffixes(slug_str: &str) -> String {
    let mut cur = slug_str;
    loop {
        let Some((rest, last)) = cur.rsplit_once('-') else {
            break;
        };
        let is_ver = is_version_token(last) || (last.starts_with('v') && is_version_token(last));
        let is_suffix = is_ver
            || matches!(
                last,
                "se" | "sse" | "vr" | "le" | "ae" | "special" | "edition" | "definitive"
            );
        if is_suffix && !rest.is_empty() {
            cur = rest;
        } else {
            break;
        }
    }
    cur.to_string()
}

/// Busca en `downloads/` un archivo cuyo nombre coincida con `mod_id` y
/// devuelve su versión. Prefiere coincidencia exacta del slug del nombre y,
/// entre candidatas, la descarga más cercana en fecha al mod. Las
/// coincidencias aproximadas (p. ej. `realistic-water-two-se-v5-7-3`) exigen
/// que la descarga sea casi simultánea a la instalación del mod.
pub fn from_downloads(mod_id: &str, mod_dir_mtime: Option<SystemTime>, downloads: &Path) -> Option<String> {
    let entries = std::fs::read_dir(downloads).ok()?;
    let target = mod_dir_mtime.unwrap_or(SystemTime::UNIX_EPOCH);
    let mut exact: Vec<(Duration, String)> = Vec::new();
    let mut fuzzy: Vec<(Duration, String)> = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        if !p.is_file() {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "zip" | "7z" | "rar") {
            continue;
        }
        let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(parsed) = parse_archive_name(stem) else {
            continue;
        };
        let mt = e.metadata().ok().and_then(|m| m.modified().ok());
        let diff = mt
            .and_then(|m| m.duration_since(target).ok().or_else(|| target.duration_since(m).ok()))
            .unwrap_or(Duration::MAX);
        if parsed.name_slug == mod_id {
            exact.push((diff, parsed.version));
        } else if strip_name_suffixes(&parsed.name_slug) == mod_id {
            fuzzy.push((diff, parsed.version));
        }
    }
    exact.sort_by_key(|x| x.0);
    if let Some((_, v)) = exact.first() {
        return Some(v.clone());
    }
    fuzzy.sort_by_key(|x| x.0);
    if let Some((diff, v)) = fuzzy.first() {
        if *diff <= Duration::from_secs(3600) {
            return Some(v.clone());
        }
    }
    None
}

/// Infiere la versión de un mod ya instalado a partir de su id, las descargas
/// emparejadas y su `meta.ini`, por ese orden.
pub fn detect_installed(mod_id: &str, mod_dir: &Path, downloads_dir: Option<&Path>) -> Option<String> {
    if let Some(v) = from_archive_stem(mod_id) {
        return Some(v);
    }
    if let Some(dl) = downloads_dir {
        let mtime = std::fs::metadata(mod_dir).and_then(|m| m.modified()).ok();
        if let Some(v) = from_downloads(mod_id, mtime, dl) {
            return Some(v);
        }
    }
    from_meta_ini(mod_dir)
}

/// Utilidad para tests: nombre de archivo (con extensión) sin la extensión.
#[allow(dead_code)]
fn stem_of(name: &str) -> String {
    PathBuf::from(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_nexus_names() {
        let cases = [
            ("MCM Helper-53000-1-5-0-1702843613", "1.5.0"),
            ("HIGGS 1.10.10-43930-1-10-10-1768263289", "1.10.10"),
            ("VRIK Player Avatar 23416 0.8.9", "0.8.9"),
            ("SkyrimVRTools-27782-2-3-BETA-1590789255", "2.3"),
            ("Achievements Mods Enabler SE-AE-245-1-41-1715217907", "1.41"),
            ("Amazing Follower Tweaks-6656-3", "3"),
            ("ApachiiSkyHair_v_1_6_Full_optimized-2014-1-6-Full", "1.6"),
            ("Bijin NPCs SE 1.2.1-11287-1-2-1", "1.2.1"),
            ("Book Covers Skyrim SE - Desaturated.7z-901-4-2", "4.2"),
            ("SMIM SE 2-08-659-2-08", "2.08"),
            ("JK's Whiterun V1.4b - SSE-2259-1-4b", "1.4b"),
            ("Unread Books Glow SSE 2.2.1 (Loose)-1296-2-2-1", "2.2.1"),
            ("The Eyes of Beauty SSE-16185-1-2-1-1598238698", "1.2.1"),
            ("Thuldor's Smithing Tweaks-116116-1-0-0-1712511306", "1.0.0"),
            ("RacemenuVR 0.5-156898-0-5-1755251470", "0.5"),
            ("9.0.1 A Quality World Map - Vivid with Stone Roads-5804-9-0-1", "9.0.1"),
            ("Frankly HD Imperial Armor And Weapons 2k-20848-1-0-1540746779", "1.0"),
            ("Realistic Water Two SE v5.7.3-2182-5-7-3-1767473625", "5.7.3"),
            ("Vivid Weathers - Definitive Edition X25-2187-2-5-3-1743181601", "2.5.3"),
            ("RaceMenu VR 0.4.14-19080-0-4-14-1597081369", "0.4.14"),
            ("Point The Way-352-2-0-9-1722033241", "2.0.9"),
        ];
        for (stem, want) in cases {
            assert_eq!(from_archive_stem(stem).as_deref(), Some(want), "stem={stem}");
        }
    }

    #[test]
    fn new_nexus_names() {
        let cases = [
            ("MCM Helper 53000 1.6.3 2026-08-26T18-07Z kATsMWjPO", "1.6.3"),
            ("HIGGS 1.10.10-43930-1-10-10-1768263289", "1.10.10"),
            ("PLANCK 0.8.3 66025 0.8.3 2026-11-22T23-04Z XnIqaSqj1", "0.8.3"),
            ("VRIK Player Avatar 23416 0.8.9 2026-12-16T19-44Z UK35Xq8lT", "0.8.9"),
            ("Engine Fixes NG 62089 7.22.0 2026-12-26T22-55Z XnIqaSdMi", "7.22.0"),
            ("SkyrimVRESL 106712 1.3.3 2026-10-31T17-10Z Z3mWyIZ6u", "1.3.3"),
            ("VR Address Library 58101 0.267.0 2026-09-18T09-08Z Dc5uGkvaj", "0.267.0"),
            ("Unofficial Skyrim Special Edition Patch 266 4.3.9c 2026-09-05T22-22Z lNkz9LChN", "4.3.9c"),
            ("Spell Wheel VR 47630 1.5.11 2026-08-09T21-28Z L5WQbqYI9", "1.5.11"),
        ];
        for (stem, want) in cases {
            assert_eq!(from_archive_stem(stem).as_deref(), Some(want), "stem={stem}");
        }
    }

    #[test]
    fn mod_ids_and_v_suffixes() {
        let cases = [
            ("vrik-player-avatar-23416-0-8-9-2026-12-16t19-44z-uk35xq8lt", "0.8.9"),
            ("engine-fixes-ng-62089-7-22-0-2026-12-26t22-55z-xniqasdmi", "7.22.0"),
            ("skyrimvresl-106712-1-3-3-2026-10-31t17-10z-z3mwyiz6u", "1.3.3"),
            ("vr-address-library-58101-0-267-0-2026-09-18t09-08z-dc5ugkvaj", "0.267.0"),
            ("spell-wheel-vr-47630-1-5-11-2026-08-09t21-28z-l5wqbqyi9", "1.5.11"),
            ("planck-0-8-3-66025-0-8-3-2026-11-22t23-04z-xniqasqj1", "0.8.3"),
            ("skyrimvrtools-27782-2-3-beta-1590789255", "2.3"),
            ("skyrimvrtools-27782-2-3-beta", "2.3"),
            ("bijin-npcs-v1-2-1", "1.2.1"),
            ("bijin-warmaidens-v3-1-3", "3.1.3"),
            ("skyui-v1-2-2", "1.2.2"),
            ("SkyUI.v1.2.2", "1.2.2"),
        ];
        for (stem, want) in cases {
            assert_eq!(from_archive_stem(stem).as_deref(), Some(want), "stem={stem}");
        }
    }

    #[test]
    fn names_without_version_return_none() {
        for stem in [
            "unofficial-skyrim-special-edition-patch-ussep",
            "realistic-water-two",
            "racemenu",
            "Skyrim VR - USSEP 4.2.2 and SSE 1.5.97 Compatibility Patch",
            "skyrim-vr-ussep-4-2-2-and-sse-1-5-97-compatibility-patch",
            "Relationship Dialogue Overhaul - RDO Final-1187-Final",
            "unofficial skyrim special edition patch ussep",
        ] {
            assert_eq!(from_archive_stem(stem), None, "stem={stem}");
        }
    }

    #[test]
    fn parsed_name_slug_for_downloads_matching() {
        let p = parse_archive_name("MCM Helper-53000-1-5-0-1702843613").unwrap();
        assert_eq!(p.name_slug, "mcm-helper");
        assert_eq!(p.version, "1.5.0");

        let p = parse_archive_name("MCM Helper 53000 1.6.3 2026-08-26T18-07Z kATsMWjPO").unwrap();
        assert_eq!(p.name_slug, "mcm-helper");
        assert_eq!(p.version, "1.6.3");

        let p = parse_archive_name("Point The Way-352-2-0-9-1722033241").unwrap();
        assert_eq!(p.name_slug, "point-the-way");
        assert_eq!(p.version, "2.0.9");

        let p = parse_archive_name("Realistic Water Two SE v5.7.3-2182-5-7-3-1767473625").unwrap();
        assert_eq!(strip_name_suffixes(&p.name_slug), "realistic-water-two");
        assert_eq!(p.version, "5.7.3");

        let p = parse_archive_name("RaceMenu VR 0.4.14-19080-0-4-14-1597081369").unwrap();
        assert_eq!(strip_name_suffixes(&p.name_slug), "racemenu");
    }

    #[test]
    fn meta_versions() {
        assert_eq!(normalize_meta_version("1.6.1.0").as_deref(), Some("1.6.1"));
        assert_eq!(normalize_meta_version("4.2.6.0a").as_deref(), Some("4.2.6a"));
        assert_eq!(normalize_meta_version("0.4.19.9").as_deref(), Some("0.4.19.9"));
        assert_eq!(normalize_meta_version("d2020.1.10.0").as_deref(), Some("2020.1.10"));
        assert_eq!(normalize_meta_version("d2026.8.9").as_deref(), Some("2026.8.9"));
        assert_eq!(normalize_meta_version("2.1.3.0").as_deref(), Some("2.1.3"));
        assert_eq!(normalize_meta_version("1.0"), None);
        assert_eq!(normalize_meta_version(""), None);
    }

    #[test]
    fn detect_installed_uses_id_then_meta() {
        let tmp = PathBuf::from("/tmp/nf_version_detect_test");
        let _ = std::fs::remove_dir_all(&tmp);
        let d = tmp.join("plain-mod");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("meta.ini"), "[General]\nversion=2.1.3.0\n").unwrap();
        assert_eq!(detect_installed("plain-mod", &d, None).as_deref(), Some("2.1.3"));
        assert_eq!(
            detect_installed("higgs-1-10-10-43930-1-10-10-1768263289", &d, None).as_deref(),
            Some("1.10.10")
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
