//! SDL3 backend for Velvet: window + wgpu surface + input → engine, engine → GPU.
//!
//! The backend owns the frame loop: pump SDL events, tick the engine (which
//! advances the animation clock and re-lays-out when dirty), record the Vello
//! scene, render it to the swapchain and present. While animations run the
//! loop targets `VELVET_MAX_FPS` (clamped 10..=120, default 60) instead of
//! every frame the GPU can manage. DPR-aware, Vulkan/Metal/GL.

use velvet_core::Document;

pub use velvet_core::UiEvent;

/// Window configuration.
#[derive(Debug, Clone)]
pub struct WindowConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    /// Initial HTML to load.
    pub html: String,
    pub dark: bool,
}

impl Default for WindowConfig {
    fn default() -> Self {
        WindowConfig {
            title: "velvet".to_string(),
            width: 1024,
            height: 720,
            html: "<body><h1>velvet</h1></body>".to_string(),
            dark: false,
        }
    }
}

/// Vello's `fine` stage writes its output through a compute shader bound to a
/// **write-only storage texture** — a usage swapchain images cannot carry on
/// most devices (bind-group creation fails validation and wgpu panics on the
/// uncaptured error). So frames are rendered into this intermediate
/// `Rgba8Unorm` texture (the storage format Vello binds) and blitted onto the
/// surface — the same pattern vello's own `RenderContext` uses. Vello emits
/// display-encoded pixels, so the blit must go onto a **non-sRGB** surface or
/// the store would re-encode them.
fn create_target(device: &wgpu::Device, size: (u32, u32)) -> (wgpu::Texture, wgpu::TextureView) {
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

/// Run the window loop until the window is closed. Blocks the calling thread.
pub fn run_window(config: WindowConfig) -> Result<(), String> {
    run_window_with(config, |_| {})
}

/// Map the hovered element's CSS cursor to the system cursor.
fn update_cursor(doc: &Document, _x: f32, _y: f32) {
    use sdl3::mouse::{Cursor, SystemCursor};
    use velvet_core::style::Cursor as VCursor;
    // The hovered node is tracked by the engine via hover state; approximate
    // by checking the last pointer_move target through the document cursor
    // style of the hovered node chain. We re-query via hit state:
    let _ = doc;
    // SDL cursor updates are cheap; set from the document's current cursor
    // intent tracked on the engine (see Document::cursor_intent if extended).
    static CURRENT: std::sync::Mutex<Option<SystemCursor>> = std::sync::Mutex::new(None);
    let want = doc.hover_cursor();
    let want = match want {
        VCursor::Pointer => Some(SystemCursor::Hand),
        VCursor::Text => Some(SystemCursor::IBeam),
        VCursor::Grab => Some(SystemCursor::Hand),
        VCursor::Grabbing => Some(SystemCursor::SizeAll),
        VCursor::NotAllowed => Some(SystemCursor::No),
        VCursor::None => None,
        VCursor::Default => Some(SystemCursor::Arrow),
    };
    let mut guard = match CURRENT.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if *guard != want {
        if let Some(sc) = want {
            if let Ok(c) = Cursor::from_system(sc) {
                c.set();
            }
        }
        *guard = want;
    }
}

/// Run the window loop with a click callback.
pub fn run_window_with(
    config: WindowConfig,
    mut on_events: impl FnMut(&[UiEvent]),
) -> Result<(), String> {
    run_window_with_events(config, |doc, events, _delta| {
        let _ = doc;
        if !events.is_empty() {
            on_events(events);
        }
    })
}

/// Full-featured loop callback: engine + events + frame delta.
pub fn run_window_with_events(
    config: WindowConfig,
    mut on_frame: impl FnMut(&mut Document, &[UiEvent], f64),
) -> Result<(), String> {
    let sdl = sdl3::init().map_err(|e| e.to_string())?;
    let video = sdl.video().map_err(|e| e.to_string())?;
    let mut event_pump = sdl.event_pump().map_err(|e| e.to_string())?;

    #[cfg(target_os = "macos")]
    let window = video
        .window(&config.title, config.width, config.height)
        .resizable()
        .position_centered()
        .vulkan()
        .metal()
        .build()
        .map_err(|e| e.to_string())?;
    #[cfg(not(target_os = "macos"))]
    let window = video
        .window(&config.title, config.width, config.height)
        .resizable()
        .position_centered()
        .vulkan()
        .build()
        .map_err(|e| e.to_string())?;

    let dpr = window.display_scale().max(1.0);

    // wgpu surface from the SDL window (raw-window-handle; WindowHandles is
    // the Send/Sync wrapper wgpu needs).
    let handles = window.as_window_handles().map_err(|e| e.to_string())?;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let surface = instance
        .create_surface(handles)
        .map_err(|e| e.to_string())?;

    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: Some(&surface),
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .map_err(|e| e.to_string())?;

    // Clamp the requested limits to what the adapter supports: low-end GPUs
    // (e.g. Raspberry Pi, older Intel) report max_texture_dimension_2d of
    // 4096 while wgpu's defaults request 8192 — an unclamped request would
    // fail device creation outright.
    let limits = wgpu::Limits::default().or_worse_values_from(&adapter.limits());
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("velvet-device"),
        required_features: wgpu::Features::empty(),
        required_limits: limits,
        experimental_features: wgpu::ExperimentalFeatures::default(),
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
    }))
    .map_err(|e| e.to_string())?;
    // Driver validation problems surface as logged errors, not process aborts
    // (wgpu's default uncaptured-error handler panics).
    device.on_uncaptured_error(std::sync::Arc::new(|err| {
        log::error!("wgpu uncaptured error (frame may be skipped): {err}");
    }));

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

    let mut size = window.size();
    // The swapchain and the vello target are device-sized; the engine
    // viewport is CSS px (`window.size()` in SDL3 = points = CSS px).
    let mut size_px = window.size_in_pixels();
    let configure = |surface: &wgpu::Surface, device: &wgpu::Device, size: (u32, u32)| {
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: size.0.max(1),
            height: size.1.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(device, &config);
    };
    configure(&surface, &device, size_px);

    let (mut _target, mut target_view) = create_target(&device, size_px);
    let blitter = wgpu::util::TextureBlitter::new(&device, format);

    let mut renderer = vello::Renderer::new(
        &device,
        vello::RendererOptions {
            use_cpu: false,
            // Only `AaConfig::Area` is used; skipping the MSAA pipeline
            // variants cuts renderer startup time measurably.
            antialiasing_support: vello::AaSupport::area_only(),
            num_init_threads: None,
            pipeline_cache: None,
        },
    )
    .map_err(|e| e.to_string())?;

    // Engine setup.
    let mut doc = Document::new();
    doc.set_theme(config.dark);
    doc.set_viewport(size.0 as f32, size.1 as f32, dpr);
    doc.set_html(&config.html);
    doc.tick(0.0);

    let mut scene = vello::Scene::new();
    let start = std::time::Instant::now();
    let mut last_frame = 0.0f64;

    // Touch drag-to-scroll (parity with the Android backend): a finger drag
    // scrolls the innermost scrollable container under it, or the page root;
    // a drag suppresses the tap the finger would otherwise land.
    let finger_slop_px = 12.0f32;
    let mut finger_pos: Option<(f32, f32)> = None;
    let mut finger_dragging = false;
    let mut finger_drag_total = 0.0f32;
    // Last mouse position, for wheel hit-testing (nested scroll containers).
    let mut mouse_pos = (0.0f32, 0.0f32);

    'main: loop {
        let now = start.elapsed().as_secs_f64();
        for event in event_pump.poll_iter() {
            match event {
                sdl3::event::Event::Quit { .. } => break 'main,
                sdl3::event::Event::Window { win_event, .. } => {
                    if let sdl3::event::WindowEvent::Resized(w, h) = win_event {
                        size = window.size();
                        size_px = window.size_in_pixels();
                        let _ = (w, h);
                        doc.set_viewport(size.0 as f32, size.1 as f32, dpr);
                        configure(&surface, &device, size_px);
                        (_target, target_view) = create_target(&device, size_px);
                    }
                }
                sdl3::event::Event::MouseMotion { x, y, .. } => {
                    mouse_pos = (x, y);
                    doc.pointer_move(x, y);
                    update_cursor(&doc, x, y);
                }
                sdl3::event::Event::MouseButtonDown { x, y, .. } => {
                    doc.pointer_down(x, y);
                }
                sdl3::event::Event::MouseButtonUp { x, y, .. } => {
                    let events = doc.pointer_up(x, y);
                    on_frame(&mut doc, &events, now - last_frame);
                }
                // Touch: tap emulates hover+active like mobile Chrome; a
                // drag beyond the slop scrolls instead of tapping.
                sdl3::event::Event::FingerDown { x, y, .. } => {
                    let (px, py) = (x * size.0 as f32, y * size.1 as f32);
                    finger_pos = Some((px, py));
                    finger_dragging = false;
                    finger_drag_total = 0.0;
                    doc.pointer_move(px, py);
                    doc.pointer_down(px, py);
                }
                sdl3::event::Event::FingerMotion { x, y, .. } => {
                    let (px, py) = (x * size.0 as f32, y * size.1 as f32);
                    if let Some((lx, ly)) = finger_pos {
                        let (dx, dy) = (px - lx, py - ly);
                        finger_drag_total += dx.abs() + dy.abs();
                        if finger_drag_total > finger_slop_px {
                            // Touch scrolling like a browser: no hover while a
                            // drag is in progress (a moving finger must not
                            // restyle the document at 120 Hz — that was the
                            // bulk of scroll-drag jank), and the drag scroll
                            // goes to the innermost container or the page.
                            finger_dragging = true;
                            doc.scroll(px, py, -dx, -dy);
                        } else if !finger_dragging {
                            doc.pointer_move(px, py);
                        }
                        finger_pos = Some((px, py));
                    }
                }
                sdl3::event::Event::FingerUp { x, y, .. } => {
                    let (px, py) = (x * size.0 as f32, y * size.1 as f32);
                    finger_pos = None;
                    if finger_dragging {
                        // A scroll gesture releases without clicking.
                        let _ = doc.pointer_up(px, py);
                    } else {
                        let events = doc.pointer_up(px, py);
                        on_frame(&mut doc, &events, now - last_frame);
                    }
                    // Touch devices have no persistent hover: clear it so
                    // tapped elements don't stay :hover-styled forever.
                    doc.pointer_leave();
                    finger_dragging = false;
                    finger_drag_total = 0.0;
                }
                sdl3::event::Event::MouseWheel { x, y, .. } => {
                    // Wheel forward (y > 0) scrolls UP the page: scrollTop
                    // decreases. The scroll target is the innermost scrollable
                    // under the cursor (or the page root).
                    let (mx, my) = mouse_pos;
                    let _ = doc.scroll(mx, my, -x as f32 * 40.0, -y as f32 * 40.0);
                }
                sdl3::event::Event::TextInput { text, .. } => {
                    for ch in text.chars() {
                        doc.key_input(ch);
                    }
                }
                sdl3::event::Event::KeyDown {
                    keycode: Some(kc),
                    repeat,
                    ..
                } => {
                    if !repeat && kc == sdl3::keyboard::Keycode::Backspace {
                        doc.key_backspace();
                    }
                }
                _ => {}
            }
        }

        // Tick animations; repaint only when something changed.
        let needs_repaint = doc.tick(now);
        if needs_repaint {
            scene.reset();
            doc.render(&mut scene); // The scene is authored in CSS px; scale it into the
                                    // device-pixel target (identity at dpr 1).
            let scaled;
            let render_scene: &vello::Scene = if (dpr - 1.0).abs() > f32::EPSILON {
                scaled = {
                    let mut s = vello::Scene::new();
                    s.append(&scene, Some(peniko::kurbo::Affine::scale(dpr as f64)));
                    s
                };
                &scaled
            } else {
                &scene
            };

            let surface_tex = match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(t) => t,
                wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
                _ => {
                    std::thread::sleep(std::time::Duration::from_millis(16));
                    continue;
                }
            };
            let view = surface_tex
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            let frame = vello::RenderParams {
                base_color: peniko::Color::from_rgba8(255, 255, 255, 255),
                width: size_px.0.max(1),
                height: size_px.1.max(1),
                antialiasing_method: vello::AaConfig::Area,
            };
            renderer
                .render_to_texture(&device, &queue, render_scene, &target_view, &frame)
                .map_err(|e| e.to_string())?;
            // Blit the rendered frame onto the swapchain (separate pass;
            // Vello already submitted its compute work to the same queue).
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("velvet-blit"),
            });
            blitter.copy(&device, &mut encoder, &target_view, &view);
            queue.submit([encoder.finish()]);
            queue.present(surface_tex);
            last_frame = now;
        }
        // Pump cadence: while the document is animating, target the configured
        // frame interval (VELVET_MAX_FPS, default 60 fps) instead of pushing
        // every frame the GPU can manage — CSS animations gain nothing from
        // 90-120 fps and the extra presents cost GPU/battery (and can tear
        // while the compositor resizes the surface). When idle this stays a
        // cheap 8 ms event poll.
        if doc.is_animating() {
            let spent = start.elapsed().as_secs_f64() - last_frame;
            let wait = (velvet_core::frame_interval_secs() - spent).max(0.0);
            std::thread::sleep(std::time::Duration::from_secs_f64(wait));
        } else {
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
    }
    Ok(())
}
