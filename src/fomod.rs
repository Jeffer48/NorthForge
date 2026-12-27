use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use quick_xml::events::Event;
use quick_xml::Reader;
use walkdir::WalkDir;

use crate::data::ModMetadata;
use crate::ingest;
use crate::storage::Storage;

/// Instalador FOMOD (mods con ventana de opciones, p.ej. CBBE/SkyUI):
/// `fomod/ModuleConfig.xml` + pasos/grupos/opciones + flags condicionales.

#[derive(Debug, Clone)]
pub struct FomodLoc {
    /// Dir que contiene `ModuleConfig.xml` (casing original).
    pub fomod_dir: PathBuf,
    /// Raíz del módulo: las rutas `source` son relativas aquí.
    pub base_dir: PathBuf,
}

/// Detecta un instalador FOMOD en un árbol extraído (case-insensitive,
/// hasta 2 niveles de profundidad).
pub fn find_fomod(staged: &Path) -> Option<FomodLoc> {
    let mut cands: Vec<(usize, PathBuf)> = Vec::new();
    for entry in WalkDir::new(staged)
        .max_depth(3)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_dir())
    {
        if entry.file_name().to_string_lossy().to_ascii_lowercase() != "fomod" {
            continue;
        }
        let dir = entry.path();
        let has_config = fs::read_dir(dir).ok()?.any(|e| {
            e.map(|x| {
                x.file_name().to_string_lossy().to_ascii_lowercase() == "moduleconfig.xml"
            })
            .unwrap_or(false)
        });
        if has_config {
            cands.push((entry.depth(), dir.to_path_buf()));
        }
    }
    cands.sort_by_key(|(d, _)| *d);
    cands.into_iter().next().map(|(_, fomod_dir)| {
        let base_dir = fomod_dir
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| staged.to_path_buf());
        FomodLoc { fomod_dir, base_dir }
    })
}

pub(crate) fn module_config_path(loc: &FomodLoc) -> Option<PathBuf> {
    fs::read_dir(&loc.fomod_dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case("moduleconfig.xml"))
                .unwrap_or(false)
        })
}

/// Lee un XML tolerando BOM y encodings de Windows (UTF-16, windows-1252
/// con comillas tipográficas, habitual en FOMODs hechos en Windows).
fn read_xml_text(path: &Path) -> Result<String> {
    let bytes =
        fs::read(path).with_context(|| format!("leer {}", path.display()))?;
    // BOMs.
    if let Some(stripped) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return Ok(std::str::from_utf8(stripped)
            .with_context(|| format!("UTF-8 inválido en {}", path.display()))?
            .to_string());
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (s, _, _) = encoding_rs::UTF_16LE.decode(stripped);
        return Ok(s.into_owned());
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (s, _, _) = encoding_rs::UTF_16BE.decode(stripped);
        return Ok(s.into_owned());
    }
    // Sin BOM: UTF-8 si valida; si no, windows-1252 (cubre smart quotes).
    match std::str::from_utf8(&bytes) {
        Ok(s) => Ok(s.to_string()),
        Err(_) => {
            let (s, _, _) = encoding_rs::WINDOWS_1252.decode(&bytes);
            Ok(s.into_owned())
        }
    }
}

// ---------- Modelo ----------
#[derive(Debug, Clone)]
pub struct FomodData {
    pub name: String,
    pub image: Option<String>,
    pub required: Vec<FileOp>,
    pub steps: Vec<FomodStep>,
    pub conditionals: Vec<ConditionalPattern>,
}

#[derive(Debug, Clone)]
pub struct FileOp {
    pub src: String,
    pub dst: String,
    pub priority: i32,
}

#[derive(Debug, Clone)]
pub struct FomodStep {
    pub name: String,
    /// Sin visible = siempre visible.
    pub visible: Option<VisibleCond>,
    pub groups: Vec<FomodGroup>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    ExactlyOne,
    AtMostOne,
    Any,
}

