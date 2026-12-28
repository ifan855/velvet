//! Debug harness (dev-only): renders a page headless to a PNG.
//! Env: MINI_CARD=1, NO_ANIM=1, OUT=/tmp/hero_test.png

use velvet_core::Document;
use wgpu::util::DeviceExt;

fn render_png(doc: &mut Document, w: u32, h: u32, path: &str) {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: None,
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        experimental_features: wgpu::ExperimentalFeatures::default(),
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
    }))
    .unwrap();
    let mut renderer = vello::Renderer::new(
        &device,
        vello::RendererOptions {
            use_cpu: false,
            antialiasing_support: vello::AaSupport::all(),
            num_init_threads: None,
            pipeline_cache: None,
        },
    )
    .unwrap();
    let mut scene = vello::Scene::new();
    doc.render(&mut scene);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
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
        base_color: peniko::Color::from_rgba8(25, 25, 35, 255),
        width: w,
        height: h,
        antialiasing_method: vello::AaConfig::Area,
    };
    renderer
        .render_to_texture(&device, &queue, &scene, &view, &params)
        .unwrap();
    let bpr = (w * 4).div_ceil(256) * 256;
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (bpr * h) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    enc.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bpr),
                rows_per_image: None,
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    pollster::block_on(async {
        slice.map_async(wgpu::MapMode::Read, |_| {});
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .unwrap();
    });
    let data = slice.get_mapped_range().unwrap().to_vec();
    buf.unmap();
    let mut px = Vec::new();
    for row in 0..h {
        let s = (row * bpr) as usize;
        px.extend_from_slice(&data[s..s + (w * 4) as usize]);
    }
    image::RgbaImage::from_raw(w, h, px)
        .unwrap()
        .save(path)
        .unwrap();
    println!("saved {}", path);
}

fn main() {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let mut doc = Document::new();
    for w in [400usize, 500, 600, 700] {
        let p = format!("{}/assets/fonts/Inter-latin-{}-normal.ttf", manifest, w);
        let bytes = std::fs::read(&p).unwrap();
        doc.register_font_as(bytes.clone(), "Inter", Some(w as f32));
        doc.register_font_as(bytes, "sans-serif", Some(w as f32));
    }
    doc.set_viewport(1024.0, 640.0, 1.0);
    let html: String = if std::env::var("MINI_CARD").is_ok() {
        r#"<html><head><style>
        body { display: flex; align-items: center; justify-content: center; background: oklch(0.2 0.02 260); }
        .card { padding: 40px; border-radius: 24px; background: oklch(0.99 0.01 260 / 10%); box-shadow: 0 30px 80px oklch(0 0 0 / 45%); }
        h1 { color: oklch(0.95 0.01 260); font-size: 64px; }
        </style></head><body><div class="card"><h1>velvet</h1></div></body></html>"#.to_string()
    } else {
        let mut h = std::fs::read_to_string(format!("{}/assets/demo/hero.html", manifest)).unwrap();
        if std::env::var("NO_ANIM").is_ok() {
            while let Some(i) = h.find("animation:") {
                let rest = &h[i..];
                let end = rest.find(';').map(|p| i + p + 1).unwrap_or(h.len());
                h.replace_range(i..end, "animation: none;");
            }
        }
        h
    };
    doc.set_html(&html);
    doc.tick(10.0);
    let out = std::env::var("OUT").unwrap_or("/tmp/hero_test.png".into());
    render_png(&mut doc, 1024, 640, &out);
    for (o, x, y, w2, h2) in doc.paragraph_debug() {
        println!(
            "para owner={} {:.0},{:.0} {:.0}x{:.0}",
            doc.dom.node(o).tag(),
            x,
            y,
            w2,
            h2
        );
    }
}
