//! Headless page renderer for debugging: loads an HTML file, renders one
//! frame with wgpu (lavapipe works), writes a PNG.
//!
//! Usage:
//! ```text
//! cargo run -p velvet --example render_page -- page.html --w 360 --h 780 --out out.png
//! ```
//!
//! Optional flags simulate the input paths the backends drive:
//! `--settle <s>` advances the animation clock, `--scroll-x/y <px>` scroll the
//! page root, `--hover <x,y>` / `--tap <x,y>` / `--press <x,y>` inject pointer
//! events (CSS px), `--font <path>[@<weight>]` registers extra fonts.
//!
//! The example is a debugging aid and is not exercised by CI beyond
//! compilation; the golden tests remain the pixel-level contract.

use std::path::PathBuf;

use velvet_core::Document;

fn main() {
    env_logger::init();
    let mut args = std::env::args().skip(1);
    let page = args.next().expect("usage: render_page <page.html> [flags]");

    let mut w = 360.0f32;
    let mut h = 780.0f32;
    let mut dpr = 1.0f32;
    let mut dark: Option<bool> = None;
    let mut out = PathBuf::from("render.png");
    let mut settle = 0.0f64;
    let mut scroll_x = 0.0f32;
    let mut scroll_y = 0.0f32;
    let mut hover: Option<(f32, f32)> = None;
    let mut tap: Option<(f32, f32)> = None;
    let mut press: Option<(f32, f32)> = None;
    let mut fonts: Vec<String> = Vec::new();

    while let Some(flag) = args.next() {
        let mut take = || args.next().expect("flag needs a value");
        match flag.as_str() {
            "--w" => w = take().parse().unwrap(),
            "--h" => h = take().parse().unwrap(),
            "--dpr" => dpr = take().parse().unwrap(),
            "--dark" => dark = Some(true),
            "--light" => dark = Some(false),
            "--out" => out = PathBuf::from(take()),
            "--settle" => settle = take().parse().unwrap(),
            "--scroll-x" => scroll_x = take().parse().unwrap(),
            "--scroll-y" => scroll_y = take().parse().unwrap(),
            "--hover" => hover = Some(parse_xy(&take())),
            "--tap" => tap = Some(parse_xy(&take())),
            "--press" => press = Some(parse_xy(&take())),
            "--font" => fonts.push(take()),
            other => panic!("unknown flag {other}"),
        }
    }

    let html = String::from_utf8(std::fs::read(&page).expect("page file")).unwrap();
    let dark = dark.unwrap_or_else(|| !html.contains("data-theme=\"light\""));

    let mut doc = Document::new();
    // Bundled Inter as the default family (same mapping as the demo binaries).
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for weight in [400usize, 500, 600, 700] {
        let p = manifest
            .join("assets/fonts/Inter-latin-{}-normal.ttf".replace("{}", &weight.to_string()));
        if let Ok(bytes) = std::fs::read(&p) {
            doc.register_font_as(bytes.clone(), "Inter", Some(weight as f32));
            if weight == 400 {
                doc.register_font_as(bytes.clone(), "sans-serif", Some(400.0));
                doc.register_font_as(bytes.clone(), "system-ui", Some(400.0));
                doc.register_font_as(bytes.clone(), "monospace", Some(400.0));
            }
        }
    }
    for f in &fonts {
        let (path, weight) = match f.split_once('@') {
            Some((p, w)) => (p, w.parse::<f32>().unwrap_or(400.0)),
            None => (f.as_str(), 400.0),
        };
        if let Ok(bytes) = std::fs::read(path) {
            doc.register_font_as(bytes, "DebugFont", Some(weight));
        }
    }
    let html_path = page.clone();
    doc.asset_loader = Some(Box::new(move |src: &str| {
        let rel = src.trim_start_matches("./");
        let base = PathBuf::from(&html_path)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default();
        std::fs::read(base.join(rel)).ok()
    }));

    doc.set_theme(dark);
    doc.set_viewport(w, h, dpr);
    doc.set_html(&html);
    doc.tick(0.0);
    // Force the first layout so scroll offsets have geometry to clamp against
    // (real embedders tick continuously before any input arrives).
    doc.render(&mut vello::Scene::new());

    if let Some((x, y)) = hover {
        doc.pointer_move(x, y);
        doc.tick(0.05);
    }
    if let Some((x, y)) = press {
        doc.pointer_move(x, y);
        doc.pointer_down(x, y);
        doc.tick(0.10);
    }
    if let Some((x, y)) = tap {
        doc.pointer_move(x, y);
        doc.pointer_down(x, y);
        doc.tick(0.10);
        doc.pointer_up(x, y);
        doc.tick(0.15);
    }
    // One wheel-style scroll at the viewport center: `scroll` walks up from
    // the hit to the innermost scrollable (the page root is the fallback).
    // Calling scroll_root first as well applied the offset TWICE (a
    // --scroll-y 200 rendered the page at 400).
    if scroll_x != 0.0 || scroll_y != 0.0 {
        let moved = doc.scroll(w / 2.0, h / 2.0, scroll_x, scroll_y);
        if std::env::var("VELVET_DEBUG_SCROLL").is_ok() {
            eprintln!("debug: scroll at ({}, {}) moved={moved}", w / 2.0, h / 2.0);
        }
    }
    if std::env::var("VELVET_DEBUG_SCROLL").is_ok() {
        eprintln!(
            "debug: root scrollable {}x{}",
            doc.render_debug_layout().root_content_width,
            doc.render_debug_layout().root_content_height
        );
    }

    if std::env::var("VELVET_DEBUG_SCROLL").is_ok() {
        eprintln!(
            "debug: root scroll offset = {:?}",
            doc.scroll_offset_of(doc.root_node())
        );
    }
    doc.tick(settle);
    let mut scene = vello::Scene::new();
    doc.render(&mut scene);

    let (pw, ph) = ((w * dpr).round() as u32, (h * dpr).round() as u32);
    let scaled = if dpr != 1.0 {
        let mut s = vello::Scene::new();
        s.append(&scene, Some(peniko::kurbo::Affine::scale(dpr as f64)));
        s
    } else {
        scene
    };

    let png = render_png(&scaled, pw, ph);
    std::fs::write(&out, png).expect("write png");
    eprintln!("wrote {} ({}x{} @dpr {})", out.display(), pw, ph, dpr);
}

