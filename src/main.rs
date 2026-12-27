use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};

use northforge::bethesda;
use northforge::data::Profile;
use northforge::games::{BethesdaGame, GameAdapter};
use northforge::ingest;
use northforge::launch;
use northforge::overlay::{is_mounted, unmount_target, OverlayConfig};
use northforge::steam;
use northforge::storage::Storage;

/// Perfil para CLI: último usado en GUI o default (si existe).
fn cli_profile(storage: &Storage, game_id: &str) -> String {
    let from_settings = northforge::settings::Settings::load()
        .ok()
        .and_then(|s| s.last_profile.get(game_id).cloned())
        .unwrap_or_else(|| northforge::PROFILE_NAME.to_string());
    if Storage::valid_profile_name(&from_settings)
        && storage.profile_path(game_id, &from_settings).is_file()
    {
        from_settings
    } else {
        northforge::PROFILE_NAME.to_string()
    }
}

/// ¿Hay que forzar el backend X11 para tener decoración nativa?
///
/// GTK3 no implementa el protocolo `xdg-decoration`: en Wayland siempre
/// dibuja su propia barra de título (CSD), que en KDE ocupa ~90 px, muy por
/// encima de la nativa (~28 px) de Dolphin. En X11 (XWayland) KWin sí decora
/// la ventana, así que forzamos `GDK_BACKEND=x11` en Wayland+KDE.
///
/// Un `GDK_BACKEND` propio distinto de `wayland` (p.ej. el usuario forzó
/// otro) se respeta. `NORTHFORGE_NATIVE_DECORATIONS=0` desactiva todo esto.
fn should_force_x11_backend(
    session_type: Option<&str>,
    wayland_display: Option<&str>,
    xdg_current_desktop: Option<&str>,
    gdk_backend: Option<&str>,
) -> bool {
    let on_wayland = session_type
        .map(|s| s.eq_ignore_ascii_case("wayland"))
        .unwrap_or(false)
        || wayland_display.map(|d| !d.is_empty()).unwrap_or(false);
    let is_kde = xdg_current_desktop
        .map(|d| d.to_ascii_lowercase().contains("kde"))
        .unwrap_or(false);
    if !(on_wayland && is_kde) {
        return false;
    }
    // Solo pisamos el valor por defecto de la sesión ("wayland") o ausente.
    match gdk_backend {
        None => true,
        Some(b) => b.eq_ignore_ascii_case("wayland"),
    }
}

/// Opt-out: `NORTHFORGE_NATIVE_DECORATIONS=0` (también `false`/`no`).
fn native_decorations_opted_out(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0") | Some("false") | Some("no")
    )
}

