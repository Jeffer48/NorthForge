//! E2E de lanzamiento SKSE con install y prefix falsos en /tmp, pero
//! detectando los Proton REALES del sistema. Si no hay Proton, se omite.
use std::fs;
use std::path::PathBuf;

use northforge::games::BethesdaGame;
use northforge::launch;

#[test]
fn skse_dry_run_with_fake_install() -> anyhow::Result<()> {
    if launch::available_protons().is_empty() {
        eprintln!("SKIP: sin Proton en este sistema");
        return Ok(());
    }

    let root = PathBuf::from("/tmp/nf_skse");
    if root.exists() {
        fs::remove_dir_all(&root)?;
    }
    let install = root.join("game");
    let prefix = root.join("compatdata/489830/pfx");
    fs::create_dir_all(&install)?;
    fs::create_dir_all(&prefix)?;
    // Loader falso: basta que exista como archivo.
    fs::write(install.join("skse64_loader.exe"), "fake")?;

    let game = BethesdaGame::skyrim_se();
    let ctx = launch::resolve_skse_launch(&install, &prefix, &game)?;
    assert!(ctx.proton_bin.is_file(), "binario proton inexistente");
    assert!(ctx.loader.is_file());
    assert!(ctx.compatdata_dir.ends_with("489830"));

    // dry_run: construye e imprime sin ejecutar.
    launch::launch_skse(&ctx, true)?;

    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn skse_missing_loader_warns() {
    let root = PathBuf::from("/tmp/nf_skse_noloader");
    let _ = fs::create_dir_all(&root);
    let game = BethesdaGame::skyrim_se();
    let err = launch::resolve_skse_launch(&root, &root, &game).unwrap_err();
    assert!(
        format!("{err:#}").contains("SKSE no instalado"),
        "se esperaba aviso de falta de SKSE, fue: {err:#}"
    );
    let _ = fs::remove_dir_all(&root);
}
