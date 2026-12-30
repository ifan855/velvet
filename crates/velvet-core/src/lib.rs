//! Velvet core: an embeddable HTML/CSS rendering engine built as a GUI toolkit.
//!
//! Pipeline: HTML5 parse (`html5ever`) → cascade (subset style engine) →
//! layout (`taffy`: block/flex/grid + parley-measured text) → paint (`vello` on wgpu).
//! Animations/transitions run through a single restyle chokepoint so any style change
//! (hover state, class change, media flip, future JS) animates per the CSS spec.

pub mod anim;
pub mod css;
pub mod decl;
pub mod dom;
pub mod engine;
pub mod html;
pub mod layout;
pub mod paint;
pub mod style;
pub mod text;
pub mod ua;
pub mod values;

pub use engine::{Document, UiEvent};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Frame interval (seconds) the embedders should render at while a document
/// is animating, resolved once from `VELVET_MAX_FPS` (clamped to 10..=120,
/// default 60).
///
/// CSS animations do not benefit from pushing 90-120 fps: the extra frames
/// cost GPU/battery on phones and can surface as tearing artifacts when the
/// compositor resizes the app surface (e.g. closing the notification panel).
/// Both backends pump at this rate while animations run and block on events
/// when the document is idle.
pub fn frame_interval_secs() -> f64 {
    use std::sync::OnceLock;
    static FPS: OnceLock<f64> = OnceLock::new();
    *FPS.get_or_init(|| {
        let fps = std::env::var("VELVET_MAX_FPS")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .unwrap_or(60.0)
            .clamp(10.0, 120.0);
        1.0 / fps
    })
}
