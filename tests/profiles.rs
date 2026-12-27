//! Perfiles: migración al layout por perfil + swap de INIs/saves.
use std::fs;
use std::path::PathBuf;

use northforge::games::BethesdaGame;
use northforge::inis;
use northforge::storage::Storage;

fn setup_old_layout() -> Storage {
    let root = PathBuf::from("/tmp/nf_prof_test");
    if root.exists() {
        fs::remove_dir_all(&root).unwrap();
    }
    let s = Storage::with_root(root);
    let g = "skyrim_se";
    // Layout ANTIGUO: default.json suelto + overwrite/work arriba.
    fs::create_dir_all(s.profiles_dir(g)).unwrap();
    fs::write(
        s.profiles_dir(g).join("default.json"),
        r#"{"name":"default","game_id":"skyrim_se","active_mods":["a"],"last_full_order":["a"]}"#,
    )
    .unwrap();
    fs::create_dir_all(s.game_dir(g).join("overwrite")).unwrap();
    fs::write(s.game_dir(g).join("overwrite/old.txt"), "x").unwrap();
    fs::create_dir_all(s.game_dir(g).join("work")).unwrap();
    s
}

#[test]
fn migrate_moves_json_and_top_dirs() {
    let s = setup_old_layout();
    let g = "skyrim_se";
    s.migrate_profile_dirs(g).unwrap();

    assert!(s.profile_path(g, "default").is_file(), "profile.json nuevo");
    assert!(!s.profiles_dir(g).join("default.json").exists(), "suelto fuera");
    assert!(
        s.profile_overwrite_dir(g, "default").join("old.txt").is_file(),
        "overwrite migrado con contenido"
    );
    assert!(s.profile_work_dir(g, "default").is_dir(), "work migrado");
    assert!(!s.game_dir(g).join("overwrite").exists());
    assert!(!s.game_dir(g).join("work").exists());
    // Idempotente.
    s.migrate_profile_dirs(g).unwrap();

    // Perfiles listables y nombres validados.
    assert_eq!(s.list_profiles(g), vec!["default".to_string()]);
    assert!(Storage::valid_profile_name("nuevo-1"));
    assert!(!Storage::valid_profile_name("../x"));
    assert!(!Storage::valid_profile_name(""));

    fs::remove_dir_all("/tmp/nf_prof_test").unwrap();
}

fn fake_prefix() -> PathBuf {
    let pfx = PathBuf::from("/tmp/nf_pfx_test/pfx");
    if PathBuf::from("/tmp/nf_pfx_test").exists() {
        fs::remove_dir_all("/tmp/nf_pfx_test").unwrap();
    }
    let mg = pfx.join("drive_c/users/steamuser/Documents/My Games/Skyrim Special Edition");
    fs::create_dir_all(mg.join("Saves")).unwrap();
    fs::write(mg.join("Skyrim.ini"), "v1").unwrap();
    fs::write(mg.join("Saves/s.ess"), "save1").unwrap();
    pfx
}

#[test]
fn ini_swap_roundtrip_with_saves() {
    let root = PathBuf::from("/tmp/nf_inis_test");
    if root.exists() {
        fs::remove_dir_all(&root).unwrap();
    }
    let s = Storage::with_root(root);
    let g = "skyrim_se";
    s.ensure_profile(g, "a").unwrap();
    s.ensure_profile(g, "b").unwrap();
    let game = BethesdaGame::skyrim_se();
    let pfx = fake_prefix();
    let mg = inis::my_games_dir(&pfx, &game);
    assert!(mg.is_dir());

    // a -> b: guarda v1 en a; b vacío => prefix intacto.
    let r = inis::swap_profile_docs(&s, &game, g, "a", "b", Some(&pfx), true).unwrap();
    assert_eq!(r.inis_saved, 1);
    assert_eq!(r.inis_restored, 0);
    assert_eq!(fs::read_to_string(s.profile_inis_dir(g, "a").join("Skyrim.ini")).unwrap(), "v1");
    assert_eq!(fs::read_to_string(mg.join("Skyrim.ini")).unwrap(), "v1");
    assert!(s.profile_saves_dir(g, "a").join("s.ess").is_file());

    // Cambia prefix a v2 y vuelve b -> a: guarda v2 en b, restaura v1.
    fs::write(mg.join("Skyrim.ini"), "v2").unwrap();
    let r2 = inis::swap_profile_docs(&s, &game, g, "b", "a", Some(&pfx), true).unwrap();
    assert_eq!(r2.inis_restored, 1);
    assert_eq!(fs::read_to_string(mg.join("Skyrim.ini")).unwrap(), "v1");
    assert_eq!(fs::read_to_string(s.profile_inis_dir(g, "b").join("Skyrim.ini")).unwrap(), "v2");

    // Sin prefix: no falla, reporta skip.
    let r3 = inis::swap_profile_docs(&s, &game, g, "a", "b", None, false).unwrap();
    assert!(r3.skipped_no_prefix);

    fs::remove_dir_all("/tmp/nf_inis_test").unwrap();
    fs::remove_dir_all("/tmp/nf_pfx_test").unwrap();
}
