//! Flujo FOMOD: parser + instalación selectiva con fixture sintético,
//! más parse del ModuleConfig.xml real de CBBE si existe en /tmp.
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use northforge::fomod;
use northforge::storage::Storage;

/// Fixtures opcionales de archives reales: ruta indicada en
/// `NORTHFORGE_TEST_MODS`. Si no está definida, los tests se omiten.
fn test_mods_dir() -> Option<PathBuf> {
    std::env::var_os("NORTHFORGE_TEST_MODS").map(PathBuf::from)
}

const MINI_XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<config>
  <moduleName>Mini Mod</moduleName>
  <moduleImage path="FOMod/mod.png"/>
  <requiredInstallFiles>
    <folder source="Req" destination=""/>
  </requiredInstallFiles>
  <installSteps>
    <installStep name="Cuerpo">
      <optionalFileGroups>
        <group name="Variante" type="SelectExactlyOne">
          <plugins>
            <plugin name="A">
              <description><![CDATA[Opción A]]></description>
              <image path="FOMod/a.png"/>
              <conditionFlags><flag name="fA">On</flag></conditionFlags>
              <files><folder source="OptA" destination=""/></files>
              <typeDescriptor><type name="Optional"/></typeDescriptor>
            </plugin>
            <plugin name="B">
              <description>Opción B</description>
              <files><folder source="OptB" destination=""/></files>
              <typeDescriptor><type name="Optional"/></typeDescriptor>
            </plugin>
          </plugins>
        </group>
        <group name="Extras" type="SelectAny">
          <plugins>
            <plugin name="C">
              <description>Opción C</description>
              <files><file source="OptC/c.txt" destination="docs/"/></files>
              <typeDescriptor><type name="Optional"/></typeDescriptor>
            </plugin>
          </plugins>
        </group>
      </optionalFileGroups>
    </installStep>
  </installSteps>
  <conditionalFileInstalls>
    <patterns>
      <pattern>
        <dependencies operator="And">
          <flagDependency flag="fA" value="On"/>
        </dependencies>
        <files><folder source="Cond" destination=""/></files>
      </pattern>
      <pattern>
        <dependencies>
          <flagDependency flag="nope" value="On"/>
        </dependencies>
        <files><folder source="Never" destination=""/></files>
      </pattern>
    </patterns>
  </conditionalFileInstalls>
</config>
"#;

fn mini_staging(tag: &str) -> PathBuf {
    let root = PathBuf::from(format!("/tmp/nf_fomod_test_stage_{tag}"));
    if root.exists() {
        fs::remove_dir_all(&root).unwrap();
    }
    fs::create_dir_all(root.join("FOMod")).unwrap();
    fs::write(root.join("FOMod/ModuleConfig.xml"), MINI_XML).unwrap();
    fs::create_dir_all(root.join("Req")).unwrap();
    fs::write(root.join("Req/base.txt"), "req").unwrap();
    fs::create_dir_all(root.join("OptA")).unwrap();
    fs::write(root.join("OptA/a.ESP"), "a").unwrap();
    fs::create_dir_all(root.join("OptB")).unwrap();
    fs::write(root.join("OptB/b.esp"), "b").unwrap();
    fs::create_dir_all(root.join("OptC")).unwrap();
    fs::write(root.join("OptC/c.txt"), "c").unwrap();
    fs::create_dir_all(root.join("Cond")).unwrap();
    fs::write(root.join("Cond/d.esm"), "d").unwrap();
    fs::create_dir_all(root.join("Never")).unwrap();
    fs::write(root.join("Never/z.esp"), "z").unwrap();
    root
}

fn test_storage(tag: &str) -> Storage {
    let root = PathBuf::from(format!("/tmp/nf_fomod_test_root_{tag}"));
    if root.exists() {
        fs::remove_dir_all(&root).unwrap();
    }
    Storage::with_root(root)
}

