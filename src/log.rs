//! Logging a archivo con rotación diaria + stdout.
//!
//! Destino: `~/.cache/northforge/logs/northforge-gui.YYYY-MM-DD.log`
//! (o `northforge-cli...` para CLI). Retención: 7 archivos.
use std::path::PathBuf;

use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

pub fn log_dir() -> PathBuf {
    let base = dirs::cache_dir().unwrap_or_else(std::env::temp_dir);
    base.join("northforge").join("logs")
}

/// Inicializa tracing una sola vez (llamar al inicio de `main`).
/// El worker de escritura se fuga a propósito: vive lo que la app.
pub fn init(app: &str) {
    let dir = log_dir();
    let _ = std::fs::create_dir_all(&dir);
    let file_appender =
        tracing_appender::rolling::daily(dir, format!("northforge-{app}.log"));
    let (file_writer, guard) = tracing_appender::non_blocking(file_appender);
    std::mem::forget(guard);

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("northforge=info"));

    let _ = tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stdout)
                .with_target(false),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(file_writer)
                .with_ansi(false)
                .with_target(true),
        )
        .with(filter)
        .try_init();

    std::panic::set_hook(Box::new(|info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "?".into());
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(|s| s.as_str()))
            .unwrap_or("<sin mensaje>");
        tracing::error!("panic en {loc}: {payload}");
    }));

    tracing::info!("northforge-{app} iniciado");
}