/// Fuerza el backend X11 (decoración nativa de KWin) si procede.
/// Debe llamarse antes de que GTK se inicialice (cualquier `run_gui`).
/// Devuelve true si lo aplicó.
fn enable_kde_native_decorations() -> bool {
    let session_type = std::env::var("XDG_SESSION_TYPE").ok();
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    let xdg = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let gdk_backend = std::env::var("GDK_BACKEND").ok();
    let opt_out = native_decorations_opted_out(
        std::env::var("NORTHFORGE_NATIVE_DECORATIONS").ok().as_deref(),
    );
    if opt_out
        || !should_force_x11_backend(
            session_type.as_deref(),
            wayland_display.as_deref(),
            xdg.as_deref(),
            gdk_backend.as_deref(),
        )
    {
        return false;
    }
    // Seguros en edición 2021 y en este punto (monohilo, antes de GTK):
    // GTK_CSD=0 refuerza la decoración de servidor en X11.
    if std::env::var_os("GTK_CSD").is_none() {
        std::env::set_var("GTK_CSD", "0");
    }
    std::env::set_var("GDK_BACKEND", "x11");
    true
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let cli = args.get(1).map(|s| s.as_str()).unwrap_or("gui") != "gui";
    // Antes de log::init para poder trazar el resultado, y antes de GTK.
    let native_decorations = enable_kde_native_decorations();
    northforge::log::init(if cli { "cli" } else { "gui" });
    if native_decorations {
        tracing::info!("GDK_BACKEND=x11: decoración nativa de KWin");
    }
    match args.get(1).map(|s| s.as_str()) {
        // Sin argumentos (p. ej. desde el .desktop del AppImage) abre la GUI.
        None | Some("gui") => northforge::run_gui(),
        Some("demo-ingest") => demo_ingest(),
        Some("demo-phase3") => demo_phase3(),
        Some("steam-paths") => {
            for r in steam::steam_roots() {
                println!("[steam] root: {}", r.display());
                for lib in steam::library_paths(&r) {
                    println!("        lib: {}", lib.display());
                }
            }
            Ok(())
        }
        Some("sync-status") => {
            // uso: northforge sync-status <game_id>
            if args.len() < 3 {
                eprintln!("uso: {} sync-status <game_id>", args[0]);
                std::process::exit(2);
            }
            let game = BethesdaGame::by_id(&args[2])?;
            let storage = Storage::from_settings()?;
            let profile = cli_profile(&storage, &args[2]);
            let st = northforge::check_sync(&storage, &game, &args[2], &profile)
                .map_err(|e| anyhow::anyhow!(e))?;
            println!(
                "[sync] {} (esperados: {}, en plugins.txt: {} — {})",
                if st.synced { "SINCRONIZADO" } else { "DESINCRONIZADO" },
                st.expected,
                st.found,
                st.detail
            );
            Ok(())
        }
        Some("play") => {
            // uso: northforge play <game_id> [--via skse|steam]
            // Sesión completa: monta, sincroniza, lanza, espera al juego y desmonta.
            if args.len() < 3 {
                eprintln!("uso: {} play <game_id> [--via skse|steam]", args[0]);
                std::process::exit(2);
            }
            let game = BethesdaGame::by_id(&args[2])?;
            let via = args
                .windows(2)
                .find(|w| w[0] == "--via")
                .map(|w| w[1].clone())
                .unwrap_or_else(|| {
                    northforge::settings::Settings::load()
                        .map(|s| s.launch_via)
                        .unwrap_or_else(|_| "skse".into())
                });
            let storage = Storage::from_settings()?;
            let profile = cli_profile(&storage, &args[2]);
            // Primer arranque sin mods: se lanza sin montar (y sin tocar
            // plugins.txt) para que el juego genere lo suyo en el Data real.
            let has_mods = Profile::load(&storage.profile_path(&args[2], &profile))
                .map(|p| !p.active_mods.is_empty())
                .unwrap_or(false);
            let m = if has_mods {
                let m = northforge::gamemount::mount_game(&storage, &game, &args[2], &profile)?;
                println!("[play] montado en {} (perfil {profile})", m.target().display());
                Some(m)
            } else {
                println!("[play] sin mods activos: lanzando sin montar");
                None
            };

            // Ctrl+C en cualquier momento = desmontar y salir.
            let running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let r = running.clone();
            ctrlc::set_handler(move || r.store(false, std::sync::atomic::Ordering::SeqCst))?;

            let session: Result<()> = (|| {
                if has_mods {
                    match bethesda::sync_plugins(&storage, &game, &profile, None) {
                        Ok(p) => println!("[play] plugins sincronizados: {}", p.display()),
                        Err(e) => eprintln!("[play] aviso: no se pudo sincronizar plugins: {e:#}"),
                    }
                }
                if via == "skse" {
                    use northforge::steam;
                    let settings = northforge::settings::Settings::load()?;
                    let def = game.definition();
                    let (install, _) = steam::resolve_install(
                        settings.install_overrides.get(&args[2]).map(|p| p.as_path()),
                        def.install_dir_name,
                    );
                    let install = install.context("instalación no encontrada")?;
                    let (prefix, _) = steam::resolve_prefix(
                        settings.prefix_overrides.get(&args[2]).map(|p| p.as_path()),
                        def.steam_app_id,
                    );
                    let prefix = prefix.context("prefix no encontrado")?;
                    let ctx = northforge::launch::resolve_skse_launch(&install, &prefix, &game)?;
                    northforge::launch::launch_skse(&ctx, false)?;
                } else {
                    launch::launch_via_steam(game.definition().steam_app_id, false)?;
                }
                wait_game_exit(&game, &running)?;
                Ok(())
            })();

            if let Some(m) = m {
                northforge::gamemount::unmount_active(&storage, &args[2], &profile, m)?;
                println!("[play] desmontado y Data original restaurado");
            }
            session?;
            println!("[play] sesión terminada");
            Ok(())
        }
        Some("mount") => {
            if args.len() < 3 {
                eprintln!("uso: {} mount <game_id>", args[0]);
                std::process::exit(2);
            }
            let game = BethesdaGame::by_id(&args[2])?;
            let storage = Storage::from_settings()?;
            let profile = cli_profile(&storage, &args[2]);
            let m = northforge::gamemount::mount_game(&storage, &game, &args[2], &profile)?;
            println!("[mount] juego montado en {} (perfil {profile})", m.target().display());
            println!("[mount] Ctrl+C para desmontar y restaurar");
            let running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let r = running.clone();
            ctrlc::set_handler(move || r.store(false, std::sync::atomic::Ordering::SeqCst))?;
            while running.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            println!();
            northforge::gamemount::unmount_active(&storage, &args[2], &profile, m)?;
            println!("[mount] desmontado y Data original restaurado");
            Ok(())
        }
        Some("unmount") => {
            if args.len() < 3 {
                eprintln!("uso: {} unmount <game_id>", args[0]);
                std::process::exit(2);
            }
            let game = BethesdaGame::by_id(&args[2])?;
            let storage = Storage::from_settings()?;
            // Barrer perfiles (el resto puede ser de otro perfil).
            let mut profiles = storage.list_profiles(&args[2]);
            let cur = cli_profile(&storage, &args[2]);
            profiles.retain(|p| p != &cur);
            profiles.insert(0, cur);
            let mut did = false;
            for p in &profiles {
                if northforge::gamemount::recover_stale(&storage, &game, &args[2], p)? {
                    did = true;
                    break;
                }
            }
            if did {
                println!("[mount] desmontado y Data original restaurado");
            } else {
                println!("[mount] no había nada montado");
            }
            Ok(())
        }
        Some("tools") => {
            // uso: northforge tools <game_id>
            if args.len() < 3 {
                eprintln!("uso: {} tools <game_id>", args[0]);
                std::process::exit(2);
            }
            BethesdaGame::by_id(&args[2])?;
            let settings = northforge::settings::Settings::load()?;
            match settings.tools.get(&args[2]) {
                Some(ts) if !ts.is_empty() => {
                    for t in ts {
                        println!("[tools] {} :: {} {}", t.name, t.path.display(), t.args);
                    }
                }
                _ => println!("[tools] sin herramientas registradas para {}", args[2]),
            }
            Ok(())
        }
        Some("tool-run") => {
            // uso: northforge tool-run <game_id> <nombre>
            if args.len() < 4 {
                eprintln!("uso: {} tool-run <game_id> <nombre>", args[0]);
                std::process::exit(2);
            }
            let game = BethesdaGame::by_id(&args[2])?;
            let storage = Storage::from_settings()?;
            let profile = cli_profile(&storage, &args[2]);
            let settings = northforge::settings::Settings::load()?;
            let tool = settings
                .tools
                .get(&args[2])
                .and_then(|v| v.iter().find(|t| t.name == args[3]))
                .cloned()
                .with_context(|| format!("herramienta desconocida: {}", args[3]))?;
            let r = northforge::tools::run_tool(&storage, &game, &args[2], &profile, &tool, true)?;
            println!(
                "[tools] exit={} nuevos_en_overwrite={} log={}",
                r.code.map(|c| c.to_string()).unwrap_or_else(|| "?".into()),
                r.new_files,
                r.log_path.display()
            );
            Ok(())
        }
        Some("paths") => {
            if args.len() < 3 {
                eprintln!("uso: {} paths <game_id>", args[0]);
                std::process::exit(2);
            }
            let game = BethesdaGame::by_id(&args[2])?;
            let def = game.definition();
            let settings = northforge::settings::Settings::load()?;
            let (inst, isrc) = steam::resolve_install(
                settings.install_overrides.get(def.id).map(|p| p.as_path()),
                def.install_dir_name,
            );
            let (prefix, psrc) = steam::resolve_prefix(
                settings.prefix_overrides.get(def.id).map(|p| p.as_path()),
                def.steam_app_id,
            );
            println!("[paths] install [{isrc}]: {}", inst.map(|p| p.display().to_string()).unwrap_or("(no encontrada)".into()));
            println!("[paths] prefix  [{psrc}]: {}", prefix.map(|p| p.display().to_string()).unwrap_or("(no encontrado)".into()));
            Ok(())
        }
        Some("sync-plugins") => {
            // uso: northforge sync-plugins <game_id> <perfil> [--prefix PATH]
            if args.len() < 4 {
                eprintln!("uso: {} sync-plugins <game_id> <perfil> [--prefix PATH]", args[0]);
                std::process::exit(2);
            }
            let game = BethesdaGame::by_id(&args[2])?;
            let prefix = args
                .windows(2)
                .find(|w| w[0] == "--prefix")
                .map(|w| PathBuf::from(&w[1]));
            let storage = Storage::from_settings()?;
            bethesda::sync_plugins(&storage, &game, &args[3], prefix)?;
            Ok(())
        }
        Some("launch") => {
            // uso: northforge launch <game_id> [--via skse|steam] [--dry-run]
            // Sin --via, usa la preferencia guardada (default: skse).
            if args.len() < 3 {
                eprintln!("uso: {} launch <game_id> [--via skse|steam] [--dry-run]", args[0]);
                std::process::exit(2);
            }
            let game = BethesdaGame::by_id(&args[2])?;
            let dry = args.iter().any(|a| a == "--dry-run");
            let via = args
                .windows(2)
                .find(|w| w[0] == "--via")
                .map(|w| w[1].clone())
                .unwrap_or_else(|| {
                    northforge::settings::Settings::load()
                        .map(|s| s.launch_via)
                        .unwrap_or_else(|_| "skse".into())
                });
            if via == "skse" {
                use northforge::steam;
                let settings = northforge::settings::Settings::load()?;
                let def = game.definition();
                let (install, _) = steam::resolve_install(
                    settings.install_overrides.get(&args[2]).map(|p| p.as_path()),
                    def.install_dir_name,
                );
                let install = install.context("instalación no encontrada")?;
                let (prefix, _) = steam::resolve_prefix(
                    settings.prefix_overrides.get(&args[2]).map(|p| p.as_path()),
                    def.steam_app_id,
                );
                let prefix = prefix.context("prefix no encontrado")?;
                let ctx = northforge::launch::resolve_skse_launch(&install, &prefix, &game)?;
                northforge::launch::launch_skse(&ctx, dry)?;
            } else {
                launch::launch_via_steam(game.definition().steam_app_id, dry)?;
            }
            Ok(())
        }
        Some("ingest") => {
            // uso: northforge ingest <game_id> <mod_id> <nombre> <version> <archivo>
            if args.len() != 7 {
                eprintln!(
                    "uso: {} ingest <game_id> <mod_id> <nombre> <version> <archivo.zip|.7z>",
                    args[0]
                );
                std::process::exit(2);
            }
            let storage = Storage::from_settings()?;
            BethesdaGame::by_id(&args[2])?;
            if !Storage::valid_mod_id(&args[3]) {
                eprintln!("id de mod inválido: {}", args[3]);
                std::process::exit(2);
            }
            let meta = ingest::ingest_archive(
                &storage,
                &args[2],
                &args[3],
                &args[4],
                &args[5],
                Path::new(&args[6]),
            )?;
            println!("[ingest] OK: {} {} en {}", meta.id, meta.version, args[2]);
            Ok(())
        }
        _ => demo_mount(),
    }
}

