//! Prueba real de overlay con rutas CON espacios y shadowing entre capas,
//! usando archivos sintéticos. Se salta si no está `fuse-overlayfs`.
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use northforge::overlay::OverlayConfig;

#[test]
fn overlay_spaced_paths_and_shadowing() -> anyhow::Result<()> {
    let has_fuse = Command::new("sh")
        .arg("-c")
        .arg("command -v fuse-overlayfs >/dev/null 2>&1")
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !has_fuse {
        eprintln!("SKIP: no hay fuse-overlayfs en PATH");
        return Ok(());
    }

    let root = PathBuf::from("/tmp/nf real");
    if root.exists() {
        fs::remove_dir_all(&root)?;
    }
    // Base con dos archivos pequeños; el mod sobrescribe uno y añade otro.
    let base = root.join("base game");
    fs::create_dir_all(&base)?;
    fs::write(base.join("ccBGSSSE037-Curios.esl"), "BASE\n")?;
    fs::write(base.join("ccQDRSSE001-SurvivalMode.esl"), "BASE\n")?;

    let moddir = root.join("my mod");
    fs::create_dir_all(&moddir)?;
    fs::write(moddir.join("ccBGSSSE037-Curios.esl"), "MODIFICADO POR MOD\n")?;
    fs::write(moddir.join("testmod.esp"), "fake\n")?;

    let upper = root.join("overwrite");
    let work = root.join("work");
    let mnt = root.join("mnt data");
    for d in [&upper, &work, &mnt] {
        fs::create_dir_all(d)?;
    }

    let mount = OverlayConfig::new(
        vec![moddir.clone(), base.clone()],
        upper,
        work,
        mnt.clone(),
    )
    .mount()?;
    std::thread::sleep(std::time::Duration::from_millis(500));

    // El mod gana sobre el archivo base…
    let esl = fs::read_to_string(mnt.join("ccBGSSSE037-Curios.esl"))?;
    assert!(esl.contains("MODIFICADO"), "precedencia rota: {esl:?}");
    // …el archivo solo de la base sigue visible…
    let base_esl = fs::read_to_string(mnt.join("ccQDRSSE001-SurvivalMode.esl"))?;
    assert!(base_esl.contains("BASE"));
    // …el archivo nuevo del mod es visible…
    assert!(mnt.join("testmod.esp").is_file());
    // …y se puede escribir (cae en upperdir).
    fs::write(mnt.join("runtime.txt"), "x\n")?;
    assert!(root.join("overwrite/runtime.txt").is_file());

    mount.unmount()?;
    assert!(
        !northforge::overlay::is_mounted(&mnt),
        "quedó montado tras unmount"
    );
    fs::remove_dir_all(&root)?;
    Ok(())
}