/// Mueve un staging ya creado al layout de stagings con un id fijo.
fn stage_as(id: &str, src: &PathBuf) -> String {
    let parent = Storage::staging_parent().unwrap();
    fs::create_dir_all(&parent).unwrap();
    let dst = parent.join(id);
    if dst.exists() {
        fs::remove_dir_all(&dst).unwrap();
    }
    fs::create_dir_all(&dst).unwrap();
    // Copia recursiva simple.
    fn cp(s: &PathBuf, d: &PathBuf) {
        for e in fs::read_dir(s).unwrap() {
            let e = e.unwrap();
            let t = d.join(e.file_name());
            if e.file_type().unwrap().is_dir() {
                fs::create_dir_all(&t).unwrap();
                cp(&e.path(), &t);
            } else {
                fs::copy(e.path(), &t).unwrap();
            }
        }
    }
    cp(src, &dst);
    id.to_string()
}

#[test]
fn fomod_detect_parse_install_selective() {
    let stage = mini_staging("sel");
    let loc = fomod::find_fomod(&stage).expect("debe detectar FOMod");
    assert!(loc.base_dir == stage);

    let cfg = stage.join("FOMod/ModuleConfig.xml");
    let data = fomod::parse_module_config(&cfg).unwrap();
    assert_eq!(data.name, "Mini Mod");
    assert_eq!(data.steps.len(), 1);
    assert_eq!(data.steps[0].groups.len(), 2);
    assert_eq!(data.steps[0].groups[0].options.len(), 2);
    assert!(matches!(
        data.steps[0].groups[0].kind,
        fomod::GroupKind::ExactlyOne
    ));
    // CDATA + entities.
    assert_eq!(data.steps[0].groups[0].options[0].description, "Opción A");
    assert_eq!(
        data.steps[0].groups[0].options[0].flags,
        vec![("fA".to_string(), "On".to_string())]
    );
    assert_eq!(data.required.len(), 1);
    assert_eq!(data.conditionals.len(), 2);

    // Instalación: A + C (gid 0 -> [0], gid 1 -> [0]).
    let storage = test_storage("sel");
    let id = stage_as("fomod-sel-test", &stage);
    let mut sel = HashMap::new();
    sel.insert(0usize, vec![0usize]);
    sel.insert(1usize, vec![0usize]);
    let (meta, summary) =
        fomod::install_with_selections(&storage, "skyrim_se", "mini", "Mini", "1.0", &id, &sel)
            .unwrap();
    assert_eq!(meta.id, "mini");
    let dest = storage.mod_dir("skyrim_se", "mini");
    assert!(dest.join("base.txt").is_file(), "requerido");
    assert!(dest.join("a.esp").is_file(), "elegido (lowercase de a.ESP)");
    assert!(!dest.join("b.esp").exists(), "no elegido no debe caer");
    assert!(dest.join("docs/c.txt").is_file(), "file->carpeta");
    assert!(dest.join("d.esm").is_file(), "condicional por flag");
    assert!(!dest.join("z.esp").exists(), "condicional falso no cae");
    assert!(dest.join("mod.json").is_file());
    assert!(summary.plugins.contains(&"a.esp".to_string()));
    assert!(summary.plugins.contains(&"d.esm".to_string()));
    assert_eq!(summary.skipped_unsupported_conditionals, 0);

    fs::remove_dir_all("/tmp/nf_fomod_test_stage_sel").unwrap();
    fs::remove_dir_all("/tmp/nf_fomod_test_root_sel").unwrap();
}