/// E2E de Fase 2 con almacenamiento aislado en /tmp/northforge_e2e:
/// zip mal empaquetado -> ingesta -> smart root + lowercase + mod.json
/// + perfil + lowerdirs para FUSE.
fn demo_ingest() -> Result<()> {
    let root = PathBuf::from("/tmp/northforge_e2e");
    if root.exists() {
        fs::remove_dir_all(&root)?;
    }
    let storage = Storage::with_root(root.clone());
    let game_id = "skyrim_se";
    storage.ensure_layout(game_id)?;

    let zip_path = storage.downloads_dir(game_id).join("coolsword.zip");
    ingest::create_synthetic_zip(&zip_path)?;
    println!("[demo] zip sintético: {}", zip_path.display());

    let meta = ingest::ingest_archive(
        &storage,
        game_id,
        "coolsword",
        "Cool Sword",
        "1.0",
        &zip_path,
    )?;
    println!("[demo] metadatos: {meta:?}");

    // Verificaciones.
    let mod_dir = storage.mod_dir(game_id, "coolsword");
    for expected in ["coolsword.esp", "readme.txt", "textures/sword.dds"] {
        let p = mod_dir.join(expected);
        anyhow::ensure!(p.is_file(), "se esperaba normalizado: {}", p.display());
        println!("[demo] OK normalizado: {expected}");
    }
    // Sin restos en mayúsculas.
    let has_upper = walkdir::WalkDir::new(&mod_dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .any(|e| {
            e.path()
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n != n.to_ascii_lowercase())
                .unwrap_or(false)
        });
    anyhow::ensure!(!has_upper, "quedaron rutas en mayúsculas");

    // mod.json round-trip.
    let loaded = northforge::data::ModMetadata::load(&mod_dir)?;
    anyhow::ensure!(loaded.id == "coolsword", "mod.json corrupto");

    // Perfil + lowerdirs listos para el motor FUSE.
    let profile = Profile {
        name: "default".into(),
        game_id: game_id.into(),
        active_mods: vec!["coolsword".into()],
        last_full_order: vec!["coolsword".into()],
        disabled_plugins: Vec::new(),
        plugin_order: Vec::new(),
    };
    let ppath = storage.profile_path(game_id, "default");
    profile.save(&ppath)?;
    let reloaded = Profile::load(&ppath)?;
    let lowers = storage.resolve_lowerdirs(game_id, &reloaded.active_mods);
    println!("[demo] perfil {} lowerdirs: {lowers:?}", ppath.display());
    anyhow::ensure!(lowers == vec![mod_dir], "lowerdirs incorrectos");

    println!("[demo] E2E OK. Root aislado: {}", root.display());
    Ok(())
}