fn parse_xy(s: &str) -> (f32, f32) {
    let (x, y) = s.split_once(',').expect("x,y");
    (x.trim().parse().unwrap(), y.trim().parse().unwrap())
}

/// Render a scene to PNG bytes offscreen (software Vulkan / lavapipe works).
fn render_png(scene: &vello::Scene, w: u32, h: u32) -> Vec<u8> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .expect("gpu adapter (lavapipe works: install mesa-vulkan-drivers)");
    let limits = wgpu::Limits::default().or_worse_values_from(&adapter.limits());
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("velvet-render-page"),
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
            antialiasing_support: vello::AaSupport::area_only(),
            num_init_threads: None,
            pipeline_cache: None,
        },
    )
    .expect("vello renderer");

    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("target"),
        size: wgpu::Extent3d {
            width: w.max(1),
            height: h.max(1),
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
        width: w.max(1),
        height: h.max(1),
        antialiasing_method: vello::AaConfig::Area,
    };
    renderer
        .render_to_texture(&device, &queue, scene, &view, &params)
        .expect("render");

    let bytes_per_row = (w * 4).div_ceil(256) * 256;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: (bytes_per_row * h.max(1)) as u64,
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
            width: w.max(1),
            height: h.max(1),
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

    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for row in 0..h {
        let start = (row * bytes_per_row) as usize;
        pixels.extend_from_slice(&data[start..start + (w * 4) as usize]);
    }
    let img = image::RgbaImage::from_raw(w.max(1), h.max(1), pixels).expect("image");
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode png");
    out
}
