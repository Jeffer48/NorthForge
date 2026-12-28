//! Parser/edit de LaunchOptions con VDF sintético que replica la forma
//! real de localconfig.vdf (sección "apps" en minúsculas, varias secciones
//! homónimas, LaunchOptions ajenos que no se deben tocar).
use std::fs;
use std::path::PathBuf;

use northforge::steam;

const SAMPLE: &str = r#""UserLocalConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"apps"
				{
					"250820"
					{
						"LastPlayed"		"1788665780"
						"LaunchOptions"		"DISABLE_FOO=1 %command%"
					}
					"489830"
					{
						"LastPlayed"		"1788746688"
						"LaunchOptions"		""
					}
				}
			}
		}
	}
	"WebStorage"
	{
		"apps"
		{
			"489830"
			{
				"something"		"1"
			}
		}
	}
}
"#;

fn sample_file() -> PathBuf {
    let p = PathBuf::from("/tmp/nf_vdf_test.vdf");
    fs::write(&p, SAMPLE).unwrap();
    p
}

#[test]
fn vdf_get_set_remove_roundtrip() {
    let p = sample_file();

    // Lee el bloque bueno (ignora el de WebStorage y el de otro juego).
    assert_eq!(
        steam::get_launch_options(&p, 489830).as_deref(),
        Some("")
    );
    assert_eq!(
        steam::get_launch_options(&p, 250820).as_deref(),
        Some("DISABLE_FOO=1 %command%")
    );
    assert_eq!(steam::get_launch_options(&p, 123456789), None);

    // Set en el bloque correcto.
    assert!(steam::set_launch_options(&p, 489830, Some("\"/x/ask.sh\" %command%")).unwrap());
    let got = steam::get_launch_options(&p, 489830).unwrap();
    assert_eq!(got, "\"/x/ask.sh\" %command%");
    // El ajeno intacto.
    assert_eq!(
        steam::get_launch_options(&p, 250820).as_deref(),
        Some("DISABLE_FOO=1 %command%")
    );
    // Idempotente.
    assert!(!steam::set_launch_options(&p, 489830, Some("\"/x/ask.sh\" %command%")).unwrap());

    // Remove.
    assert!(steam::set_launch_options(&p, 489830, None).unwrap());
    assert_eq!(steam::get_launch_options(&p, 489830), None);
    assert!(!steam::set_launch_options(&p, 489830, None).unwrap());

    // Insert en bloque existente sin la clave: quitar y re-añadir.
    assert!(steam::set_launch_options(&p, 489830, Some("A=1 %command%")).unwrap());
    assert_eq!(
        steam::get_launch_options(&p, 489830).as_deref(),
        Some("A=1 %command%")
    );

    // El archivo sigue siendo VDF balanceado.
    let raw = fs::read_to_string(&p).unwrap();
    assert_eq!(raw.chars().filter(|&c| c == '{').count(), raw.chars().filter(|&c| c == '}').count());

    fs::remove_file(&p).unwrap();
}

#[test]
fn ask_script_is_executable_and_keeps_command() -> anyhow::Result<()> {
    let p = steam::write_ask_script("skyrim_se")?;
    let raw = fs::read_to_string(&p)?;
    assert!(raw.contains("\"$@\""), "rama normal debe ejecutar %command%");
    assert!(raw.contains("play \"skyrim_se\" --via skse") || raw.contains("play \"$GAME\" --via skse")); 
    assert!(raw.contains("pgrep -x vrserver"), "VR sin ventana si SteamVR está abierto");
    assert!(raw.contains("CHOICE=skse"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(fs::metadata(&p)?.permissions().mode() & 0o111 != 0);
    }
    let v = steam::our_launch_value("skyrim_se")?;
    assert!(v.contains(steam::ASK_MARKER));
    assert!(v.ends_with("%command%"));
    fs::remove_file(&p)?;
    Ok(())
}

#[test]
fn vr_script_is_direct_and_executable() -> anyhow::Result<()> {
    let p = steam::write_vr_script("skyrim_vr")?;
    let raw = fs::read_to_string(&p)?;
    assert!(raw.contains("play \"skyrim_vr\" --via skse"));
    assert!(!raw.contains("kdialog") && !raw.contains("zenity"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(fs::metadata(&p)?.permissions().mode() & 0o111 != 0);
    }
    let v = steam::our_vr_launch_value("skyrim_vr")?;
    assert!(v.contains(steam::VR_MARKER));
    assert!(v.ends_with("%command%"));
    assert!(!v.contains(steam::ASK_MARKER));
    fs::remove_file(&p)?;
    Ok(())
}

#[test]
fn custom_options_merge_and_restore() {
    let script = PathBuf::from("/tmp/northforge/northforge-steam-vr-skyrim_vr.sh");
    let custom = "RADV_EXPERIMENTAL=video_decode %command%";
    let combined = steam::compose_launch_value(&script, Some(custom)).unwrap();
    assert_eq!(
        combined,
        "RADV_EXPERIMENTAL=video_decode \"/tmp/northforge/northforge-steam-vr-skyrim_vr.sh\" %command%"
    );
    assert_eq!(steam::strip_our_script(&combined, &script), custom);
    // Idempotente si ya está combinado.
    assert_eq!(steam::compose_launch_value(&script, Some(&combined)).unwrap(), combined);
    // Solo nuestro script: no queda parte personalizada.
    let pure = steam::compose_launch_value(&script, None).unwrap();
    assert_eq!(
        pure,
        "\"/tmp/northforge/northforge-steam-vr-skyrim_vr.sh\" %command%"
    );
    assert_eq!(steam::strip_our_script(&pure, &script), "");
    // Con sufijo tras %command%.
    let custom2 = "VAR=1 %command% -arg";
    let combined2 = steam::compose_launch_value(&script, Some(custom2)).unwrap();
    assert_eq!(steam::strip_our_script(&combined2, &script), custom2);
    // Sin %command% no se puede combinar.
    assert!(steam::compose_launch_value(&script, Some("-arg")).is_err());
}
