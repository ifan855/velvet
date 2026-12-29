//! SDL-free Android GUI backend: the engine runs inside a plain
//! `android.app.NativeActivity` — **zero Java, zero Gradle**. The APK is
//! packaged by `scripts/package-apk.sh` (aapt2 + zipalign + apksigner) from
//! this cdylib plus the bundled assets.
//!
//! Frame loop: android-activity's `poll_events` pumps lifecycle + input;
//! each idle frame renders the engine through wgpu (Vulkan, GLES fallback)
//! onto the `ANativeWindow`. Vello rasterizes through compute shaders, so
//! frames go into an intermediate storage-bound texture and are then blitted
//! onto the surface (swapchain images can't take a storage binding on most
//! devices — see `create_target`). Touch input maps to pointer_down/up/move;
//! taps emulate hover like mobile Chrome. Demo content (HTML + fonts) loads
//! from APK assets via the NDK AssetManager.

#[cfg(target_os = "android")]
mod android {
    use android_activity::input::{InputEvent, MotionAction};
    use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
    use raw_window_handle::{AndroidDisplayHandle, HasWindowHandle, RawDisplayHandle};
    use std::time::Duration;
    use velvet_core::Document;

    const DEMO_HTML: &str = "demo/hero.html";

    fn load_asset(app: &AndroidApp, path: &str) -> Option<Vec<u8>> {
        let am = app.asset_manager();
        let cpath = std::ffi::CString::new(path).ok()?;
        let mut asset = am.open(&cpath)?;
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut asset, &mut bytes).ok()?;
        Some(bytes)
    }

    /// Register fonts + demo content from APK assets.
    fn setup_document(app: &AndroidApp, doc: &mut Document, dpr: f32, w: u32, h: u32) {
        // Fonts: Inter 400..700 mapped to generic families too.
        for weight in [400usize, 500, 600, 700] {
            let p = format!("fonts/Inter-latin-{}-normal.ttf", weight);
            if let Some(bytes) = load_asset(app, &p) {
                doc.register_font_as(bytes.clone(), "Inter", Some(weight as f32));
                if weight == 400 {
                    doc.register_font_as(bytes.clone(), "sans-serif", Some(400.0));
                    doc.register_font_as(bytes, "system-ui", Some(400.0));
                }
            }
        }
        let app_for_loader = app.clone();
        doc.asset_loader = Some(Box::new(move |src: &str| {
            let rel = src.trim_start_matches("./");
            load_asset(&app_for_loader, rel)
        }));
        if let Some(bytes) = load_asset(app, DEMO_HTML) {
            let html = String::from_utf8_lossy(&bytes).to_string();
            let dark = !html.contains("data-theme=\"light\"");
            doc.set_theme(dark);
            doc.set_viewport(w as f32, h as f32, dpr);
            doc.set_html(&html);
        }
        doc.tick(0.0);
    }

    struct Gfx {
        device: wgpu::Device,
        queue: wgpu::Queue,
        surface: wgpu::Surface<'static>,
        renderer: vello::Renderer,
        blitter: wgpu::util::TextureBlitter,
        format: wgpu::TextureFormat,
        size: (u32, u32),
        /// Intermediate texture Vello rasterizes into; blitted onto the
        /// surface each frame (see `create_target`).
        target: wgpu::Texture,
        target_view: wgpu::TextureView,
    }

    /// Vello's `fine` stage writes its output through a compute shader bound
    /// to a **write-only storage texture** — a usage swapchain images cannot
    /// carry on most devices (Android drivers rarely expose
    /// `VK_IMAGE_USAGE_STORAGE` on swapchain images, and bind-group creation
    /// fails validation, panicking via wgpu's uncaptured-error path). So we
    /// render into this intermediate `Rgba8Unorm` texture (the storage format
    /// Vello binds) and blit it onto the surface — the same pattern vello's
    /// own `RenderContext` uses. Vello emits display-encoded pixels, so the
    /// blit must go onto a **non-sRGB** surface or the store would re-encode
    /// them.
    fn create_target(
        device: &wgpu::Device,
        size: (u32, u32),
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("velvet-vello-target"),
            size: wgpu::Extent3d {
                width: size.0.max(1),
                height: size.1.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    /// Apply a new window size: recreate the intermediate target and
    /// reconfigure the surface.
    fn resize_gfx(g: &mut Gfx, w: u32, h: u32) {
        let size = (w.max(1), h.max(1));
        if size != g.size {
            g.size = size;
            let (target, target_view) = create_target(&g.device, size);
            g.target = target;
            g.target_view = target_view;
            configure(g);
        }
    }

    fn create_gfx<W: HasWindowHandle>(window: &W, win_w: u32, win_h: u32) -> Result<Gfx, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let raw_window_handle = window.window_handle().map_err(|e| e.to_string())?.as_raw();
        let raw_display_handle = RawDisplayHandle::Android(AndroidDisplayHandle::new());
        let surface = unsafe {
            instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(raw_display_handle),
                    raw_window_handle,
                })
                .map_err(|e| e.to_string())?
        };
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|e| e.to_string())?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("velvet-android"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            experimental_features: wgpu::ExperimentalFeatures::default(),
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| e.to_string())?;
        let caps = surface.get_capabilities(&adapter);
        // Non-sRGB 8-bit formats only (see `create_target` for why): the blit
        // stores Vello's display-encoded pixels verbatim, so an sRGB surface
        // would double-encode them.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| {
                matches!(
                    f,
                    wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
                )
            })
            .ok_or_else(|| "no non-sRGB 8-bit surface format offered".to_string())?;
        let size = (win_w.max(1), win_h.max(1));
        let renderer = vello::Renderer::new(
            &device,
            vello::RendererOptions {
                use_cpu: false,
                antialiasing_support: vello::AaSupport::all(),
                num_init_threads: None,
                pipeline_cache: None,
            },
        )
        .map_err(|e| e.to_string())?;
        let (target, target_view) = create_target(&device, size);
        let blitter = wgpu::util::TextureBlitter::new(&device, format);
        Ok(Gfx {
            device,
            queue,
            surface,
            renderer,
            blitter,
            format,
            size,
            target,
            target_view,
        })
    }

    fn configure(gfx: &Gfx) {
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: gfx.format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: gfx.size.0.max(1),
            height: gfx.size.1.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        gfx.surface.configure(&gfx.device, &config);
    }

    pub fn run(app: AndroidApp) {
        let mut doc: Option<Document> = None;
        let mut gfx: Option<Gfx> = None;
        let mut dpr = 1.0f32;
        let mut scene = vello::Scene::new();
        let start = std::time::Instant::now();
        let mut need_setup = true;
        let mut setup_failures = 0u32;
        let mut destroyed = false;

        loop {
            // Frame pump: poll lifecycle/input with a small timeout; render
            // whenever the window is alive.
            let mut input_batch: Vec<(MotionAction, f32, f32)> = Vec::new();
            app.poll_events(Some(Duration::from_millis(8)), |event| match event {
                PollEvent::Main(MainEvent::InitWindow { .. }) => {
                    need_setup = true;
                }
                PollEvent::Main(MainEvent::WindowResized { .. })
                | PollEvent::Main(MainEvent::RedrawNeeded { .. }) => {
                    if let Some(g) = gfx.as_mut() {
                        if let Some(w) = app.native_window() {
                            resize_gfx(g, w.width().max(1) as u32, w.height().max(1) as u32);
                        }
                        if let Some(doc) = doc.as_mut() {
                            doc.set_viewport(g.size.0 as f32, g.size.1 as f32, dpr);
                        }
                    }
                }
                PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                    gfx = None;
                }
                PollEvent::Main(MainEvent::Destroy) => {
                    // The Activity is going away; android_main must return so
                    // the process can shut down cleanly (a later Activity
                    // instance gets a fresh android_main call).
                    destroyed = true;
                }
                PollEvent::Main(MainEvent::InputAvailable) => {
                    let mut iter = match app.input_events_iter() {
                        Ok(it) => it,
                        Err(_) => return,
                    };
                    loop {
                        let mut handled = false;
                        let more = iter.next(|e| match e {
                            InputEvent::MotionEvent(m) => {
                                let action = m.action();
                                if m.pointer_count() > 0 {
                                    let p = m.pointer_at_index(0);
                                    input_batch.push((action, p.x(), p.y()));
                                }
                                handled = true;
                                InputStatus::Handled
                            }
                            InputEvent::KeyEvent(_) => InputStatus::Unhandled,
                            _ => InputStatus::Unhandled,
                        });
                        if !more {
                            break;
                        }
                        let _ = handled;
                    }
                }
                _ => {}
            });
            if destroyed {
                break;
            }

            // Lazily create GPU + document once a native window exists.
            if need_setup {
                if let Some(window) = app.native_window() {
                    let (ww, wh) = (window.width().max(1) as u32, window.height().max(1) as u32);
                    match create_gfx(&window, ww, wh) {
                        Ok(g) => {
                            dpr = app
                                .config()
                                .density()
                                .map(|d| d as f32 / 160.0)
                                .unwrap_or(1.0)
                                .max(1.0);
                            let mut d = Document::new();
                            setup_document(&app, &mut d, dpr, g.size.0, g.size.1);
                            doc = Some(d);
                            gfx = Some(g);
                            need_setup = false;
                            setup_failures = 0;
                        }
                        Err(err) => {
                            // Usually transient (adapter/GPU not ready yet):
                            // retry next frame, but surface failures in
                            // logcat so permanent breakage is diagnosable.
                            setup_failures += 1;
                            if setup_failures == 1 || setup_failures % 120 == 0 {
                                log::error!("GPU init failed (attempt {setup_failures}): {err}");
                            }
                            std::thread::sleep(Duration::from_millis(16));
                            continue;
                        }
                    }
                }
            }

            // Input batch → engine pointer events (touch → hover emulation).
            if let Some(doc) = doc.as_mut() {
                for (action, x, y) in input_batch.drain(..) {
                    match action {
                        MotionAction::Down => {
                            doc.pointer_move(x, y);
                            doc.pointer_down(x, y);
                        }
                        MotionAction::Up | MotionAction::Cancel => {
                            doc.pointer_move(x, y);
                            let _ = doc.pointer_up(x, y);
                        }
                        MotionAction::Move | MotionAction::HoverMove => {
                            doc.pointer_move(x, y);
                        }
                        _ => {}
                    }
                }
            }

            // Tick + render.
            let now = start.elapsed().as_secs_f64();
            if let (Some(doc), Some(g)) = (doc.as_mut(), gfx.as_mut()) {
                let needs_repaint = doc.tick(now);
                if needs_repaint {
                    scene.reset();
                    doc.render(&mut scene);
                    match g.surface.get_current_texture() {
                        wgpu::CurrentSurfaceTexture::Success(t)
                        | wgpu::CurrentSurfaceTexture::Suboptimal(t) => {
                            let surface_view = t
                                .texture
                                .create_view(&wgpu::TextureViewDescriptor::default());
                            let params = vello::RenderParams {
                                base_color: peniko::Color::from_rgba8(255, 255, 255, 255),
                                width: g.size.0.max(1),
                                height: g.size.1.max(1),
                                antialiasing_method: vello::AaConfig::Area,
                            };
                            if g.renderer
                                .render_to_texture(
                                    &g.device,
                                    &g.queue,
                                    &scene,
                                    &g.target_view,
                                    &params,
                                )
                                .is_ok()
                            {
                                // Blit the rendered frame onto the swapchain
                                // (separate pass; Vello already submitted its
                                // compute work to the same queue).
                                let mut encoder = g.device.create_command_encoder(
                                    &wgpu::CommandEncoderDescriptor {
                                        label: Some("velvet-blit"),
                                    },
                                );
                                g.blitter.copy(
                                    &g.device,
                                    &mut encoder,
                                    &g.target_view,
                                    &surface_view,
                                );
                                g.queue.submit([encoder.finish()]);
                                g.queue.present(t);
                            }
                        }
                        wgpu::CurrentSurfaceTexture::Timeout
                        | wgpu::CurrentSurfaceTexture::Occluded => {
                            std::thread::sleep(Duration::from_millis(16));
                        }
                        // Surface desynced from the window (rotation, resize,
                        // restore, lost): reconfigure at the current window
                        // size and retry on a later frame.
                        wgpu::CurrentSurfaceTexture::Outdated
                        | wgpu::CurrentSurfaceTexture::Lost
                        | wgpu::CurrentSurfaceTexture::Validation => {
                            if let Some(w) = app.native_window() {
                                resize_gfx(g, w.width().max(1) as u32, w.height().max(1) as u32);
                            }
                            std::thread::sleep(Duration::from_millis(16));
                        }
                    }
                }
            } else {
                std::thread::sleep(Duration::from_millis(16));
            }
        }
    }
}

#[cfg(target_os = "android")]
use android_activity::AndroidApp;

#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: AndroidApp) {
    // Route `log` through logcat so lifecycle/GPU failures are visible with
    // `adb logcat` (stderr from a NativeActivity disappears silently).
    // Idempotent: safe to call again if a new Activity re-enters android_main.
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("velvet"),
    );
    android::run(app);
}

#[cfg(not(target_os = "android"))]
// Desktop builds of this crate produce an empty cdylib (the real desktop
// backend lives in velvet-backend-sdl3).
pub fn placeholder() {}
