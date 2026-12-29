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
//! devices — see `create_target`). GPU setup is bounded and logged: device
//! limits are clamped to what the adapter reports (many Android GPUs expose
//! 4096 texture dimensions while wgpu's defaults request 8192), failed
//! attempts back off instead of hammering the driver, wgpu validation errors
//! go to logcat instead of aborting the process, and vello builds only the
//! Area AA pipelines the engine uses. Touch input maps to pointer_down/up/move;
//! taps emulate hover like mobile Chrome. Demo content (HTML + fonts) loads
//! from APK assets via the NDK AssetManager.

#[cfg(target_os = "android")]
mod android {
    use android_activity::input::{InputEvent, MotionAction};
    use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
    use raw_window_handle::{AndroidDisplayHandle, HasWindowHandle, RawDisplayHandle};
    use std::sync::Arc;
    use std::time::Duration;
    use velvet_core::Document;

    /// GPU setup attempts before we stop retrying and wait for the next
    /// window lifecycle event (InitWindow resets this). Bounded attempts +
    /// backoff matter: retrying in a tight loop re-creates a VkInstance +
    /// VkSurface on the ANativeWindow every 16 ms, which churns driver /
    /// window resources until the process is killed by the platform.
    const MAX_SETUP_ATTEMPTS: u32 = 8;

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

    /// Phase-A GPU setup: the wgpu instance + adapter, created **once** per
    /// process and reused across setup attempts and window lifecycles. Only
    /// window-derived resources (surface, device, renderer) are recreated.
    struct SetupBase {
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        adapter_info: String,
    }

