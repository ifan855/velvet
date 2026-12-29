//! velvet-demo: runs one of the bundled demo pages in a real SDL3 window.
//!
//! Usage: cargo run -p velvet --bin velvet-demo [hero|cards|controls]

use velvet::{demo_asset, run_window_with_events, Document, WindowConfig};

fn main() -> Result<(), String> {
    env_logger::init();
    let which = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "hero".to_string());
    let html_name = match which.as_str() {
        "hero" | "cards" | "controls" => format!("demo/{}.html", which),
        other => {
            if other.ends_with(".html") {
                format!("demo/{}", other)
            } else {
                return Err(format!("unknown demo: {} (hero|cards|controls)", other));
            }
        }
    };
    let html =
        demo_asset(&html_name).ok_or_else(|| format!("missing demo asset: {}", html_name))?;
    let html = String::from_utf8_lossy(&html).to_string();

    let dark = !html.contains("data-theme=\"light\"");

    let config = WindowConfig {
        title: format!("velvet — {}", which),
        width: 1024,
        height: 640,
        html,
        dark,
    };

    // Font registration happens through a Document hook: the backend creates
    // the Document internally, so we register fonts on the first frame.
    // Assets resolve through demo_asset (portable: packaged layout, cwd, or
    // the source tree).
    let mut fonts_done = false;
    run_window_with_events(config, |doc: &mut Document, events, _delta| {
        if !fonts_done {
            for w in [400usize, 500, 600, 700] {
                let p = format!("fonts/Inter-latin-{}-normal.ttf", w);
                if let Some(bytes) = demo_asset(&p) {
                    doc.register_font_as(bytes, "Inter", Some(w as f32));
                }
            }
            // Generic families map to the bundled Inter for demo parity.
            for name in ["sans-serif", "system-ui", "monospace"] {
                let p = "fonts/Inter-latin-400-normal.ttf";
                if let Some(bytes) = demo_asset(p) {
                    doc.register_font_as(bytes, name, Some(400.0));
                }
            }
            doc.asset_loader = Some(Box::new(move |src: &str| {
                let rel = src.trim_start_matches("./");
                demo_asset(&format!("demo/{rel}"))
            }));
            fonts_done = true;
            doc.tick(0.0);
        }
        for ev in events {
            match ev {
                velvet::UiEvent::Click { id, classes, .. } => {
                    log::info!("click: id={:?} classes={:?}", id, classes);
                }
                other => log::info!("event: {:?}", other),
            }
        }
    })
}
