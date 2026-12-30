//! Golden-image rendering tests: run the full engine headless on the GPU
//! (lavapipe in CI) and compare against committed PNGs with a small tolerance.
//! If a golden is missing, it is written from the current render (bootstrap).

use velvet_core::css::Origin;
use velvet_core::Document;
use wgpu::util::DeviceExt;

const VIEWPORT: (f32, f32) = (1024.0, 640.0);
const TOLERANCE: u8 = 9;

fn load_font(doc: &mut Document, weight: usize) {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let p = std::path::Path::new(manifest)
        .join("assets/fonts")
        .join(format!("Inter-latin-{}-normal.ttf", weight));
    let bytes = std::fs::read(p).expect("font asset");
    doc.register_font_as(bytes.clone(), "Inter", Some(weight as f32));
    // Generic families resolve to the bundled Inter so UA defaults render.
    doc.register_font_as(bytes.clone(), "sans-serif", Some(weight as f32));
    doc.register_font_as(bytes, "system-ui", Some(weight as f32));
}

fn load_demo(name: &str) -> String {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let p = std::path::Path::new(manifest)
        .join("assets/demo")
        .join(format!("{}.html", name));
    String::from_utf8(std::fs::read(p).expect("demo asset")).unwrap()
}

fn make_document(name: &str, dark: bool) -> Document {
    let mut doc = Document::new();
    for w in [400usize, 500, 600, 700] {
        load_font(&mut doc, w);
    }
    doc.set_theme(dark);
    doc.set_viewport(VIEWPORT.0, VIEWPORT.1, 1.0);
    let html = load_demo(name);
    // Extract author <style> block: our mini engine reads stylesheets, not the
    // style element — load it as an author sheet (like the real embedder API).
    if let Some(style) = extract_style(&html) {
        doc.set_stylesheet(Origin::Author, &style);
    }
    let body = strip_style(&html);
    doc.set_html(&body);
    doc
}

fn extract_style(html: &str) -> Option<String> {
    let start = html.find("<style>")? + "<style>".len();
    let end = html.find("</style>")?;
    Some(html[start..end].to_string())
}

fn strip_style(html: &str) -> String {
    match (html.find("<style>"), html.find("</style>")) {
        (Some(s), Some(e)) => format!("{}{}", &html[..s], &html[e + "</style>".len()..]),
        _ => html.to_string(),
    }
}

/// Render a scene to RGBA8 bytes via wgpu (offscreen; lavapipe-compatible).
fn render_to_png(doc: &mut Document, w: u32, h: u32) -> Vec<u8> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .expect("gpu adapter (lavapipe works: apt install mesa-vulkan-drivers)");
    // Clamp limits to the adapter: low-end GPUs report 4096 texture dims
    // while wgpu's defaults request 8192, which fails device creation.
    let limits = wgpu::Limits::default().or_worse_values_from(&adapter.limits());
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("velvet-golden"),
        required_features: wgpu::Features::empty(),
        required_limits: limits,
        experimental_features: wgpu::ExperimentalFeatures::default(),
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
    }))
    .expect("device");

    let mut renderer = vello::Renderer::new(
        &device,
        vello::RendererOptions {
            use_cpu: false,
            antialiasing_support: vello::AaSupport::all(),
            num_init_threads: None,
            pipeline_cache: None,
        },
    )
    .expect("vello renderer");

    // Start the animation clock, then settle: a single tick at t=10 would
    // START the entrance animations at that instant and evaluate them at
    // elapsed 0 (fill-mode `both` pins the from-frame, opacity 0) — the
    // committed goldens used to render the page without its animated card.
    doc.tick(0.0);
    doc.tick(10.0);
    let mut scene = vello::Scene::new();
    doc.render(&mut scene);

    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("target"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::STORAGE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let params = vello::RenderParams {
        base_color: peniko::Color::from_rgba8(255, 255, 255, 255),
        width: w,
        height: h,
        antialiasing_method: vello::AaConfig::Area,
    };
    renderer
        .render_to_texture(&device, &queue, &scene, &view, &params)
        .expect("render");

    // Read back.
    let bytes_per_row = (w * 4).div_ceil(256) * 256;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: (bytes_per_row * h) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: None,
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    pollster::block_on(async {
        slice.map_async(wgpu::MapMode::Read, |_| {});
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .expect("poll");
    });
    let data = slice.get_mapped_range().expect("map").to_vec();
    buffer.unmap();

    // Strip row padding, gamma-flatten to PNG.
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for row in 0..h {
        let start = (row * bytes_per_row) as usize;
        pixels.extend_from_slice(&data[start..start + (w * 4) as usize]);
    }
    image::RgbaImage::from_raw(w, h, pixels)
        .expect("image")
        .into_raw()
}

fn golden_path(name: &str) -> std::path::PathBuf {
    let manifest = env!("CARGO_MANIFEST_DIR");
    std::path::Path::new(manifest)
        .join("tests/golden")
        .join(format!("{}.png", name))
}

fn compare(name: &str, rendered: &[u8], w: u32, h: u32) {
    let path = golden_path(name);
    // GOLDEN_UPDATE=1 regenerates the committed goldens from the current
    // render (used by the `golden-regen` workflow after intentional visual
    // changes; commit the updated PNGs together with the change).
    if std::env::var("GOLDEN_UPDATE").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let img = image::RgbaImage::from_raw(w, h, rendered.to_vec()).expect("png");
        img.save(&path).expect("save golden");
        eprintln!("golden updated: {}", path.display());
        return;
    }
    match std::fs::read(&path) {
        Ok(golden) => {
            let expected = image::load_from_memory(&golden)
                .expect("golden png")
                .into_rgba8()
                .into_raw();
            assert_eq!(expected.len(), rendered.len(), "{}: size mismatch", name);
            let mut worst = 0u8;
            let mut bad_pixels = 0usize;
            for (a, b) in expected.iter().zip(rendered.iter()) {
                let d = a.abs_diff(*b);
                if d > worst {
                    worst = d;
                }
                if d > TOLERANCE {
                    bad_pixels += 1;
                }
            }
            let total = (w * h * 4) as usize;
            let frac = bad_pixels as f64 / total as f64;
            assert!(
                frac < 0.02,
                "{}: {}% pixels exceed tolerance (worst diff {})",
                name,
                frac * 100.0,
                worst
            );
        }
        Err(_) => {
            // Bootstrap: write the golden for the first run.
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let img = image::RgbaImage::from_raw(w, h, rendered.to_vec()).expect("png");
            img.save(&path).expect("save golden");
            eprintln!("golden written (bootstrap): {}", path.display());
        }
    }
}

#[test]
fn hero_matches_golden() {
    let mut doc = make_document("hero", true);
    let png = render_to_png(&mut doc, VIEWPORT.0 as u32, VIEWPORT.1 as u32);
    compare("hero", &png, VIEWPORT.0 as u32, VIEWPORT.1 as u32);
}

#[test]
fn cards_matches_golden() {
    let mut doc = make_document("cards", false);
    let png = render_to_png(&mut doc, VIEWPORT.0 as u32, VIEWPORT.1 as u32);
    compare("cards", &png, VIEWPORT.0 as u32, VIEWPORT.1 as u32);
}

#[test]
fn controls_matches_golden() {
    let mut doc = make_document("controls", true);
    let png = render_to_png(&mut doc, VIEWPORT.0 as u32, VIEWPORT.1 as u32);
    compare("controls", &png, VIEWPORT.0 as u32, VIEWPORT.1 as u32);
}