    fn init_instance_adapter() -> Result<SetupBase, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|e| e.to_string())?;
        let info = adapter.get_info();
        Ok(SetupBase {
            adapter_info: format!("{} ({:?})", info.name, info.backend),
            instance,
            adapter,
        })
    }

    /// Request a device with limits clamped to what the adapter actually
    /// supports. wgpu's default limits request `max_texture_dimension_2d`
    /// of 8192, while a large share of Android GPUs (Mali/Adreno mid-range)
    /// only expose 4096 — an unclamped request fails device creation, which
    /// used to leave the app on a permanent black screen (and the retry
    /// loop churning the window until the platform killed it). Downlevel
    /// limits are the second rung for stricter drivers.
    fn request_device(
        adapter: &wgpu::Adapter,
        limits: wgpu::Limits,
    ) -> Result<(wgpu::Device, wgpu::Queue), wgpu::RequestDeviceError> {
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("velvet-android"),
            required_features: wgpu::Features::empty(),
            required_limits: limits,
            experimental_features: wgpu::ExperimentalFeatures::default(),
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
        }))
    }

    fn create_gfx<W: HasWindowHandle>(
        base: &SetupBase,
        window: &W,
        win_w: u32,
        win_h: u32,
    ) -> Result<Gfx, String> {
        let raw_window_handle = window.window_handle().map_err(|e| e.to_string())?.as_raw();
        let raw_display_handle = RawDisplayHandle::Android(AndroidDisplayHandle::new());
        let surface = unsafe {
            base.instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(raw_display_handle),
                    raw_window_handle,
                })
                .map_err(|e| e.to_string())?
        };
        let adapter_limits = base.adapter.limits();
        let limits = wgpu::Limits::default().or_worse_values_from(&adapter_limits);
        let (device, queue) = match request_device(&base.adapter, limits) {
            Ok(dq) => dq,
            Err(primary) => {
                let downlevel =
                    wgpu::Limits::downlevel_defaults().or_worse_values_from(&adapter_limits);
                log::warn!(
                    "device request at default limits failed ({primary}); retrying at downlevel limits"
                );
                request_device(&base.adapter, downlevel)
                    .map_err(|e| format!("device creation failed: {primary} / downlevel: {e}"))?
            }
        };
        // Surface wgpu validation errors in logcat instead of aborting the
        // process (wgpu's default uncaptured-error handler panics — one
        // driver validation quirk would otherwise take the whole app down).
        device.on_uncaptured_error(Arc::new(|err| {
            log::error!("wgpu uncaptured error (frame may be skipped): {err}");
        }));
        let caps = surface.get_capabilities(&base.adapter);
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
                // The engine only ever paints with `AaConfig::Area`; building
                // the MSAA pipeline variants would add several seconds of
                // driver shader compilation to startup on Android GPUs.
                antialiasing_support: vello::AaSupport::area_only(),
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
        let mut base: Option<SetupBase> = None;
        let mut setup_attempts = 0u32;
        let mut setup_gave_up = false;
        let mut setup_backoff_ms = 16u64;
        let mut rendered_frames = 0u32;
        let mut render_failures = 0u32;
        let mut destroyed = false;

        loop {
            // Frame pump: poll lifecycle/input with a small timeout; render
            // whenever the window is alive.
            let mut input_batch: Vec<(MotionAction, f32, f32)> = Vec::new();
            app.poll_events(Some(Duration::from_millis(8)), |event| match event {
                PollEvent::Main(MainEvent::InitWindow { .. }) => {
                    // Fresh window: start a new setup epoch (bounded retries
                    // reset; the instance/adapter survive and are reused).
                    need_setup = true;
                    setup_attempts = 0;
                    setup_gave_up = false;
                    setup_backoff_ms = 16;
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
            if need_setup && !setup_gave_up {
                if let Some(window) = app.native_window() {
                    // Phase A (instance + adapter) runs once; it is window-
                    // independent and must not be redone per attempt.
                    if base.is_none() {
                        match init_instance_adapter() {
                            Ok(b) => {
                                log::info!("velvet GPU adapter: {}", b.adapter_info);
                                base = Some(b);
                            }
                            Err(err) => {
                                setup_attempts += 1;
                                log::error!(
                                    "GPU adapter init failed (attempt {setup_attempts}/{MAX_SETUP_ATTEMPTS}): {err}"
                                );
                                if setup_attempts >= MAX_SETUP_ATTEMPTS {
                                    setup_gave_up = true;
                                    log::error!(
                                        "giving up GPU setup until the next window event; app stays black but alive"
                                    );
                                } else {
                                    std::thread::sleep(Duration::from_millis(setup_backoff_ms));
                                    setup_backoff_ms = (setup_backoff_ms * 2).min(512);
                                }
                                continue;
                            }
                        }
                    }
                    let base_ref = base.as_ref().expect("adapter set above");
                    let (ww, wh) = (window.width().max(1) as u32, window.height().max(1) as u32);
                    match create_gfx(base_ref, &window, ww, wh) {
                        Ok(g) => {
                            dpr = app
                                .config()
                                .density()
                                .map(|d| d as f32 / 160.0)
                                .unwrap_or(1.0)
                                .max(1.0);
                            let mut d = Document::new();
                            setup_document(&app, &mut d, dpr, g.size.0, g.size.1);
                            log::info!(
                                "velvet initialized: {}x{} px, dpr {dpr:.2} — rendering first frame",
                                g.size.0,
                                g.size.1
                            );
                            doc = Some(d);
                            gfx = Some(g);
                            need_setup = false;
                            setup_attempts = 0;
                            setup_backoff_ms = 16;
                        }
                        Err(err) => {
                            // Retry a bounded number of times with backoff —
                            // a failed attempt frees its surface/device, so a
                            // tight retry loop would hammer the driver with
                            // fresh VkInstance + VkSurface creation on the
                            // window (which the platform eventually kills).
                            setup_attempts += 1;
                            log::error!(
                                "GPU setup failed (attempt {setup_attempts}/{MAX_SETUP_ATTEMPTS}): {err}"
                            );
                            if setup_attempts >= MAX_SETUP_ATTEMPTS {
                                setup_gave_up = true;
                                log::error!(
                                    "giving up GPU setup until the next window event; app stays black but alive"
                                );
                            } else {
                                std::thread::sleep(Duration::from_millis(setup_backoff_ms));
                                setup_backoff_ms = (setup_backoff_ms * 2).min(512);
                            }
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
                            if let Ok(()) = g.renderer.render_to_texture(
                                &g.device,
                                &g.queue,
                                &scene,
                                &g.target_view,
                                &params,
                            ) {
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
                                if rendered_frames == 0 {
                                    log::info!(
                                        "first frame presented after {:.1}s",
                                        start.elapsed().as_secs_f64()
                                    );
                                }
                                rendered_frames += 1;
                            } else {
                                // Logged (rate-limited), not fatal: the next
                                // frame retries. Driver-level errors surface
                                // through the uncaptured-error handler too.
                                render_failures += 1;
                                if render_failures <= 5 || render_failures % 120 == 0 {
                                    log::error!(
                                        "vello render_to_texture failed (#{render_failures})"
                                    );
                                }
                            }
                        }
                        wgpu::CurrentSurfaceTexture::Timeout
                        | wgpu::CurrentSurfaceTexture::Occluded => {
                            std::thread::sleep(Duration::from_millis(16));
                        }
                        // Surface desynced from the window (rotation, resize,
                        // restore, lost): reconfigure at the current window
                        // size and retry on a later frame. A stale surface can
                        // also happen without a size change (pause/resume,
                        // driver reset) — reconfigure even when the size is
                        // unchanged, or the loop would never recover.
                        wgpu::CurrentSurfaceTexture::Outdated
                        | wgpu::CurrentSurfaceTexture::Lost
                        | wgpu::CurrentSurfaceTexture::Validation => {
                            if let Some(w) = app.native_window() {
                                let ww = w.width().max(1) as u32;
                                let wh = w.height().max(1) as u32;
                                if (ww, wh) != g.size {
                                    resize_gfx(g, ww, wh);
                                } else {
                                    configure(g);
                                }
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