#[test]
fn fomod_validation_rejects_bad_selections() {
    let stage = mini_staging("val");
    let storage = test_storage("val");
    let id = stage_as("fomod-val-test", &stage);

    // ExactlyOne con 0 y con 2.
    let mut sel = HashMap::new();
    sel.insert(0usize, vec![]);
    assert!(fomod::install_with_selections(
        &storage, "skyrim_se", "mini2", "Mini", "1.0", &id, &sel
    )
    .is_err());
    sel.insert(0usize, vec![0, 1]);
    assert!(fomod::install_with_selections(
        &storage, "skyrim_se", "mini2", "Mini", "1.0", &id, &sel
    )
    .is_err());
    // Índice fuera de rango.
    let mut sel2 = HashMap::new();
    sel2.insert(0usize, vec![9]);
    assert!(fomod::install_with_selections(
        &storage, "skyrim_se", "mini2", "Mini", "1.0", &id, &sel2
    )
    .is_err());

    let _ = fs::remove_dir_all("/tmp/nf_fomod_test_stage_val");
    let _ = fs::remove_dir_all("/tmp/nf_fomod_test_root_val");
    let _ = fs::remove_dir_all(Storage::staging_parent().unwrap().join("fomod-val-test"));
}
#[test]
fn fomod_parse_real_xml_if_present() {
    // /tmp/ModuleConfig.xml lo deja el usuario al extraer a mano cualquier
    // FOMOD (ha sido CBBE o MCM en distintas sesiones): sirve para probar
    // robustez de encoding y parseo con archivos reales.
    let p = PathBuf::from("/tmp/ModuleConfig.xml");
    if !p.is_file() {
        eprintln!("SKIP: sin ModuleConfig.xml real en /tmp");
        return;
    }
    let data = fomod::parse_module_config(&p).unwrap();
    assert!(!data.steps.is_empty(), "debe tener pasos");
    if data.name.to_ascii_lowercase().contains("cbbe") {
        assert_eq!(data.steps.len(), 3);
        let groups: usize = data.steps.iter().map(|s| s.groups.len()).sum();
        assert_eq!(groups, 10);
        let opts: usize = data
            .steps
            .iter()
            .flat_map(|s| &s.groups)
            .map(|g| g.options.len())
            .sum();
        assert_eq!(opts, 25);
        assert!(!data.required.is_empty());
        assert!(!data.conditionals.is_empty());
    }
    // Al menos una opción con imagen y una con flags (ambos mods las tienen).
    assert!(data
        .steps
        .iter()
        .flat_map(|s| &s.groups)
        .flat_map(|g| &g.options)
        .any(|o| o.image.is_some()));
    assert!(data
        .steps
        .iter()
        .flat_map(|s| &s.groups)
        .flat_map(|g| &g.options)
        .any(|o| !o.flags.is_empty()));
}