impl GroupKind {
    fn parse(s: &str) -> Self {
        match s {
            "SelectExactlyOne" => GroupKind::ExactlyOne,
            "SelectAtMostOne" => GroupKind::AtMostOne,
            _ => GroupKind::Any, // SelectAny, SelectAll, SelectAtLeastOne (+ tolerante)
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            GroupKind::ExactlyOne => "exactly_one",
            GroupKind::AtMostOne => "at_most_one",
            GroupKind::Any => "any",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FomodGroup {
    pub name: String,
    pub kind: GroupKind,
    pub visible: Option<VisibleCond>,
    pub options: Vec<FomodOption>,
}

#[derive(Debug, Clone)]
pub struct FomodOption {
    pub name: String,
    pub description: String,
    pub image: Option<String>,
    /// typeDescriptor Required: auto-seleccionada y bloqueada.
    pub required_type: bool,
    pub visible: Option<VisibleCond>,
    pub flags: Vec<(String, String)>,
    pub files: Vec<FileOp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepOp {
    And,
    Or,
}

/// Condición de visibilidad (`<visible>`): OR entre bloques; cada bloque
/// AND/OR según su operador. Sin visible = siempre visible.
#[derive(Debug, Clone, Default)]
pub struct VisibleCond {
    pub blocks: Vec<DepBlock>,
    /// Con dependencias no evaluables (archivos del juego) se MUESTRA
    /// (conservador para UI; en instalación de archivos rige lo contrario).
    pub has_unsupported: bool,
}

#[derive(Debug, Clone)]
pub struct DepBlock {
    pub op: DepOp,
    pub flag_deps: Vec<(String, String)>,
}

/// Resultado de evaluar visibilidad con las selecciones actuales.
pub struct Visibility {
    /// Por paso, en orden.
    pub step_visible: Vec<bool>,
    /// Por gid de grupo (mismo orden que el contador de install), en orden.
    pub group_visible: Vec<bool>,
    /// Selecciones conservadas (ocultas podadas).
    pub kept: HashMap<usize, Vec<usize>>,
    pub pruned_options: usize,
}

/// Evalúa `<visible>` en orden: los flags solo fluyen hacia adelante
/// (pasos/grupos anteriores -> siguientes). Poda selecciones ocultas.
pub fn evaluate_visibility(
    data: &FomodData,
    selections: &HashMap<usize, Vec<usize>>,
) -> Visibility {
    let mut flags: HashMap<String, String> = HashMap::new();
    let mut step_visible = Vec::new();
    let mut group_visible = Vec::new();
    let mut kept = HashMap::new();
    let mut pruned = 0usize;
    let mut gid = 0usize;
    for step in &data.steps {
        if !visible_matches(&step.visible, &flags) {
            step_visible.push(false);
            for _ in &step.groups {
                if let Some(v) = selections.get(&gid) {
                    pruned += v.len();
                }
                group_visible.push(false);
                gid += 1;
            }
            continue;
        }
        step_visible.push(true);
        for group in &step.groups {
            if !visible_matches(&group.visible, &flags) {
                if let Some(v) = selections.get(&gid) {
                    pruned += v.len();
                }
                group_visible.push(false);
                gid += 1;
                continue;
            }
            group_visible.push(true);
            let chosen = selections.get(&gid).cloned().unwrap_or_default();
            let mut kept_opts = Vec::new();
            for oi in chosen {
                match group.options.get(oi) {
                    Some(opt) if visible_matches(&opt.visible, &flags) => {
                        kept_opts.push(oi);
                    }
                    _ => {
                        pruned += 1;
                    }
                }
            }
            // Required siempre entran (si visibles).
            for (oi, opt) in group.options.iter().enumerate() {
                if opt.required_type
                    && visible_matches(&opt.visible, &flags)
                    && !kept_opts.contains(&oi)
                {
                    kept_opts.push(oi);
                }
            }
            kept_opts.sort_unstable();
            // Flags solo de opciones conservadas (flujo hacia adelante).
            for oi in &kept_opts {
                if let Some(opt) = group.options.get(*oi) {
                    for (k, v) in &opt.flags {
                        flags.insert(k.clone(), v.clone());
                    }
                }
            }
            if !kept_opts.is_empty() {
                kept.insert(gid, kept_opts);
            }
            gid += 1;
        }
    }
    Visibility {
        step_visible,
        group_visible,
        kept,
        pruned_options: pruned,
    }
}
/// ¿Se muestra algo con esta condición dados los flags activos?
pub fn visible_matches(vis: &Option<VisibleCond>, flags: &HashMap<String, String>) -> bool {
    let Some(v) = vis else {
        return true;
    };
    if v.has_unsupported {
        return true;
    }
    if v.blocks.is_empty() {
        return true;
    }
    v.blocks.iter().any(|b| {
        let hits: Vec<bool> = b
            .flag_deps
            .iter()
            .map(|(f, val)| flags.get(f).map(|x| x == val).unwrap_or(false))
            .collect();
        match b.op {
            DepOp::And => hits.iter().all(|&h| h),
            DepOp::Or => hits.iter().any(|&h| h),
        }
    })
}

#[derive(Debug, Clone)]
pub struct ConditionalPattern {
    pub op: DepOp,
    pub flag_deps: Vec<(String, String)>,
    pub has_unsupported: bool,
    pub files: Vec<FileOp>,
}

// ---------- Parser (quick-xml, tolerante a tags desconocidos) ----------

fn attr(e: &quick_xml::events::BytesStart, reader: &Reader<&[u8]>, key: &[u8]) -> Option<String> {
    e.attributes()
        .filter_map(|a| a.ok())
        .find(|a| a.key.as_ref() == key)
        .and_then(|a| a.decode_and_unescape_value(reader.decoder()).ok())
        .map(|c| c.into_owned())
}

fn win_path(s: &str) -> String {
    s.replace('\\', "/")
}

/// Lee texto (Text con entities o CDATA) hasta `</end_name>`
/// (comparación case-insensitive: Info.xml capitaliza Name/Version/Author).
fn read_text_into(
    reader: &mut Reader<&[u8]>,
    buf: &mut Vec<u8>,
    end_name: &[u8],
    out: &mut String,
) -> Result<()> {
    loop {
        match reader.read_event_into(buf) {
            Ok(Event::Text(e)) => out.push_str(&e.xml_content()?),
            Ok(Event::CData(e)) => out.push_str(&e.xml_content()?),
            Ok(Event::End(e)) if e.name().as_ref().eq_ignore_ascii_case(end_name) => break,
            Ok(Event::Eof) => break,
            Err(e) => anyhow::bail!("XML inválido: {e}"),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_files(reader: &mut Reader<&[u8]>, buf: &mut Vec<u8>, out: &mut Vec<FileOp>, end_tag: &[u8]) -> Result<()> {
    // folder/file son siempre vacíos en FOMOD; se aceptan ambas formas.
    // (Sin closures: el evento pide prestado `buf` y no puede convivir
    // con capturas a través de iteraciones.)
    loop {
        match reader.read_event_into(buf) {
            Ok(Event::Empty(e)) => {
                if matches!(e.name().as_ref(), b"folder" | b"file") {
                    let src = attr(&e, reader, b"source").unwrap_or_default();
                    let dst = attr(&e, reader, b"destination").unwrap_or_default();
                    let priority = attr(&e, reader, b"priority")
                        .and_then(|p| p.parse::<i32>().ok())
                        .unwrap_or(0);
                    if !src.is_empty() {
                        out.push(FileOp {
                            src: win_path(&src),
                            dst: win_path(&dst),
                            priority,
                        });
                    }
                }
            }
            Ok(Event::Start(e)) => {
                if matches!(e.name().as_ref(), b"folder" | b"file") {
                    let src = attr(&e, reader, b"source").unwrap_or_default();
                    let dst = attr(&e, reader, b"destination").unwrap_or_default();
                    let priority = attr(&e, reader, b"priority")
                        .and_then(|p| p.parse::<i32>().ok())
                        .unwrap_or(0);
                    if !src.is_empty() {
                        out.push(FileOp {
                            src: win_path(&src),
                            dst: win_path(&dst),
                            priority,
                        });
                    }
                }
            }
            Ok(Event::End(e)) if e.name().as_ref() == end_tag => break,
            Ok(Event::Eof) => break,
            Err(e) => anyhow::bail!("XML inválido: {e}"),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_plugin_body(
    reader: &mut Reader<&[u8]>,
    buf: &mut Vec<u8>,
    opt: &mut FomodOption,
) -> Result<()> {
    loop {
        match reader.read_event_into(buf) {
            Ok(Event::Empty(se)) => {
                if se.name().as_ref() == b"image" {
                    if let Some(p) = attr(&se, reader, b"path") {
                        opt.image = Some(win_path(&p));
                    }
                }
            }
            Ok(Event::Start(se)) => match se.name().as_ref() {
                b"description" => {
                    let mut d = String::new();
                    read_text_into(reader, buf, b"description", &mut d)?;
                    opt.description = d.trim().to_string();
                }
                b"image" => {
                    if let Some(p) = attr(&se, reader, b"path") {
                        opt.image = Some(win_path(&p));
                    }
                }
                b"files" => parse_files(reader, buf, &mut opt.files, b"files")?,
                b"conditionFlags" => parse_flags(reader, buf, &mut opt.flags)?,
                b"visible" => {
                    let mut inner = Vec::new();
                    opt.visible = Some(parse_visible(reader, &mut inner)?);
                }
                b"typeDescriptor" => {
                    parse_type_descriptor(reader, buf, &mut *opt)?;
                }
                _ => {}
            },
            Ok(Event::End(ee)) if ee.name().as_ref() == b"plugin" => break,
            Ok(Event::Eof) => break,
            Err(e) => anyhow::bail!("XML inválido: {e}"),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

/// typeDescriptor: texto directo (`<type>Required</type>` legacy) o
/// anidado (`<dependencyType><defaultType name="Required"/></...>`).
/// Solo "Required" exacto auto-selecciona (no RequiredNotUsable).
fn parse_type_descriptor(
    reader: &mut Reader<&[u8]>,
    buf: &mut Vec<u8>,
    opt: &mut FomodOption,
) -> Result<()> {
    loop {
        match reader.read_event_into(buf) {
            Ok(Event::Start(se)) | Ok(Event::Empty(se)) => {
                if matches!(se.name().as_ref(), b"type" | b"defaultType") {
                    if let Some(n) = attr(&se, reader, b"name") {
                        if n.eq_ignore_ascii_case("required") {
                            opt.required_type = true;
                        }
                    }
                }
            }
            Ok(Event::Text(e)) => {
                if e.xml_content()?.trim().eq_ignore_ascii_case("required") {
                    opt.required_type = true;
                }
            }
            Ok(Event::End(e)) if e.name().as_ref() == b"typeDescriptor" => break,
            Ok(Event::Eof) => break,
            Err(e) => anyhow::bail!("XML inválido: {e}"),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_flags(
    reader: &mut Reader<&[u8]>,
    buf: &mut Vec<u8>,
    out: &mut Vec<(String, String)>,
) -> Result<()> {
    loop {
        match reader.read_event_into(buf) {
            Ok(Event::Empty(se)) => {
                if se.name().as_ref() == b"flag" {
                    if let Some(name) = attr(&se, reader, b"name") {
                        out.push((name, String::new()));
                    }
                }
            }
            Ok(Event::Start(se)) => {
                if se.name().as_ref() == b"flag" {
                    if let Some(name) = attr(&se, reader, b"name") {
                        let mut v = String::new();
                        read_text_into(reader, buf, b"flag", &mut v)?;
                        out.push((name, v.trim().to_string()));
                    }
                }
            }
            Ok(Event::End(ee)) if ee.name().as_ref() == b"conditionFlags" => break,
            Ok(Event::Eof) => break,
            Err(e) => anyhow::bail!("XML inválido: {e}"),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_pattern_body(
    reader: &mut Reader<&[u8]>,
    buf: &mut Vec<u8>,
) -> Result<ConditionalPattern> {
    let mut pat = ConditionalPattern {
        op: DepOp::And,
        flag_deps: Vec::new(),
        has_unsupported: false,
        files: Vec::new(),
    };
    loop {
        match reader.read_event_into(buf) {
            Ok(Event::Start(se)) => match se.name().as_ref() {
                b"dependencies" => {
                    let op_str = attr(&se, reader, b"operator").unwrap_or_else(|| "And".into());
                    // Buffer propio: `se` pide prestado `buf`.
                    let mut inner = Vec::new();
                    let (op, deps, unsup) =
                        parse_dependencies_block(reader, &mut inner, &op_str)?;
                    pat.op = op;
                    pat.flag_deps.extend(deps);
                    pat.has_unsupported = pat.has_unsupported || unsup;
                }
                b"files" => parse_files(reader, buf, &mut pat.files, b"files")?,
                _ => {}
            },
            Ok(Event::End(ee)) if ee.name().as_ref() == b"pattern" => break,
            Ok(Event::Eof) => break,
            Err(e) => anyhow::bail!("XML inválido: {e}"),
            _ => {}
        }
        buf.clear();
    }
    Ok(pat)
}

/// Parsea UN bloque `<dependencies>`: operador, flag deps y si hay
/// dependencias no evaluables. `op_str` es el atributo operator ya leído.
fn parse_dependencies_block(
    reader: &mut Reader<&[u8]>,
    buf: &mut Vec<u8>,
    op_str: &str,
) -> Result<(DepOp, Vec<(String, String)>, bool)> {
    let op = if op_str.eq_ignore_ascii_case("or") {
        DepOp::Or
    } else {
        DepOp::And
    };
    let mut flag_deps = Vec::new();
    let mut unsupported = false;
    loop {
        match reader.read_event_into(buf) {
            // flagDependency/fileDependency son casi siempre vacíos (<.../>).
            Ok(Event::Start(se)) | Ok(Event::Empty(se)) => match se.name().as_ref() {
                b"flagDependency" => {
                    if let (Some(f), Some(v)) = (
                        attr(&se, reader, b"flag"),
                        attr(&se, reader, b"value"),
                    ) {
                        flag_deps.push((f, v));
                    }
                }
                b"fileDependency" | b"gameDependency" => {
                    unsupported = true;
                }
                _ => {}
            },
            Ok(Event::End(ee)) if ee.name().as_ref() == b"dependencies" => break,
            Ok(Event::Eof) => break,
            Err(e) => anyhow::bail!("XML inválido: {e}"),
            _ => {}
        }
        buf.clear();
    }
    Ok((op, flag_deps, unsupported))
}

/// Parsea `<visible>` (Start ya consumido): bloques `<dependencies>` y
/// también dependencias directas (`<flagDependency>` suelto = AND
/// implícito, habitual en Bijin).
fn parse_visible(
    reader: &mut Reader<&[u8]>,
    buf: &mut Vec<u8>,
) -> Result<VisibleCond> {
    let mut vis = VisibleCond::default();
    let mut direct_and: Vec<(String, String)> = Vec::new();
    loop {
        match reader.read_event_into(buf) {
            Ok(Event::Start(se)) | Ok(Event::Empty(se)) => {
                match se.name().as_ref() {
                    b"dependencies" => {
                        let op_str =
                            attr(&se, reader, b"operator").unwrap_or_else(|| "And".into());
                        let mut inner = Vec::new();
                        let (op, deps, unsup) =
                            parse_dependencies_block(reader, &mut inner, &op_str)?;
                        vis.blocks.push(DepBlock { op, flag_deps: deps });
                        vis.has_unsupported = vis.has_unsupported || unsup;
                    }
                    b"flagDependency" => {
                        if let (Some(f), Some(v)) = (
                            attr(&se, reader, b"flag"),
                            attr(&se, reader, b"value"),
                        ) {
                            direct_and.push((f, v));
                        }
                    }
                    b"fileDependency" | b"gameDependency" => {
                        vis.has_unsupported = true;
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ee)) if ee.name().as_ref() == b"visible" => break,
            Ok(Event::Eof) => break,
            Err(e) => anyhow::bail!("XML inválido: {e}"),
            _ => {}
        }
        buf.clear();
    }
    if !direct_and.is_empty() {
        vis.blocks.push(DepBlock {
            op: DepOp::And,
            flag_deps: direct_and,
        });
    }
    Ok(vis)
}

/// Elige el nombre sugerido: Info.xml > moduleName sano > filename.
/// "Sano" = no vacío y sin solape sospechoso con títulos de pasos/grupos
/// (algunos autores ponen el título del paso, p.ej. "Select plugin type").
/// Solape = 2+ palabras significativas (≥3 letras) en común.
pub fn suggest_display_name(
    module_name: &str,
    step_names: &[String],
    info_name: Option<&str>,
    fallback: &str,
) -> String {
    if let Some(n) = info_name.map(str::trim).filter(|n| !n.is_empty()) {
        return n.to_string();
    }
    fn tokens(s: &str) -> Vec<String> {
        s.to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| w.len() >= 3)
            .map(|w| w.to_string())
            .collect()
    }
    let mtok = tokens(module_name);
    let smells = module_name.trim().is_empty()
        || step_names.iter().any(|s| {
            let stok = tokens(s);
            mtok.iter().filter(|w| stok.contains(w)).count() >= 2
        });
    if smells {
        fallback.to_string()
    } else {
        module_name.trim().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggest_prefers_info_and_rejects_step_titles() {
        let steps = vec!["Select a plugin type".to_string()];
        // Caso Unread Books: moduleName basura + info.xml bueno.
        assert_eq!(
            suggest_display_name(
                "Select plugin type",
                &steps,
                Some("Unread Books Glow SSE with MCM"),
                "Unread Books Glow SSE FOMOD"
            ),
            "Unread Books Glow SSE with MCM"
        );
        // Sin info: moduleName basura -> fallback filename.
        assert_eq!(
            suggest_display_name("Select plugin type", &steps, None, "Unread Books Glow SSE FOMOD"),
            "Unread Books Glow SSE FOMOD"
        );
        // moduleName sano -> se usa.
        assert_eq!(
            suggest_display_name("Cool Sword", &steps, None, "coolsword-file"),
            "Cool Sword"
        );
        // Vacío -> fallback.
        assert_eq!(suggest_display_name("  ", &steps, None, "Fallback"), "Fallback");
    }
}

/// Metadatos de `fomod/Info.xml` (nombre bueno, versión, autor).
#[derive(Debug, Clone, Default)]
pub struct InfoMeta {
    pub name: Option<String>,
    pub version: Option<String>,
    pub author: Option<String>,
}

/// Lee `info.xml` (casing libre) junto al ModuleConfig. Nunca falla:
/// devuelve lo que encuentre.
pub fn read_info_meta(fomod_dir: &Path) -> Option<InfoMeta> {
    let path = fs::read_dir(fomod_dir).ok()?.filter_map(|e| e.ok()).map(|e| e.path()).find(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.eq_ignore_ascii_case("info.xml"))
            .unwrap_or(false)
    })?;
    let xml = read_xml_text(&path).ok()?;
    let mut reader = Reader::from_str(&xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut meta = InfoMeta::default();
    let mut found_any = false;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = e.name().as_ref().to_ascii_lowercase();
                if tag == b"name" || tag == b"version" || tag == b"author" {
                    let mut t = String::new();
                    let tag_owned = tag.clone();
                    if read_text_into(&mut reader, &mut buf, &tag_owned, &mut t).is_ok() {
                        let t = t.trim().to_string();
                        if !t.is_empty() {
                            found_any = true;
                            match tag_owned.as_slice() {
                                b"name" => meta.name = Some(t),
                                b"version" => meta.version = Some(t),
                                _ => meta.author = Some(t),
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    found_any.then_some(meta)
}

pub fn parse_module_config(path: &Path) -> Result<FomodData> {
    let xml = read_xml_text(path)?;
    let mut reader = Reader::from_str(&xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();

    let mut data = FomodData {
        name: "Mod FOMOD".into(),
        image: None,
        required: Vec::new(),
        steps: Vec::new(),
        conditionals: Vec::new(),
    };
    // Pila de grupos en curso para associar plugins.
    let mut cur_step: Option<FomodStep> = None;
    let mut cur_group: Option<FomodGroup> = None;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(e)) => match e.name().as_ref() {
                // Elementos sin hijos: solo importan sus atributos.
                b"moduleImage" => {
                    if let Some(p) = attr(&e, &reader, b"path") {
                        data.image = Some(win_path(&p));
                    }
                }
                b"group" => {
                    if let Some(g) = cur_group.take() {
                        if let Some(s) = cur_step.as_mut() {
                            s.groups.push(g);
                        }
                    }
                    cur_group = Some(FomodGroup {
                        name: attr(&e, &reader, b"name").unwrap_or_else(|| "Opciones".into()),
                        kind: GroupKind::parse(
                            &attr(&e, &reader, b"type").unwrap_or_default(),
                        ),
                        visible: None,
                        options: Vec::new(),
                    });
                    // Grupo vacío: se cierra solo (sin End).
                    if let Some(g) = cur_group.take() {
                        if let Some(s) = cur_step.as_mut() {
                            s.groups.push(g);
                        }
                    }
                }
                b"installStep" => {
                    if let Some(s) = cur_step.take() {
                        data.steps.push(s);
                    }
                    cur_step = Some(FomodStep {
                        name: attr(&e, &reader, b"name").unwrap_or_else(|| "Paso".into()),
                        visible: None,
                        groups: Vec::new(),
                    });
                    if let Some(s) = cur_step.take() {
                        data.steps.push(s);
                    }
                }
                b"plugin" => {
                    let opt = FomodOption {
                        name: attr(&e, &reader, b"name").unwrap_or_else(|| "Opción".into()),
                        description: String::new(),
                        image: None,
                        required_type: false,
                        visible: None,
                        flags: Vec::new(),
                        files: Vec::new(),
                    };
                    if let Some(g) = cur_group.as_mut() {
                        g.options.push(opt);
                    }
                }
                b"pattern" => {
                    // Patrón vacío: nada que evaluar.
                    data.conditionals.push(ConditionalPattern {
                        op: DepOp::And,
                        flag_deps: Vec::new(),
                        has_unsupported: false,
                        files: Vec::new(),
                    });
                }
                _ => {}
            },
            Ok(Event::Start(e)) => {
                match e.name().as_ref() {
                    b"moduleName" => {
                        let mut n = String::new();
                        read_text_into(&mut reader, &mut buf, b"moduleName", &mut n)?;
                        if !n.trim().is_empty() {
                            data.name = n.trim().to_string();
                        }
                    }
                    b"moduleImage" => {
                        if let Some(p) = attr(&e, &reader, b"path") {
                            data.image = Some(win_path(&p));
                        }
                    }
                    b"requiredInstallFiles" => {
                        parse_files(&mut reader, &mut buf, &mut data.required, b"requiredInstallFiles")?;
                    }
                    b"installStep" => {
                        if let Some(s) = cur_step.take() {
                            data.steps.push(s);
                        }
                        cur_step = Some(FomodStep {
                            name: attr(&e, &reader, b"name").unwrap_or_else(|| "Paso".into()),
                            visible: None,
                            groups: Vec::new(),
                        });
                    }
                    b"group" => {
                        if let Some(g) = cur_group.take() {
                            if let Some(s) = cur_step.as_mut() {
                                s.groups.push(g);
                            }
                        }
                        cur_group = Some(FomodGroup {
                            name: attr(&e, &reader, b"name").unwrap_or_else(|| "Opciones".into()),
                            kind: GroupKind::parse(
                                &attr(&e, &reader, b"type").unwrap_or_default(),
                            ),
                            visible: None,
                            options: Vec::new(),
                        });
                    }
                    b"plugin" => {
                        // Buffer propio: `e` pide prestado `buf` y no puede
                        // convivir con otra lectura sobre el mismo buffer.
                        let mut inner = Vec::new();
                        let name = attr(&e, &reader, b"name").unwrap_or_else(|| "Opción".into());
                        let mut opt = FomodOption {
                            name,
                            description: String::new(),
                            image: None,
                            required_type: false,
                            visible: None,
                            flags: Vec::new(),
                            files: Vec::new(),
                        };
                        parse_plugin_body(&mut reader, &mut inner, &mut opt)?;
                        if let Some(g) = cur_group.as_mut() {
                            g.options.push(opt);
                        }
                    }
                    b"pattern" => {
                        let mut inner = Vec::new();
                        let pat = parse_pattern_body(&mut reader, &mut inner)?;
                        data.conditionals.push(pat);
                    }
                    b"visible" => {
                        // <visible> hijo de grupo (si hay uno abierto) o del paso.
                        let mut inner = Vec::new();
                        let vis = parse_visible(&mut reader, &mut inner)?;
                        if let Some(g) = cur_group.as_mut() {
                            g.visible = Some(vis);
                        } else if let Some(s) = cur_step.as_mut() {
                            s.visible = Some(vis);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) => match e.name().as_ref() {                b"group" => {
                    if let Some(g) = cur_group.take() {
                        if let Some(s) = cur_step.as_mut() {
                            s.groups.push(g);
                        }
                    }
                }
                b"installStep" => {
                    if let Some(s) = cur_step.take() {
                        data.steps.push(s);
                    }
                }
                b"config" => break,
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => anyhow::bail!("XML inválido en {}: {e}", path.display()),
            _ => {}
        }
        buf.clear();
    }
    if let Some(g) = cur_group.take() {
        if let Some(s) = cur_step.as_mut() {
            s.groups.push(g);
        }
    }
    if let Some(s) = cur_step.take() {
        data.steps.push(s);
    }
    Ok(data)
}

// ---------- Evaluación e instalación ----------

/// Flags activados por las opciones elegidas.
pub fn collect_flags(data: &FomodData, selections: &HashMap<usize, Vec<usize>>) -> HashMap<String, String> {
    let mut flags = HashMap::new();
    let mut gid = 0usize;
    for step in &data.steps {
        for group in &step.groups {
            let chosen = selections.get(&gid);
            for (oi, opt) in group.options.iter().enumerate() {
                if chosen.map(|v| v.contains(&oi)).unwrap_or(false) {
                    for (k, v) in &opt.flags {
                        flags.insert(k.clone(), v.clone());
                    }
                }
            }
            gid += 1;
        }
    }
    flags
}

/// GIDs globales de todos los grupos en orden (para validar selecciones).
#[allow(dead_code)]
fn group_count(data: &FomodData) -> usize {
    data.steps.iter().map(|s| s.groups.len()).sum()
}

fn pattern_matches(pat: &ConditionalPattern, flags: &HashMap<String, String>) -> bool {
    if pat.has_unsupported {
        return false;
    }
    let hits: Vec<bool> = pat
        .flag_deps
        .iter()
        .map(|(f, v)| flags.get(f).map(|x| x == v).unwrap_or(false))
        .collect();
    match pat.op {
        DepOp::And => hits.iter().all(|&h| h),
        DepOp::Or => hits.iter().any(|&h| h),
    }
}

/// Quita un prefijo `Data/` del destino (nuestro mod dir YA es Data).
fn strip_data_prefix(dst: &str) -> String {
    let d = dst.trim_start_matches('/').to_string();
    let mut parts = d.splitn(2, '/');
    match (parts.next(), parts.next()) {
        (Some(first), Some(rest)) if first.eq_ignore_ascii_case("data") => rest.to_string(),
        _ => d,
    }
}

pub struct FomodInstallSummary {
    pub files_copied: u64,
    pub plugins: Vec<String>,
    pub skipped_unsupported_conditionals: usize,
    pub skipped_missing_sources: usize,
    pub pruned_hidden: usize,
}

/// Instala required + selecciones + condicionales que apliquen, en orden de
/// prioridad (los últimos sobrescriben), y finaliza como mod normal.
#[allow(clippy::too_many_arguments)]
pub fn install_with_selections(
    storage: &Storage,
    game_id: &str,
    mod_id: &str,
    name: &str,
    version: &str,
    staging_id: &str,
    selections: &HashMap<usize, Vec<usize>>,
) -> Result<(ModMetadata, FomodInstallSummary)> {
    anyhow::ensure!(
        Storage::valid_mod_id(mod_id),
        "id de mod inválido: {mod_id}"
    );
    let staging = Storage::resolve_staging(staging_id)?;
    let loc = find_fomod(&staging)
        .with_context(|| "staging sin ModuleConfig.xml (¿ya procesado?)")?;
    let cfg_path = module_config_path(&loc).context("ModuleConfig.xml no encontrado")?;
    let data = parse_module_config(&cfg_path)?;

    // Visibilidad: poda selecciones ocultas (pasos que no tocan).
    let vis = evaluate_visibility(&data, selections);
    let kept = &vis.kept;

    // Validar selecciones conservadas contra grupos VISIBLES.
    {
        let mut gid = 0usize;
        for (si, step) in data.steps.iter().enumerate() {
            for group in &step.groups {
                let visible = vis.step_visible[si] && vis.group_visible[gid];
                let chosen = kept.get(&gid).cloned().unwrap_or_default();
                if visible {
                    for oi in &chosen {
                        anyhow::ensure!(
                            *oi < group.options.len(),
                            "opción {oi} fuera de rango en grupo {gid}"
                        );
                    }
                    match group.kind {
                        GroupKind::ExactlyOne => anyhow::ensure!(
                            chosen.len() == 1,
                            "el grupo '{}' exige exactamente una opción",
                            group.name
                        ),
                        GroupKind::AtMostOne => anyhow::ensure!(
                            chosen.len() <= 1,
                            "el grupo '{}' admite como mucho una opción",
                            group.name
                        ),
                        GroupKind::Any => {}
                    }
                }
                gid += 1;
            }
        }
    }

    let dest = storage.mod_dir(game_id, mod_id);
    if dest.exists() {
        fs::remove_dir_all(&dest)?;
    }
    fs::create_dir_all(&dest)?;

    // Operaciones: required (primero) + elegidas visibles + condicionales.
    let mut ops: Vec<(i32, usize, &FileOp)> = Vec::new();
    let mut seq = 0usize;
    for f in &data.required {
        ops.push((i32::MIN, seq, f));
        seq += 1;
    }
    let mut gid = 0usize;
    for (si, step) in data.steps.iter().enumerate() {
        for group in &step.groups {
            if vis.step_visible[si] && vis.group_visible[gid] {
                if let Some(chosen) = kept.get(&gid) {
                    for oi in chosen {
                        if let Some(opt) = group.options.get(*oi) {
                            for f in &opt.files {
                                ops.push((f.priority, seq, f));
                                seq += 1;
                            }
                        }
                    }
                }
            }
            gid += 1;
        }
    }
    let flags = collect_flags(&data, kept);
    let mut skipped_unsupported = 0usize;
    for pat in &data.conditionals {
        if pat.has_unsupported {
            skipped_unsupported += 1;
            continue;
        }
        if pattern_matches(pat, &flags) {
            for f in &pat.files {
                ops.push((f.priority, seq, f));
                seq += 1;
            }
        }
    }
    ops.sort_by_key(|(p, s, _)| (*p, *s));

    let mut files_copied = 0u64;
    let mut skipped_missing = 0usize;
    for (_, _, op) in ops {
        let src = loc.base_dir.join(&op.src);
        if !src.exists() {
            skipped_missing += 1;
            continue;
        }
        let rel = strip_data_prefix(&op.dst);
        if src.is_dir() {
            let target = if rel.is_empty() {
                dest.clone()
            } else {
                dest.join(&rel)
            };
            fs::create_dir_all(&target)?;
            ingest::copy_contents(&src, &target)?;
        } else {
            let target = if rel.is_empty() || rel.ends_with('/') {
                let fname = src
                    .file_name()
                    .with_context(|| format!("nombre de {}", src.display()))?;
                dest.join(&rel).join(fname)
            } else {
                dest.join(&rel)
            };
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&src, &target)?;
        }
        files_copied += 1;
    }
    // Nota: files_copied cuenta operaciones (carpetas como 1).

    let author = read_info_meta(&loc.fomod_dir).and_then(|m| m.author);
    crate::ingest::finalize_installed_mod(&dest, mod_id, name, version, author)?;

    // Plugins resultantes (ya en minúsculas tras normalizar).
    let mut plugins = Vec::new();
    for entry in WalkDir::new(&dest).into_iter().filter_map(|e| e.ok()) {
        if entry.file_type().is_file() {
            if let Some(ext) = entry.path().extension().and_then(|x| x.to_str()) {
                if ["esp", "esm", "esl"].contains(&ext) {
                    plugins.push(entry.file_name().to_string_lossy().into_owned());
                }
            }
        }
    }
    plugins.sort();

    let _ = fs::remove_dir_all(&staging);
    let meta = ModMetadata::load(&dest)?;
    tracing::info!(
        "fomod install [{mod_id}]: {files_copied} ops, {} plugins, podadas={}",
        plugins.len(),
        vis.pruned_options
    );
    Ok((
        meta,
        FomodInstallSummary {
            files_copied,
            plugins,
            skipped_unsupported_conditionals: skipped_unsupported,
            skipped_missing_sources: skipped_missing,
            pruned_hidden: vis.pruned_options,
        },
    ))
}

// ---------- DTOs para el wizard (sin listas de archivos) ----------

#[derive(Debug, Clone, serde::Serialize)]
pub struct FomodWizardDto {
    pub name: String,
    pub image: Option<String>,
    pub steps: Vec<FomodStepDto>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct FomodStepDto {
    pub name: String,
    pub visible: Option<VisibleDto>,
    pub groups: Vec<FomodGroupDto>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct FomodGroupDto {
    pub name: String,
    pub kind: String,
    pub visible: Option<VisibleDto>,
    pub options: Vec<FomodOptionDto>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct FomodOptionDto {
    pub name: String,
    pub description: String,
    pub image: Option<String>,
    pub required: bool,
    pub visible: Option<VisibleDto>,
    /// Flags que activa al elegirse [[nombre, valor]].
    pub flags: Vec<(String, String)>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct VisibleDto {
    /// Bloques OR; cada bloque AND/OR según su `op`.
    pub blocks: Vec<DepBlockDto>,
    pub unsupported: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DepBlockDto {
    pub op: String,
    pub flags: Vec<(String, String)>,
}

fn visible_dto(v: &Option<VisibleCond>) -> Option<VisibleDto> {
    v.as_ref().map(|c| VisibleDto {
        blocks: c
            .blocks
            .iter()
            .map(|b| DepBlockDto {
                op: match b.op {
                    DepOp::And => "and".to_string(),
                    DepOp::Or => "or".to_string(),
                },
                flags: b
                    .flag_deps
                    .iter()
                    .map(|(f, val)| (f.clone(), val.clone()))
                    .collect(),
            })
            .collect(),
        unsupported: c.has_unsupported,
    })
}

pub fn wizard_dto(data: &FomodData) -> FomodWizardDto {
    FomodWizardDto {
        name: data.name.clone(),
        image: data.image.clone(),
        steps: data
            .steps
            .iter()
            .map(|s| FomodStepDto {
                name: s.name.clone(),
                visible: visible_dto(&s.visible),
                groups: s
                    .groups
                    .iter()
                    .map(|g| FomodGroupDto {
                        name: g.name.clone(),
                        kind: g.kind.as_str().to_string(),
                        visible: visible_dto(&g.visible),
                        options: g
                            .options
                            .iter()
                            .map(|o| FomodOptionDto {
                                name: o.name.clone(),
                                description: o.description.clone(),
                                image: o.image.clone(),
                                required: o.required_type,
                                visible: visible_dto(&o.visible),
                                flags: o.flags.clone(),
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

// ---------- Imágenes (base64, con guardias) ----------

const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp"];
const IMAGE_MAX_BYTES: u64 = 8 * 1024 * 1024;

fn base64_encode(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut n: u32 = 0;
        for (i, &b) in chunk.iter().enumerate() {
            n |= (b as u32) << (16 - 8 * i);
        }
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            T[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Devuelve una imagen del staging como data-URI. `rel` como viene en el XML
/// (puede usar `\` y prefijo `FOMod/`): se resuelve contra la base del módulo
/// y se exige que no escape del staging.
pub fn fomod_image(staging_id: &str, rel: &str) -> Result<String> {
    let staging = Storage::resolve_staging(staging_id)?;
    let staging_canon = staging
        .canonicalize()
        .with_context(|| "canonicalizar staging")?;
    // Las rutas del XML son relativas a la base del módulo, no al staging.
    let base = find_fomod(&staging)
        .map(|l| l.base_dir)
        .unwrap_or(staging.clone());
    let cand = base.join(win_path(rel));
    let canon = cand
        .canonicalize()
        .with_context(|| format!("imagen no encontrada: {rel}"))?;
    anyhow::ensure!(
        canon.starts_with(&staging_canon),
        "imagen fuera del staging: {rel}"
    );
    let ext = canon
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    anyhow::ensure!(
        IMAGE_EXTS.contains(&ext.as_str()),
        "extensión de imagen no soportada: {ext}"
    );
    let meta = fs::metadata(&canon)?;
    anyhow::ensure!(meta.len() <= IMAGE_MAX_BYTES, "imagen demasiado grande");
    let bytes = fs::read(&canon)?;
    let mime = match ext.as_str() {
        "png" => "image/png",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        _ => "image/jpeg",
    };
    Ok(format!("data:{mime};base64,{}", base64_encode(&bytes)))
}
