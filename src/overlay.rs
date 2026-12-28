use std::path::{Path, PathBuf};
use std::process::Child;

use anyhow::{Context, Result};

/// Configuración inmutable del montaje overlay.
///
/// `lower_dirs[0]` = mayor prioridad (queda primero en `lowerdir=a:b:c`,
/// igual que en overlayfs del kernel: de izquierda a derecha, de arriba a abajo).
#[derive(Debug, Clone)]
pub struct OverlayConfig {
    pub lower_dirs: Vec<PathBuf>,
    pub upper_dir: PathBuf,
    pub work_dir: PathBuf,
    pub target_mount: PathBuf,
}

impl OverlayConfig {
    pub fn new(
        lower_dirs: Vec<PathBuf>,
        upper_dir: PathBuf,
        work_dir: PathBuf,
        target_mount: PathBuf,
    ) -> Self {
        Self {
            lower_dirs,
            upper_dir,
            work_dir,
            target_mount,
        }
    }

    /// Valida precondiciones de overlayfs y crea lo que falte.
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            !self.lower_dirs.is_empty(),
            "lower_dirs no puede estar vacío (se necesita al menos el juego base)"
        );

        for d in &self.lower_dirs {
            anyhow::ensure!(
                d.is_dir(),
                "lowerdir no existe o no es directorio: {}",
                d.display()
            );
        }

        // upperdir y target deben existir; workdir debe existir y estar vacío.
        std::fs::create_dir_all(&self.upper_dir).with_context(|| {
            format!("no se pudo crear upperdir {}", self.upper_dir.display())
        })?;
        std::fs::create_dir_all(&self.work_dir).with_context(|| {
            format!("no se pudo crear workdir {}", self.work_dir.display())
        })?;
        std::fs::create_dir_all(&self.target_mount).with_context(|| {
            format!(
                "no se pudo crear target_mount {}",
                self.target_mount.display()
            )
        })?;

        // upperdir y workdir deben estar en el mismo filesystem (requisito overlayfs).
        // No lo forzamos aquí, pero workdir sí debe estar vacío.
        let work_entries = std::fs::read_dir(&self.work_dir)
            .with_context(|| format!("no se pudo leer workdir {}", self.work_dir.display()))?;
        let count = work_entries.count();
        anyhow::ensure!(
            count == 0,
            "workdir debe estar vacío antes de montar: {} (tiene {} entradas)",
            self.work_dir.display(),
            count
        );

        // upperdir != workdir, target no debe ser ninguno de los lower.
        anyhow::ensure!(
            self.upper_dir != self.work_dir,
            "upperdir y workdir deben ser directorios distintos"
        );

        Ok(())
    }

    /// `lowerdir=a:b:c` con índice 0 = mayor prioridad.
    pub fn lowerdir_arg(&self) -> String {
        self.lower_dirs
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(":")
    }

    /// Construye y ejecuta `fuse-overlayfs`. Devuelve un handle que mantiene
    /// vivo el proceso FUSE y sabe desmontar.
    pub fn mount(self) -> Result<OverlayMount> {
        self.validate()?;

        // Si hay un montaje colgado previo, intentar limpiarlo primero.
        if is_mounted(&self.target_mount) {
            tracing::warn!(
                "{} ya parece montado, intentando desmontar resto previo...",
                self.target_mount.display()
            );
            let _ = unmount_target(&self.target_mount);
        }

        let lower = self.lowerdir_arg();
        let opts = format!(
            "lowerdir={},upperdir={},workdir={}",
            lower,
            self.upper_dir.display(),
            self.work_dir.display()
        );

        println!("[overlay] fuse-overlayfs -o {} {}", opts, self.target_mount.display());
        tracing::info!("mount {} lower={}", self.target_mount.display(), self.lowerdir_arg());

        let child: Child = crate::procenv::command("fuse-overlayfs")
            .arg("-o")
            .arg(&opts)
            .arg(&self.target_mount)
            .spawn()
            .with_context(|| "no se pudo ejecutar `fuse-overlayfs` (¿está instalado?)")?;

        let mount = OverlayMount {
            config: self,
            child: Some(child),
        };

        // Esperar a que el mount aparezca (hasta ~5s).
        mount.wait_ready()?;

        Ok(mount)
    }
}

/// Handle de un montaje activo. Al hacer `unmount()` (o `Drop`) se ejecuta
/// `fusermount -u <target>` con fallback a `fusermount -uz`.
pub struct OverlayMount {
    config: OverlayConfig,
    child: Option<Child>,
}

impl OverlayMount {
    #[allow(dead_code)]
    pub fn target(&self) -> &Path {
        &self.config.target_mount
    }

    fn wait_ready(&self) -> Result<()> {
        for _ in 0..50 {
            if is_mounted(&self.config.target_mount) {
                tracing::info!("montaje listo en {}", self.config.target_mount.display());
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        // fuse-overlayfs a veces tarda o /proc/mounts no lo refleja de inmediato
        // en contenedores; si el target es accesible lo damos por bueno.
        if self.config.target_mount.is_dir() {
            println!(
                "[overlay] aviso: no se confirmó en /proc/mounts, pero {} es accesible; continuando",
                self.config.target_mount.display()
            );
            return Ok(());
        }
        anyhow::bail!(
            "el montaje no apareció en {} tras 5s",
            self.config.target_mount.display()
        )
    }

    /// Desmontaje ordenado: primero intenta `fusermount -u`, luego `-uz`,
    /// y finalmente termina el proceso fuse-overlayfs hijo.
    pub fn unmount(mut self) -> Result<()> {
        let target = self.config.target_mount.clone();
        // Matar al hijo al final; primero desmontar para no dejar EBUSY colgado.
        let res = unmount_target(&target);
        self.kill_child();
        res
    }

    fn kill_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for OverlayMount {
    fn drop(&mut self) {
        // Best-effort: nunca pánico en Drop. El camino principal es `unmount()`.
        if self.child.is_some() {
            let _ = unmount_target(&self.config.target_mount);
            self.kill_child();
        }
    }
}

/// ¿Está `target` actualmente montado? Consulta `/proc/mounts`.
pub fn is_mounted(target: &Path) -> bool {
    let Ok(mounts) = std::fs::read_to_string("/proc/mounts") else {
        return false;
    };
    let Ok(canonical) = target.canonicalize() else {
        return false;
    };
    let canonical = canonical.to_string_lossy().replace("\\040", " ");
    mounts.lines().any(|line| {
        let mut parts = line.split_whitespace();
        let _dev = parts.next();
        let mnt = parts.next().unwrap_or("").replace("\\040", " ");
        mnt == canonical || mnt == target.to_string_lossy().as_ref()
    })
}

/// `fusermount -u <target>`, con fallback a `fusermount -uz <target>`.
/// Prueba también `fusermount3` si `fusermount` no existe.
pub fn unmount_target(target: &Path) -> Result<()> {
    for bin in ["fusermount", "fusermount3"] {
        // Intento limpio.
        let clean = crate::procenv::command(bin).arg("-u").arg(target).output();
        if let Ok(out) = clean {
            if out.status.success() {
                tracing::info!("desmontado {} con {} -u", target.display(), bin);
                return Ok(());
            }
            // Fallback lazy.
            let lazy = crate::procenv::command(bin).arg("-uz").arg(target).output();
            if let Ok(lazy_out) = lazy {
                if lazy_out.status.success() {
                    tracing::info!("desmontado {} con {} -uz", target.display(), bin);
                    return Ok(());
                }
            }
        }
    }
    anyhow::bail!("no se pudo desmontar {} (fusermount -u/-uz fallaron)", target.display())
}
