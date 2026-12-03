// SPDX-License-Identifier: GPL-3.0-only

//! Logs go to stderr and to `~/.local/state/postnova/postnova.log`
//! (the previous run's log is kept as `postnova.log.1`).
//!
//! Verbosity:
//! - default: info for Postnova, warnings for libraries;
//! - `POSTNOVA_DEBUG=1`: debug for Postnova;
//! - `RUST_LOG=...`: full control, overrides both.
//!
//! Passwords and message contents are never logged.

use std::fs::File;
use std::path::PathBuf;
use std::sync::Mutex;

use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, fmt};

pub fn init() -> Option<PathBuf> {
    // html5ever warns "foster parenting not implemented" for every stray
    // node in a table (common in newsletters) although it does handle them.
    let default = if std::env::var_os("POSTNOVA_DEBUG").is_some_and(|v| v != "0") {
        "warn,vello_common=error,html5ever=error,cosmic_ext_postnova=debug,mail_core=debug,mail_render=debug"
    } else {
        "warn,vello_common=error,html5ever=error,cosmic_ext_postnova=info,mail_core=info,mail_render=info"
    };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));

    let path = log_path();
    let file = path.as_ref().and_then(|p| {
        let _ = std::fs::rename(p, p.with_extension("log.1"));
        File::create(p).ok()
    });
    let file_layer = file.map(|f| fmt::layer().with_ansi(false).with_writer(Mutex::new(f)));

    tracing_subscriber::registry()
        .with(filter)
        .with(fmt::layer().with_writer(std::io::stderr))
        .with(file_layer)
        .init();
    path
}

fn log_path() -> Option<PathBuf> {
    let dir = dirs::state_dir().or_else(dirs::cache_dir)?.join("postnova");
    std::fs::create_dir_all(&dir).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Some(dir.join("postnova.log"))
}
