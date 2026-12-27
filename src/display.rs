use std::path::Path;

use anyhow::{Context, Result};

/// Ajustes de pantalla de Bethesda (`[Display]` en *Prefs.ini), editados
/// preservando comentarios, orden y CRLF del archivo original.
///
/// Modos (Skyrim SE / Skyrim VR, verificado contra INIs reales):
/// - Completa: `bFull Screen=1`, `bBorderless=0`
/// - Sin bordes: `bFull Screen=0`, `bBorderless=1`
/// - Ventana: ambos a 0.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayMode {
    Fullscreen,
    Borderless,
    Windowed,
}

impl DisplayMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            DisplayMode::Fullscreen => "fullscreen",
            DisplayMode::Borderless => "borderless",
            DisplayMode::Windowed => "windowed",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "fullscreen" => Ok(DisplayMode::Fullscreen),
            "borderless" => Ok(DisplayMode::Borderless),
            "windowed" => Ok(DisplayMode::Windowed),
            other => anyhow::bail!("modo inválido: {other} (fullscreen|borderless|windowed)"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DisplaySettings {
    pub mode: DisplayMode,
    pub width: u32,
    pub height: u32,
    pub vsync: bool,
}

impl Default for DisplaySettings {
    fn default() -> Self {
        Self {
            mode: DisplayMode::Windowed,
            width: 1920,
            height: 1080,
            vsync: true,
        }
    }
}

fn get(lines: &[(String, Option<String>)], key: &str) -> Option<String> {
    lines.iter().rev().find_map(|(k, v)| {
        if k.eq_ignore_ascii_case(key) {
            v.clone()
        } else {
            None
        }
    })
}

/// Parsea preservando: Vec<(clave_normalizada, valor)> + índice de sección.
fn parse_display(raw: &str) -> (Vec<(String, Option<String>)>, Vec<String>) {
    // (entries, raw_lines)
    let mut entries = Vec::new();
    let mut section = String::new();
    for line in raw.split('\n') {
        let t = line.trim().trim_end_matches('\r');
        if t.starts_with('[') && t.ends_with(']') {
            section = t[1..t.len() - 1].to_string();
            continue;
        }
        if section.eq_ignore_ascii_case("display") {
            if let Some(eq) = line.find('=') {
                let key = line[..eq].trim().to_string();
                let mut val = line[eq + 1..].trim().to_string();
                if val.ends_with('\r') {
                    val.pop();
                }
                entries.push((key, Some(val)));
                continue;
            }
        }
        entries.push((String::new(), None)); // marcador no-editable
    }
    // Devolvemos también las líneas crudas aparte.
    (entries, raw.split('\n').map(|s| s.to_string()).collect())
}

pub fn read_display(prefs_path: &Path) -> Result<DisplaySettings> {
    let raw = std::fs::read_to_string(prefs_path)
        .with_context(|| format!("leer {}", prefs_path.display()))?;
    let (entries, _) = parse_display(&raw);
    let mut out = DisplaySettings::default();
    let full = get(&entries, "bFull Screen").and_then(|v| v.parse::<i32>().ok());
    let bord = get(&entries, "bBorderless").and_then(|v| v.parse::<i32>().ok());
    out.mode = match (full, bord) {
        (Some(1), Some(0)) => DisplayMode::Fullscreen,
        (_, Some(1)) => DisplayMode::Borderless,
        _ => DisplayMode::Windowed,
    };
    if let Some(w) = get(&entries, "iSize W").and_then(|v| v.parse::<u32>().ok()) {
        out.width = w;
    }
    if let Some(h) = get(&entries, "iSize H").and_then(|v| v.parse::<u32>().ok()) {
        out.height = h;
    }
    if let Some(v) = get(&entries, "iPresentInterval").and_then(|v| v.parse::<i32>().ok()) {
        out.vsync = v != 0;
    }
    Ok(out)
}

/// Escribe los ajustes conservando comentarios, orden y CRLF.
/// Crea `[Display]` y las claves que falten.
pub fn write_display(prefs_path: &Path, s: &DisplaySettings) -> Result<()> {
    anyhow::ensure!(
        (640..=7680).contains(&s.width) && (480..=4320).contains(&s.height),
        "resolución fuera de rango: {}x{}",
        s.width,
        s.height
    );
    let raw = std::fs::read_to_string(prefs_path).unwrap_or_default();
    let crlf = raw.contains("\r\n");
    let mut lines: Vec<String> = raw.split('\n').map(|l| l.to_string()).collect();

    let mut want: Vec<(String, String)> = vec![
        (
            "bFull Screen".into(),
            if s.mode == DisplayMode::Fullscreen {
                "1".into()
            } else {
                "0".into()
            },
        ),
        (
            "bBorderless".into(),
            if s.mode == DisplayMode::Borderless {
                "1".into()
            } else {
                "0".into()
            },
        ),
        ("iSize W".into(), s.width.to_string()),
        ("iSize H".into(), s.height.to_string()),
        (
            "iPresentInterval".into(),
            if s.vsync { "1".into() } else { "0".into() },
        ),
    ];

    // Localiza [Display] (case-insensitive).
    let mut in_display = false;
    let mut display_idx = None::<usize>;
    let mut next_section_idx = None::<usize>;
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim().trim_end_matches('\r');
        if t.starts_with('[') && t.ends_with(']') {
            if in_display && next_section_idx.is_none() {
                next_section_idx = Some(i);
                break;
            }
            in_display = t[1..t.len() - 1].eq_ignore_ascii_case("display");
            if in_display && display_idx.is_none() {
                display_idx = Some(i);
            }
        }
    }

    // Reemplaza valores existentes (TODAS las ocurrencias: el juego lee la
    // última, así que dejar duplicados viejos ignoraría el ajuste).
    if let Some(d0) = display_idx {
        let end = next_section_idx.unwrap_or(lines.len());
        let mut seen = std::collections::HashSet::new();
        for i in d0..end {
            if let Some(eq) = lines[i].find('=') {
                let key = lines[i][..eq].trim().to_string();
                if let Some(v) = want
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&key))
                    .map(|(_, v)| v.clone())
                {
                    let head = lines[i][..=eq].to_string();
                    lines[i] = format!("{head}{v}");
                    seen.insert(key.to_ascii_lowercase());
                }
            }
        }
        want.retain(|(k, _)| !seen.contains(&k.to_ascii_lowercase()));
        // Las que falten se añaden al final de la sección.
        let at = next_section_idx.unwrap_or(lines.len());
        for (k, v) in want.iter().rev() {
            lines.insert(at, format!("{k}={v}"));
        }
    } else {
        // Sin sección: crearla al final.
        if !lines.is_empty() && !lines.last().map(|l| l.trim().is_empty()).unwrap_or(true) {
            lines.push(String::new());
        }
        lines.push("[Display]".to_string());
        for (k, v) in want {
            lines.push(format!("{k}={v}"));
        }
    }

    let mut out = lines.join("\n");
    if crlf {
        // Normaliza para no mezclar terminaciones (las nuevas líneas nacen sin \r).
        out = out.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    if let Some(parent) = prefs_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(prefs_path, out)
        .with_context(|| format!("escribir {}", prefs_path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "; comentario de cabecera\r\n[Display]\r\nbFull Screen=0\r\nbBorderless=0\r\niSize H=1080\r\niSize W=1920\r\n; otro comentario\r\n[General]\r\nfoo=1\r\n";

    #[test]
    fn read_modes_and_write_preserves() {
        let dir = std::path::PathBuf::from("/tmp/nf_disp_test");
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("SkyrimPrefs.ini");
        std::fs::write(&p, SAMPLE).unwrap();

        let s = read_display(&p).unwrap();
        assert_eq!(s.mode, DisplayMode::Windowed);
        assert_eq!((s.width, s.height), (1920, 1080));

        write_display(
            &p,
            &DisplaySettings {
                mode: DisplayMode::Borderless,
                width: 2560,
                height: 1440,
                vsync: false,
            },
        )
        .unwrap();
        let raw = std::fs::read_to_string(&p).unwrap();
        // Preserva comentarios, orden, CRLF y claves intactas.
        assert!(raw.contains("; comentario de cabecera\r\n"));
        assert!(raw.contains("; otro comentario\r\n"));
        assert!(raw.contains("[General]"));
        assert!(raw.contains("bBorderless=1"));
        assert!(raw.contains("bFull Screen=0"));
        assert!(raw.contains("iSize W=2560"));
        assert!(raw.contains("iSize H=1440"));
        // iPresentInterval no existía: se añade.
        assert!(raw.contains("iPresentInterval=0"));

        let s2 = read_display(&p).unwrap();
        assert_eq!(s2.mode, DisplayMode::Borderless);
        assert_eq!((s2.width, s2.height), (2560, 1440));
        assert!(!s2.vsync);

        // Fullscreen.
        write_display(
            &p,
            &DisplaySettings {
                mode: DisplayMode::Fullscreen,
                ..Default::default()
            },
        )
        .unwrap();
        let raw2 = std::fs::read_to_string(&p).unwrap();
        assert!(raw2.contains("bFull Screen=1"));
        assert!(raw2.contains("bBorderless=0"));

        // Fuera de rango falla sin tocar.
        assert!(write_display(
            &p,
            &DisplaySettings { width: 100, ..Default::default() }
        )
        .is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Claves duplicadas (el juego las genera): TODAS se actualizan,
    /// porque el motor lee la última.
    #[test]
    fn duplicate_keys_all_replaced() {
        let dir = std::path::PathBuf::from("/tmp/nf_disp_dup_test");
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("SkyrimPrefs.ini");
        std::fs::write(
            &p,
            "[Display]\nbFull Screen=0\nbBorderless=0\nbBorderless=0\n[General]\n",
        )
        .unwrap();
        write_display(
            &p,
            &DisplaySettings {
                mode: DisplayMode::Borderless,
                ..Default::default()
            },
        )
        .unwrap();
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(!raw.contains("bBorderless=0"), "quedó un duplicado viejo: {raw:?}");
        assert_eq!(raw.matches("bBorderless=1").count(), 2);
        assert_eq!(read_display(&p).unwrap().mode, DisplayMode::Borderless);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