/// E2E con Unread Books Glow real (FOMOD con moduleName basura + Info.xml
/// bueno + rutas con backslash). Se omite si el archivo no está.
#[test]
fn unread_books_suggest_and_install_if_present() {
    // Preferir una variante FOMOD; si solo hay "loose", no aplica.
    let Some(dir) = test_mods_dir() else {
        eprintln!("SKIP: define NORTHFORGE_TEST_MODS");
        return;
    };
    let mut archive: Option<PathBuf> = None;
    let mut loose: Option<PathBuf> = None;
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.filter_map(|e| e.ok()) {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            if n.contains("unread") && (n.ends_with(".7z") || n.ends_with(".zip")) {
                if n.contains("fomod") {
                    archive = Some(e.path());
                    break;
                }
                loose = Some(e.path());
            }
        }
    }
    let Some(archive) = archive.or(loose) else {
        eprintln!("SKIP: sin Unread Books en NORTHFORGE_TEST_MODS");
        return;
    };

    let stage = PathBuf::from("/tmp/nf_ubg_repro");
    if stage.exists() {
        fs::remove_dir_all(&stage).unwrap();
    }
    fs::create_dir_all(&stage).unwrap();
    northforge::ingest::decompress(&archive, &stage).unwrap();

    let Some(loc) = fomod::find_fomod(&stage) else {
        eprintln!("SKIP: el archivo Unread Books no trae FOMOD (versión loose)");
        let _ = fs::remove_dir_all(&stage);
        return;
    };
    let cfg = loc
        .fomod_dir
        .join(
            fs::read_dir(&loc.fomod_dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .find(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.eq_ignore_ascii_case("moduleconfig.xml"))
                        .unwrap_or(false)
                })
                .map(|p| p.file_name().unwrap().to_owned())
                .unwrap(),
        );
    let data = fomod::parse_module_config(&cfg).unwrap();
    let info = fomod::read_info_meta(&loc.fomod_dir).expect("debe leer Info.xml");

    // Sugerencia: Info.xml manda sobre el moduleName basura.
    let mut step_names = vec![];
    for s in &data.steps {
        step_names.push(s.name.clone());
        for g in &s.groups {
            step_names.push(g.name.clone());
        }
    }
    let name = fomod::suggest_display_name(
        &data.name,
        &step_names,
        info.name.as_deref(),
        "Unread Books Glow SSE FOMOD",
    );
    assert_eq!(name, "Unread Books Glow SSE with MCM");
    assert_eq!(info.version.as_deref(), Some("2.21"));

    // Instalación eligiendo ESP (gid 0 -> [0]).
    let storage = Storage::with_root(PathBuf::from("/tmp/nf_ubg_root"));
    if PathBuf::from("/tmp/nf_ubg_root").exists() {
        fs::remove_dir_all("/tmp/nf_ubg_root").unwrap();
    }
    // Mover staging al layout esperado por install_with_selections
    // (copia recursiva: /tmp es tmpfs y ~/.cache ext4, rename no cruza).
    let parent = Storage::staging_parent().unwrap();
    fs::create_dir_all(&parent).unwrap();
    let dst = parent.join("ubg-test");
    if dst.exists() {
        fs::remove_dir_all(&dst).unwrap();
    }
    fn cp_r(s: &PathBuf, d: &PathBuf) {
        fs::create_dir_all(d).unwrap();
        for e in fs::read_dir(s).unwrap() {
            let e = e.unwrap();
            let t = d.join(e.file_name());
            if e.file_type().unwrap().is_dir() {
                cp_r(&e.path(), &t);
            } else {
                fs::copy(e.path(), &t).unwrap();
            }
        }
    }
    cp_r(&stage, &dst);
    fs::remove_dir_all(&stage).unwrap();
    let mut sel = HashMap::new();
    sel.insert(0usize, vec![0usize]);
    let (meta, summary) =
        fomod::install_with_selections(&storage, "skyrim_se", "ubg", &name, "2.21", "ubg-test", &sel)
            .unwrap();
    assert_eq!(meta.name, "Unread Books Glow SSE with MCM");
    let dest = storage.mod_dir("skyrim_se", "ubg");
    assert!(dest.join("unreadbooksglow.esp").is_file(), "el ESP elegido");
    assert!(dest.join("unreadbooksglow.bsa").is_file(), "requerido");
    assert!(!dest.join("unreadbooksglow.esl").exists(), "no elegido");
    assert!(summary.plugins.contains(&"unreadbooksglow.esp".to_string()));

    fs::remove_dir_all("/tmp/nf_ubg_root").unwrap();
}
/// descompresión (filtro BCJ) -> detección -> parseo -> DTO wizard.
/// Se omite si el archivo no está.
#[test]
fn mcm_helper_pipeline_if_present() {
    let Some(dir) = test_mods_dir() else {
        eprintln!("SKIP: define NORTHFORGE_TEST_MODS");
        return;
    };
    let mut mcm: Option<PathBuf> = None;
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.filter_map(|e| e.ok()) {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            if n.contains("mcm") && (n.ends_with(".7z") || n.ends_with(".zip")) {
                mcm = Some(e.path());
                break;
            }
        }
    }
    let Some(archive) = mcm else {
        eprintln!("SKIP: sin MCM Helper en NORTHFORGE_TEST_MODS");
        return;
    };

    let stage = PathBuf::from("/tmp/nf_mcm_repro");
    if stage.exists() {
        fs::remove_dir_all(&stage).unwrap();
    }
    fs::create_dir_all(&stage).unwrap();
    // 1. Descompresión (aquí muere si sevenz-rust no soporta el filtro BCJ).
    northforge::ingest::decompress(&archive, &stage).unwrap();
    // 2. Detección FOMOD.
    let loc = fomod::find_fomod(&stage).expect("MCM debe detectar FOMOD");
    // 3. Parseo completo.
    let cfg = loc.fomod_dir.join(
        fs::read_dir(&loc.fomod_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.eq_ignore_ascii_case("moduleconfig.xml"))
                    .unwrap_or(false)
            })
            .map(|p| p.file_name().unwrap().to_owned())
            .unwrap(),
    );
    let data = fomod::parse_module_config(&cfg).unwrap();
    assert!(data.name.to_ascii_lowercase().contains("mcm"));
    assert!(!data.steps.is_empty(), "MCM debe tener pasos");
    let groups: usize = data.steps.iter().map(|s| s.groups.len()).sum();
    assert!(groups >= 3, "MCM debe tener sus 3 grupos");
    // 4. DTO del wizard serializable.
    let dto = fomod::wizard_dto(&data);
    let raw = serde_json::to_string(&dto).unwrap();
    assert!(raw.contains("Game Version"));

    fs::remove_dir_all(&stage).unwrap();
}