/// E2E de Fase 3 con prefix Proton falso en /tmp/northforge_p3:
/// dos mods con plugins (incl. conflicto) -> plugins.txt con formato `*`.
fn demo_phase3() -> Result<()> {
    let root = PathBuf::from("/tmp/northforge_p3");
    if root.exists() {
        fs::remove_dir_all(&root)?;
    }
    let storage = Storage::with_root(root.clone());
    let game = BethesdaGame::skyrim_se();
    storage.ensure_layout(game.definition().id)?;

    // Orden de carga: arriba = carga primero. mod_low arriba (carga primero),
    // mod_high abajo (carga último y gana conflictos).
    let high = storage.mod_dir(game.definition().id, "mod_high");
    let low = storage.mod_dir(game.definition().id, "mod_low");
    fs::create_dir_all(high.join("textures"))?;
    fs::create_dir_all(&low)?;
    fs::write(high.join("high_priority.esp"), "fake")?;
    fs::write(high.join("shared.esp"), "versión HIGH (debe ganar)")?;
    fs::write(low.join("low_plugin.esm"), "fake")?;
    fs::write(low.join("shared.esp"), "versión LOW")?;

    let profile = Profile {
        name: "default".into(),
        game_id: game.definition().id.into(),
        active_mods: vec!["mod_low".into(), "mod_high".into()],
        last_full_order: vec!["mod_low".into(), "mod_high".into()],
        disabled_plugins: Vec::new(),
        plugin_order: Vec::new(),
    };
    profile.save(&storage.profile_path(game.definition().id, "default"))?;

    // Prefix falso con esqueleto Wine.
    let prefix = root.join("pfx");
    fs::create_dir_all(prefix.join("drive_c/users/steamuser"))?;

    let dest = bethesda::sync_plugins(&storage, &game, "default", Some(prefix.clone()))?;
    let content = fs::read_to_string(&dest)?;
    println!("[demo] plugins.txt:\n{content}");

    let lines: Vec<&str> = content.lines().collect();
    anyhow::ensure!(
        lines == ["*low_plugin.esm", "*high_priority.esp", "*shared.esp"],
        "plugins.txt inesperado: {lines:?}"
    );
    println!("[demo] orden y dedupe OK (shared.esp una vez, al final = el que gana)");

    // Localizador real (no exige juego instalado) + lanzador dry-run.
    println!("[demo] steam roots reales: {:?}", steam::steam_roots());
    println!(
        "[demo] prefix Skyrim SE real: {:?}",
        steam::find_prefix(game.definition().steam_app_id)
    );
    launch::launch_via_steam(game.definition().steam_app_id, true)?;

    println!("[demo] E2E Fase 3 OK.");
    Ok(())
}

