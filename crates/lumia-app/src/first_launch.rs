use std::collections::BTreeSet;

use crate::shell;
use crate::util::private_cache_subdir;

pub(crate) fn run_windows_first_launch_checks() {
    ensure_file_associations_on_first_launch();
    ensure_svg_thumbnail_handler();
}

fn ensure_file_associations_on_first_launch() {
    match shell::query_file_associations() {
        Ok(snapshot) if snapshot.configured => {}
        _ => {
            let extensions = lumia_core::supported_image_extensions()
                .iter()
                .map(|ext| (*ext).to_string())
                .collect::<BTreeSet<_>>();
            if let Err(err) = shell::apply_file_associations(&extensions) {
                log_windows_error("first_launch_file_associations", &err);
            }
        }
    }
}

fn ensure_svg_thumbnail_handler() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(exe_dir) = exe.parent() else {
        return;
    };
    if shell::svg_thumbnail_handler_configured() {
        return;
    }
    // Only register when the provider DLL actually ships next to the app; a
    // bare executable (or a stripped portable copy) is not the right time to
    // point Explorer at a missing server.
    if !exe_dir.join("lumia_svg_thumbnail.dll").is_file() {
        return;
    }
    if let Err(err) = shell::register_svg_thumbnail_handler() {
        log_windows_error("first_launch_svg_thumbnail_handler", &err);
    }
}

fn log_windows_error(context: &str, error: &anyhow::Error) {
    let message = format!("[{context}] {error}\n");
    let dir = private_cache_subdir("logs");
    let _ = std::fs::write(dir.join("debug.log"), message);
}
