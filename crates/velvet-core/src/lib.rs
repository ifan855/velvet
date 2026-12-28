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