fn demo_mount() -> Result<()> {
    let game = BethesdaGame::skyrim_se();
    println!(
        "[fase1] juego: {} (appid {})",
        game.definition().display_name,
        game.definition().steam_app_id
    );

    // Entorno de pruebas simulado en /tmp.
    let root = PathBuf::from("/tmp/modman_test");
    let base_game = root.join("base_game");
    let mod_a = root.join("mod_a"); // prioridad alta (índice 0)
    let mod_b = root.join("mod_b"); // prioridad baja  (índice 1)
    let overwrite = root.join("overwrite");
    let work = root.join("work");
    let mnt = root.join("mnt");

    setup_fixture(&base_game, &mod_a, &mod_b)?;

    // lower_dirs[0] = mayor prioridad.
    let config = OverlayConfig::new(
        vec![mod_a.clone(), mod_b.clone(), base_game.clone()],
        overwrite.clone(),
        work.clone(),
        mnt.clone(),
    );

    // Graceful shutdown: SIGINT/SIGTERM -> flag compartido.
    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();
    ctrlc::set_handler(move || {
        eprintln!("\n[fase1] señal recibida, desmontando...");
        r.store(false, Ordering::SeqCst);
    })
    .context("no se pudo instalar el handler de Ctrl+C")?;

    let mount = config.mount()?;

    // Verificación automática de precedencia.
    verify_mount(&mnt, &overwrite)?;

    println!("[fase1] montaje OK en {}. Pulsa Ctrl+C para desmontar y salir.", mnt.display());
    while running.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }

    // Drop explícito vía unmount(): fusermount -u con fallback -uz.
    mount.unmount()?;
    if is_mounted(&mnt) {
        let _ = unmount_target(&mnt);
    }
    println!("[fase1] desmontado limpio. Adiós.");
    Ok(())
}

