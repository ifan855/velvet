//! Velvet: embeddable HTML/CSS rendering engine as a GUI toolkit.
//!
//! This crate is the embedder facade: re-exports the core engine and the
//! SDL3 backend, plus asset-loading helpers for bundled demos.

pub use velvet_backend_sdl3::{run_window, run_window_with, run_window_with_events, WindowConfig};
pub use velvet_core::{Document, UiEvent, VERSION as ENGINE_VERSION};

/// Load an asset bundled with the demo binary (crates/velvet/assets/...).
///
/// Resolution order: an `assets/` directory next to the executable (how the
/// packaged Linux artifact ships), then the current working directory, then
/// the source tree (plain `cargo run` inside the repo).
pub fn demo_asset(path: &str) -> Option<Vec<u8>> {
    let rel = std::path::Path::new("assets").join(path);
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if let Ok(bytes) = std::fs::read(dir.join(&rel)) {
                return Some(bytes);
            }
        }
    }
    if let Ok(bytes) = std::fs::read(&rel) {
        return Some(bytes);
    }
    let manifest = env!("CARGO_MANIFEST_DIR");
    let full = std::path::Path::new(manifest).join("assets").join(path);
    std::fs::read(full).ok()
}
