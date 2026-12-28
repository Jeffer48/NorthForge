//! Utilidades de entorno para procesos hijos.
//!
//! Cuando Northforge corre dentro de un AppImage, el runtime/AppRun exporta
//! variables (`APPDIR`, `PYTHONHOME`, `PYTHONPATH`, `LD_LIBRARY_PATH`,
//! `XDG_DATA_DIRS`, `GTK_*`, ...) que apuntan al montaje temporal. Los
//! programas externos que lanzamos (Proton es un script Python, `7z`,
//! `fuse-overlayfs`, `xdg-open`, ...) no deben heredarlas o fallan.

use std::ffi::{OsStr, OsString};
use std::process::Command;

fn is_appdir_entry(p: &str, appdir: &str) -> bool {
    p == appdir || p.starts_with(&format!("{appdir}/"))
}

/// Filtra de una lista separada por `:` las entradas que apuntan al AppDir.
fn filter_path_list(value: &str, appdir: &str) -> Vec<String> {
    value
        .split(':')
        .filter(|p| !p.is_empty() && !is_appdir_entry(p, appdir))
        .map(str::to_string)
        .collect()
}

fn sanitize_with<I>(cmd: &mut Command, appdir: &str, env: I)
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    // Control del AppImage; no deben pasar a los hijos.
    for key in ["APPDIR", "APPIMAGE", "ARGV0", "OWD", "PYTHONDONTWRITEBYTECODE"] {
        cmd.env_remove(key);
    }
    for (k, v) in env {
        let ks = k.to_string_lossy();
        let vs = v.to_string_lossy();
        if !vs.contains(appdir) {
            continue;
        }
        match ks.as_ref() {
            // Listas de rutas: quitar solo las entradas del AppImage.
            "PATH" | "LD_LIBRARY_PATH" | "XDG_DATA_DIRS" => {
                let filtered = filter_path_list(&vs, appdir);
                if filtered.is_empty() {
                    cmd.env_remove(&k);
                } else {
                    cmd.env(&k, filtered.join(":"));
                }
            }
            // Cualquier otra variable con valor dentro del montaje (PYTHONHOME,
            // PYTHONPATH, GTK_DATA_PREFIX, GI_TYPELIB_PATH, ...): fuera.
            _ => {
                cmd.env_remove(&k);
            }
        }
    }
}

/// Limpia en `cmd` las variables inyectadas por el AppImage (si se está
/// ejecutando desde uno). Si no hay `APPDIR`, no hace nada.
pub fn sanitize_appimage_env(cmd: &mut Command) {
    let Some(appdir) = std::env::var_os("APPDIR") else {
        return;
    };
    let appdir = appdir.to_string_lossy().into_owned();
    if appdir.is_empty() {
        return;
    }
    sanitize_with(cmd, &appdir, std::env::vars_os());
}

/// `Command` para un programa externo con el entorno de AppImage saneado.
pub fn command<S: AsRef<OsStr>>(program: S) -> Command {
    let mut cmd = Command::new(program);
    sanitize_appimage_env(&mut cmd);
    cmd
}

#[cfg(test)]
mod tests {
    use super::{filter_path_list, sanitize_with};
    use std::ffi::OsString;
    use std::process::Command;

    #[test]
    fn filters_only_appdir_entries() {
        let appdir = "/tmp/.mount_abc";
        let out = filter_path_list(
            "/tmp/.mount_abc/usr/bin:/usr/bin:/tmp/.mount_abc/usr/lib:/home/u/.local/bin",
            appdir,
        );
        assert_eq!(out, vec!["/usr/bin", "/home/u/.local/bin"]);
        assert_eq!(
            filter_path_list("/tmp/.mount_abc/usr/lib:/tmp/.mount_abcd/usr/lib", appdir),
            vec!["/tmp/.mount_abcd/usr/lib"]
        );
    }

    #[test]
    fn sanitizes_appimage_vars_in_child_command() {
        let appdir = "/tmp/.mount_abc";
        let env = vec![
            (OsString::from("APPDIR"), OsString::from(appdir)),
            (
                OsString::from("PYTHONHOME"),
                OsString::from("/tmp/.mount_abc/usr/"),
            ),
            (
                OsString::from("PYTHONPATH"),
                OsString::from("/tmp/.mount_abc/usr/share/pyshared/:"),
            ),
            (
                OsString::from("PATH"),
                OsString::from("/tmp/.mount_abc/usr/bin:/usr/bin"),
            ),
            (
                OsString::from("LD_LIBRARY_PATH"),
                OsString::from("/tmp/.mount_abc/usr/lib:/opt/lib"),
            ),
            (
                OsString::from("GTK_DATA_PREFIX"),
                OsString::from(appdir),
            ),
            (OsString::from("GTK_THEME"), OsString::from("Adwaita:dark")),
            (OsString::from("HOME"), OsString::from("/home/u")),
        ];
        let mut cmd = Command::new("true");
        sanitize_with(&mut cmd, appdir, env);
        let envs: std::collections::HashMap<String, Option<String>> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(envs.get("APPDIR"), Some(&None));
        assert_eq!(envs.get("PYTHONHOME"), Some(&None));
        assert_eq!(envs.get("PYTHONPATH"), Some(&None));
        assert_eq!(envs.get("GTK_DATA_PREFIX"), Some(&None));
        assert_eq!(envs.get("PATH").and_then(|v| v.clone()), Some("/usr/bin".into()));
        assert_eq!(
            envs.get("LD_LIBRARY_PATH").and_then(|v| v.clone()),
            Some("/opt/lib".into())
        );
        assert!(!envs.contains_key("GTK_THEME"));
        assert!(!envs.contains_key("HOME"));
    }
}