/// Espera a que el juego aparezca (hasta ~3 min) y luego a que termine.
/// Ctrl+C (flag `running`) aborta en cualquier fase. Devuelve error si el
/// juego nunca aparece; Ok(()) si terminó o si se interrumpió.
fn wait_game_exit(game: &BethesdaGame, running: &std::sync::Arc<std::sync::atomic::AtomicBool>) -> Result<()> {
    use std::sync::atomic::Ordering;
    println!("[play] esperando a que arranque el juego… (Ctrl+C para abortar)");
    for _ in 0..90 {
        if !running.load(Ordering::SeqCst) {
            anyhow::bail!("interrumpido antes de arrancar");
        }
        if northforge::gamemount::game_running(game) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    anyhow::ensure!(
        northforge::gamemount::game_running(game),
        "el juego no apareció en 3 minutos (¿falló el lanzamiento?)"
    );
    println!("[play] juego en ejecución; al salir se desmontará");
    while northforge::gamemount::game_running(game) {
        if !running.load(Ordering::SeqCst) {
            anyhow::bail!("interrumpido durante la partida");
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    Ok(())
}

/// Crea carpetas ficticias con archivos superpuestos del mismo nombre pero
/// distinto contenido para probar precedencia.
fn setup_fixture(base: &Path, mod_a: &Path, mod_b: &Path) -> Result<()> {
    for d in [base, mod_a, mod_b] {
        fs::create_dir_all(d).with_context(|| format!("crear {}", d.display()))?;
    }
    // Limpia work/overwrite/mnt de ejecuciones previas (work debe quedar vacío).
    for d in ["overwrite", "work", "mnt"] {
        let p = PathBuf::from("/tmp/modman_test").join(d);
        if p.exists() {
            fs::remove_dir_all(&p).with_context(|| format!("limpiar {}", p.display()))?;
        }
        fs::create_dir_all(&p).with_context(|| format!("crear {}", p.display()))?;
    }

    fs::write(base.join("shared.txt"), "contenido del JUEGO BASE\n")?;
    fs::write(mod_b.join("shared.txt"), "contenido del MOD B (prioridad baja)\n")?;
    fs::write(mod_a.join("shared.txt"), "contenido del MOD A (prioridad ALTA)\n")?;
    fs::write(base.join("only_base.txt"), "solo existe en base\n")?;
    fs::write(mod_b.join("only_b.txt"), "solo existe en mod_b\n")?;
    println!("[fase1] fixture creado en /tmp/modman_test");
    Ok(())
}

fn verify_mount(mnt: &Path, overwrite: &Path) -> Result<()> {
    // Pequeña espera por si FUSE aún propaga.
    std::thread::sleep(std::time::Duration::from_millis(500));

    let shared = fs::read_to_string(mnt.join("shared.txt"))
        .with_context(|| "leer mnt/shared.txt tras montar")?;
    println!("[fase1] mnt/shared.txt -> {}", shared.trim_end());
    anyhow::ensure!(
        shared.contains("MOD A"),
        "precedencia rota: se esperaba contenido de MOD A, se obtuvo: {shared:?}"
    );

    for f in ["only_base.txt", "only_b.txt"] {
        let p = mnt.join(f);
        anyhow::ensure!(p.is_file(), "se esperaba ver {f} a través del overlay");
        println!("[fase1] visible: {f}");
    }

    // Escritura desde el mount debe caer en overwrite/ (upperdir).
    fs::write(mnt.join("from_runtime.txt"), "generado en tiempo de ejecución\n")?;
    let captured = overwrite.join("from_runtime.txt");
    anyhow::ensure!(
        captured.is_file(),
        "la escritura no fue capturada en overwrite/ (upperdir)"
    );
    println!("[fase1] escritura runtime capturada en overwrite/from_runtime.txt OK");

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{native_decorations_opted_out, should_force_x11_backend};

    #[test]
    fn force_x11_on_kde_wayland_except_explicit_other_backend() {
        // KDE en Wayland: forzar (sin GDK_BACKEND o con el wayland por defecto).
        assert!(should_force_x11_backend(Some("wayland"), Some("wayland-0"), Some("KDE"), None));
        assert!(should_force_x11_backend(
            Some("wayland"),
            Some("wayland-0"),
            Some("KDE:plasma"),
            Some("wayland")
        ));
        assert!(should_force_x11_backend(None, Some("wayland-0"), Some("kde"), None));
        // El usuario eligió otro backend: respetar.
        assert!(!should_force_x11_backend(
            Some("wayland"),
            Some("wayland-0"),
            Some("KDE"),
            Some("x11")
        ));
        assert!(!should_force_x11_backend(
            Some("wayland"),
            Some("wayland-0"),
            Some("KDE"),
            Some("broadway")
        ));
        // Otros escritorios o X11 nativo: no tocar.
        assert!(!should_force_x11_backend(Some("wayland"), Some("wayland-0"), Some("GNOME"), None));
        assert!(!should_force_x11_backend(Some("x11"), None, Some("KDE"), None));
        assert!(!should_force_x11_backend(Some("wayland"), None, None, None));
    }

    #[test]
    fn opt_out_values() {
        for off in ["0", "false", "no", " FALSE "] {
            assert!(native_decorations_opted_out(Some(off)), "debió desactivar {off:?}");
        }
        for on in [None, Some("1"), Some("true"), Some("yes")] {
            assert!(!native_decorations_opted_out(on), "no debió desactivar {on:?}");
        }
    }
}