/// Visibilidad condicional: pasos ocultos se saltan, sus selecciones se
/// podan y no se validan. Fixture mínimo en memoria (sin FS).
#[test]
fn visibility_prunes_and_skips() {
    use northforge::fomod::*;
    let mkgroup = |name: &str, kind: GroupKind, opts: Vec<&str>| FomodGroup {
        name: name.into(),
        kind,
        visible: None,
        options: opts
            .into_iter()
            .map(|n| FomodOption {
                name: n.into(),
                description: String::new(),
                image: None,
                required_type: false,
                visible: None,
                flags: vec![],
                files: vec![],
            })
            .collect(),
    };
    let mut g0 = mkgroup("Modo", GroupKind::ExactlyOne, vec!["Todo", "Separado"]);
    g0.options[0].flags = vec![("ALL".into(), "On".into())];
    let step1 = FomodStep {
        name: "Detalle".into(),
        visible: Some(VisibleCond {
            blocks: vec![DepBlock {
                op: DepOp::And,
                flag_deps: vec![("ALL".into(), "On".into())],
            }],
            has_unsupported: false,
        }),
        groups: vec![mkgroup("Detalle", GroupKind::ExactlyOne, vec!["X", "Y"])],
    };
    let data = FomodData {
        name: "T".into(),
        image: None,
        required: vec![],
        steps: vec![
            FomodStep {
                name: "Modo".into(),
                visible: None,
                groups: vec![g0],
            },
            step1,
        ],
        conditionals: vec![],
    };

    // Eligiendo "Todo" (flag ALL): paso 1 visible, todo conservado.
    let mut sel = HashMap::new();
    sel.insert(0usize, vec![0usize]);
    sel.insert(1usize, vec![1usize]);
    let vis = evaluate_visibility(&data, &sel);
    assert_eq!(vis.step_visible, vec![true, true]);
    assert_eq!(vis.kept.get(&1), Some(&vec![1usize]));
    assert_eq!(vis.pruned_options, 0);

    // Eligiendo "Separado" (sin flags): paso 1 oculto y podado aunque traiga selección.
    let mut sel2 = HashMap::new();
    sel2.insert(0usize, vec![1usize]);
    sel2.insert(1usize, vec![0usize]);
    let vis2 = evaluate_visibility(&data, &sel2);
    assert_eq!(vis2.step_visible, vec![true, false]);
    assert!(!vis2.kept.contains_key(&1));
    assert_eq!(vis2.pruned_options, 1);
}

/// Bijin real: 11 pasos; con ALL se ven 0-4 y 10; con SI, 0, 5 y 10.
#[test]
fn bijin_visibility_if_present() {
    let p = PathBuf::from("/tmp/bijin_xml/ModuleConfig.xml");
    if !p.is_file() {
        eprintln!("SKIP: sin ModuleConfig.xml de Bijin en /tmp/bijin_xml");
        return;
    }
    let data = fomod::parse_module_config(&p).unwrap();
    assert_eq!(data.steps.len(), 11);

    // gid 0 = grupo "Options" del paso 0; descubre índices por nombre.
    let g0 = &data.steps[0].groups[0];
    let all_idx = g0.options.iter().position(|o| o.name == "All in one").unwrap();
    let si_idx = g0.options.iter().position(|o| o.name.contains("Separate")).unwrap();

    let mut sel_all = HashMap::new();
    sel_all.insert(0usize, vec![all_idx]);
    let vis = fomod::evaluate_visibility(&data, &sel_all);
    let expected_all = vec![true, true, true, true, true, false, false, false, false, false, true];
    assert_eq!(vis.step_visible, expected_all, "con ALL");

    let mut sel_si = HashMap::new();
    sel_si.insert(0usize, vec![si_idx]);
    let vis2 = fomod::evaluate_visibility(&data, &sel_si);
    let expected_si = vec![true, false, false, false, false, true, false, false, false, false, true];
    assert_eq!(vis2.step_visible, expected_si, "con SI");
}
