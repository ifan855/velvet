//! SDL-free Android GUI backend: the engine runs inside a plain
//! `android.app.NativeActivity` — **zero Java, zero Gradle**. The APK is
//! packaged by `scripts/package-apk.sh` (aapt2 + zipalign + apksigner) from
//! this cdylib plus the bundled assets.
//!
//! # Launch flow
//!
//! The app opens on a launcher page rendered by the engine itself. Tapping a
//! demo card loads one of the bundled demo pages (`demo/hero.html`,
//! `demo/cards.html`, `demo/controls.html`). The system Back key returns to
//! the launcher from a demo. `.html` files can also be opened *into* the app:
//! the manifest registers VIEW and SEND handlers for `text/html`, so "Open
//! with velvet" (or Share → velvet) from any file manager loads that document
//! — the incoming `content://` URI is read through the platform
//! ContentResolver over JNI, still with zero Java code.
//!
//! # Frame loop
//!
//! android-activity's `poll_events` pumps lifecycle + input. Rendering is
//! **on demand**: the loop renders only when the engine reports work (dirty
//! style/layout/paint or an in-flight animation) and *blocks on OS events*
//! when the document is fully idle — a static screen costs zero GPU work and
//! ~zero CPU. While animations run the loop targets the configured frame
//! interval (`VELVET_MAX_FPS` env, clamped 10..=120, default **60** fps)
//! instead of pushing every present the GPU can manage — CSS animations gain
//! nothing above that, and rapid-fire presents while the compositor animates
//! the window surface (notification panel closing over the app) can surface
//! as racing black-line tearing. Vello rasterizes through compute shaders, so
//! frames go into an intermediate storage-bound texture and are then blitted
//! onto the surface (swapchain images can't take a storage binding on most
//! devices — see `create_target`). The engine is authored in CSS px
//! (`set_viewport` takes CSS px, input is converted from window px); the
//! CSS-px scene is scaled by the device DPR into the device-sized target each
//! frame.
//!
//! # Startup + resume
//!
//! GPU setup is two phases so the app is visibly alive within a few hundred
//! ms: adapter/device/surface first (a solid placeholder frame is presented
//! immediately), then the vello renderer — whose driver-compiled compute
//! pipelines dominate launch time — built **on a worker thread** (the event
//! loop keeps pumping input and lifecycle events meanwhile), seeded from a
//! **persisted driver pipeline cache** (Android GPUs don't cache compiled
//! pipelines across process runs; `wgpu::util::pipeline_cache_key`-named
//! file in internal storage, written atomically after each build; the device
//! must carry wgpu's `PIPELINE_CACHE` feature for the cache to be usable —
//! without it `create_pipeline_cache` fails and every launch would recompile
//! from scratch).
//!
//! **Lock/unlock does not repeat any of that.** When the window is destroyed
//! (`TerminateWindow`) only the wgpu Surface is dropped — instance, adapter,
//! device, pipelines and the vello renderer stay warm. When a fresh window
//! arrives (`InitWindow`) a new Surface is created on the existing instance
//! and the last scene is re-presented, in tens of milliseconds; a full GPU
//! re-init happens only on device loss or backend failure.
//!
//! # GPU backend selection
//!
//! Backends are probed lazily — **Vulkan first, GLES only if Vulkan setup
//! fails** (requesting a second adapter at launch costs several hundred ms
//! on some drivers). Measured on a Helio G80 / Mali-G52 (Galaxy A22 4G): the
//! DVK Vulkan driver creates every vello pipeline fine, while the GLES
//! driver fails compute-pipeline creation for several vello stages (naga's
//! ESSL output is rejected), leaving "invalid" pipelines whose dispatches
//! fail validation forever. Note both backends report the same Mali adapter
//! on such devices, so name-based ordering can't tell them apart.
//! `WGPU_BACKEND=vulkan|gl|all` overrides the order (handy with `adb
//! shell`). A backend that fails device/renderer creation, loses the device,
//! keeps failing to present, panics repeatedly inside a frame, or logs
//! uncaptured errors on consecutive frames is skipped in favor of the next
//! one; the process never aborts on GPU errors — failures surface in logcat
//! and via a Toast, and the app stays alive. Frames run under a panic guard:
//! a panicking frame is contained, the surface reconfigured, and sustained
//! panics trigger the backend fallback.

#[cfg(target_os = "android")]
mod android {
    use android_activity::input::{InputEvent, KeyAction, Keycode, MotionAction};
    use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
    use jni::objects::{JObject, JString, JValue};
    use jni::refs::Reference;
    use jni::{jni_sig, jni_str, Env, JavaVM};
    use raw_window_handle::{AndroidDisplayHandle, HasWindowHandle, RawDisplayHandle};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use velvet_core::dom::NodeId;
    use velvet_core::engine::UiEvent;
    use velvet_core::Document;

    /// GPU setup attempts per backend before we move on to the next probe.
    /// Bounded attempts + backoff matter: retrying in a tight loop re-creates
    /// a VkInstance + VkSurface on the ANativeWindow every 16 ms, which churns
    /// driver / window resources until the process is killed by the platform.
    const MAX_SETUP_ATTEMPTS: u32 = 8;
    /// Consecutive failed frame presentations before we conclude the current
    /// backend is unusable and fall back to the next one (~0.75 s at 60 Hz).
    const MAX_RENDER_FAILURES: u32 = 45;
    /// Panicked frames (wgpu raises some surface-validation problems as
    /// panics) tolerated before the backend is deemed unusable and we fall
    /// back to the next one.
    const MAX_FRAME_PANICS: u32 = 4;
    /// Consecutive frames carrying at least one uncaptured wgpu error before
    /// the backend is deemed unusable. Needed because some failure modes
    /// (invalid pipelines created from failed shader compiles) never make
    /// `render_to_texture` return Err — every dispatch just logs a
    /// validation error and the frame presents nothing.
    const MAX_ERROR_FRAMES: u32 = 30;
    /// Finger travel (px) that turns a touch into a scroll drag; a drag
    /// suppresses the click the finger would otherwise land.
    const DRAG_SLOP_PX: f32 = 12.0;

    const LAUNCHER_HTML: &str = "demo/launcher.html";
    /// Bundled pages selectable from the launcher page (`demo/<name>.html`).
    /// The launcher tiles carry matching `id="demo-<name>"` attributes; the
    /// menu must list every bundled page so nothing has to be opened blind.
    const DEMOS: &[&str] = &[
        "hero",
        "cards",
        "controls",
        "01-aurora-hero",
        "02-dashboard",
        "03-storefront",
        "04-forms",
        "05-motion-lab",
        "06-editorial",
    ];

    fn load_asset(app: &AndroidApp, path: &str) -> Option<Vec<u8>> {
        let am = app.asset_manager();
        let cpath = std::ffi::CString::new(path).ok()?;
        let mut asset = am.open(&cpath)?;
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut asset, &mut bytes).ok()?;
        Some(bytes)
    }

    /// Register fonts + the embedder asset loader from APK assets (once per
    /// document).
    fn register_assets(app: &AndroidApp, doc: &mut Document) {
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
    }

    // -- pages ---------------------------------------------------------------

    /// What the engine is currently rendering.
    #[derive(Clone)]
    enum Page {
        Launcher,
        Demo(&'static str),
        /// An .html document opened into the app via VIEW/SEND intent.
        File(String),
    }

    /// HTML + preferred theme for a page.
    fn page_html(app: &AndroidApp, page: &Page) -> Option<(String, bool)> {
        match page {
            Page::Launcher => {
                let bytes = load_asset(app, LAUNCHER_HTML)?;
                Some((String::from_utf8_lossy(&bytes).to_string(), true))
            }
            Page::Demo(name) => {
                let bytes = load_asset(app, &format!("demo/{name}.html"))?;
                let html = String::from_utf8_lossy(&bytes).to_string();
                let dark = !html.contains("data-theme=\"light\"");
                Some((html, dark))
            }
            Page::File(html) => Some((html.clone(), false)),
        }
    }

    /// (Re)load the current page into the document at the given viewport
    /// (CSS px; the engine's scene unit — see `set_viewport`). `now` is the
    /// frame clock the new page's animations start from — passing the real
    /// elapsed time (not 0) keeps entrance animations from being evaluated
    /// against a clock that is already seconds ahead, which skipped them.
    fn load_page(
        app: &AndroidApp,
        doc: &mut Document,
        page: &Page,
        gpu_info: &str,
        w: f32,
        h: f32,
        dpr: f32,
        now: f64,
    ) {
        let Some((mut html, dark)) = page_html(app, page) else {
            log::warn!("velvet: page content unavailable");
            return;
        };
        if matches!(page, Page::Launcher) {
            html = html.replace("__GPU_INFO__", gpu_info);
        }
        doc.set_theme(dark);
        doc.set_viewport(w, h, dpr);
        doc.set_html(&html);
        doc.tick(now);
    }

    // -- intents: open .html files into the app (zero Java) ------------------

    /// `jstring`-shaped `JObject` → Rust `String` (None for null).
    fn jstr(env: &Env<'_>, obj: &JObject<'_>) -> Option<String> {
        if obj.is_null() {
            return None;
        }
        let s = unsafe { JString::from_raw(env, obj.as_raw()) };
        let m = s.mutf8_chars(env).ok()?;
        Some(m.to_string())
    }

    /// Read a `content://` (or `file://`) URI through the platform
    /// ContentResolver, so the temporary read grant carried by VIEW/SEND
    /// intents is honored without any storage permission.
    fn read_uri_with(
        env: &mut Env<'_>,
        resolver: &JObject<'_>,
        uri: &JObject<'_>,
    ) -> jni::errors::Result<Vec<u8>> {
        let stream = env
            .call_method(
                resolver,
                jni_str!("openInputStream"),
                jni_sig!("(Landroid/net/Uri;)Ljava/io/InputStream;"),
                &[JValue::Object(uri)],
            )?
            .l()?;
        if stream.is_null() {
            return Err(jni::errors::Error::NullPtr("openInputStream returned null"));
        }
        let buf = env.new_byte_array(64 * 1024)?;
        let buf_obj = unsafe { JObject::from_raw(env, buf.as_raw()) };
        let mut out = Vec::new();
        loop {
            let n = env
                .call_method(
                    &stream,
                    jni_str!("read"),
                    jni_sig!("([B)I"),
                    &[JValue::Object(&buf_obj)],
                )?
                .i()?;
            if n < 0 {
                break;
            }
            let chunk = env.convert_byte_array(&buf)?;
            out.extend_from_slice(&chunk[..n as usize]);
        }
        let _ = env.call_method(&stream, jni_str!("close"), jni_sig!("()V"), &[]);
        Ok(out)
    }

    /// Extract the HTML payload of an incoming VIEW/SEND intent, if any.
    ///
    /// - `ACTION_VIEW` with a `content:`/`file:` URI (the "Open with" path).
    /// - `ACTION_SEND` with `EXTRA_STREAM` (a Uri) or `EXTRA_TEXT` (inline).
    fn read_intent_html(app: &AndroidApp) -> Option<Vec<u8>> {
        let vm_ptr = app.vm_as_ptr();
        if vm_ptr.is_null() {
            return None;
        }
        let vm = unsafe { JavaVM::from_raw(vm_ptr.cast()) };
        let activity_raw = app.activity_as_ptr() as jni::sys::jobject;

        const ACTION_VIEW: &str = "android.intent.action.VIEW";
        const ACTION_SEND: &str = "android.intent.action.SEND";
        const EXTRA_STREAM: &str = "android.intent.extra.STREAM";
        const EXTRA_TEXT: &str = "android.intent.extra.TEXT";

        let result: jni::errors::Result<Option<Vec<u8>>> = vm.attach_current_thread(|env| {
            let activity = unsafe { JObject::from_raw(env, activity_raw) };
            let intent = env
                .call_method(
                    &activity,
                    jni_str!("getIntent"),
                    jni_sig!("()Landroid/content/Intent;"),
                    &[],
                )?
                .l()?;
            if intent.is_null() {
                return Ok(None);
            }
            let action = env
                .call_method(
                    &intent,
                    jni_str!("getAction"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            let action = jstr(env, &action).unwrap_or_default();
            match action.as_str() {
                ACTION_VIEW => {
                    let data = env
                        .call_method(
                            &intent,
                            jni_str!("getData"),
                            jni_sig!("()Landroid/net/Uri;"),
                            &[],
                        )?
                        .l()?;
                    if data.is_null() {
                        return Ok(None);
                    }
                    let scheme = env
                        .call_method(
                            &data,
                            jni_str!("getScheme"),
                            jni_sig!("()Ljava/lang/String;"),
                            &[],
                        )?
                        .l()?;
                    let scheme = jstr(env, &scheme).unwrap_or_default();
                    // No network support (no INTERNET permission); content://
                    // and file:// cover the file-manager flows.
                    if scheme != "content" && scheme != "file" {
                        log::info!("velvet: ignoring VIEW intent with scheme '{scheme}'");
                        return Ok(None);
                    }
                    let resolver = env
                        .call_method(
                            &activity,
                            jni_str!("getContentResolver"),
                            jni_sig!("()Landroid/content/ContentResolver;"),
                            &[],
                        )?
                        .l()?;
                    read_uri_with(env, &resolver, &data).map(Some)
                }
                ACTION_SEND => {
                    let extra = env.new_string(EXTRA_STREAM)?;
                    let extra_obj = unsafe { JObject::from_raw(env, extra.as_raw()) };
                    let stream = env
                        .call_method(
                            &intent,
                            jni_str!("getParcelableExtra"),
                            jni_sig!("(Ljava/lang/String;)Landroid/os/Parcelable;"),
                            &[JValue::Object(&extra_obj)],
                        )?
                        .l()?;
                    if !stream.is_null() {
                        let resolver = env
                            .call_method(
                                &activity,
                                jni_str!("getContentResolver"),
                                jni_sig!("()Landroid/content/ContentResolver;"),
                                &[],
                            )?
                            .l()?;
                        return read_uri_with(env, &resolver, &stream).map(Some);
                    }
                    let extra = env.new_string(EXTRA_TEXT)?;
                    let extra_obj = unsafe { JObject::from_raw(env, extra.as_raw()) };
                    let text = env
                        .call_method(
                            &intent,
                            jni_str!("getStringExtra"),
                            jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                            &[JValue::Object(&extra_obj)],
                        )?
                        .l()?;
                    match jstr(env, &text) {
                        Some(t) => Ok(Some(t.into_bytes())),
                        None => Ok(None),
                    }
                }
                _ => Ok(None),
            }
        });

        match result {
            Ok(v) => v,
            Err(e) => {
                log::warn!("velvet: reading intent payload failed: {e}");
                // Leave the JVM thread clean for android-activity's own calls.
                let _ = vm.attach_current_thread(|env: &mut Env<'_>| -> jni::errors::Result<()> {
                    if env.exception_occurred().is_some() {
                        env.exception_clear();
                    }
                    Ok(())
                });
                None
            }
        }
    }

    /// Best-effort Toast on the Java main thread (visible GPU status without
    /// adb). Errors are logged, never fatal.
    fn show_toast(app: &AndroidApp, msg: String) {
        let app_for_cb = app.clone();
        app.run_on_java_main_thread(Box::new(move || {
            let app = app_for_cb;
            let vm_ptr = app.vm_as_ptr();
            if vm_ptr.is_null() {
                return;
            }
            let vm = unsafe { JavaVM::from_raw(vm_ptr.cast()) };
            let activity_raw = app.activity_as_ptr() as jni::sys::jobject;
            let result: jni::errors::Result<()> = vm.attach_current_thread(|env| {
                let activity = unsafe { JObject::from_raw(env, activity_raw) };
                let text = env.new_string(&msg)?;
                let text_obj = unsafe { JObject::from_raw(env, text.as_raw()) };
                let toast = env
                    .call_static_method(
                        jni_str!("android/widget/Toast"),
                        jni_str!("makeText"),
                        jni_sig!("(Landroid/content/Context;Ljava/lang/CharSequence;I)Landroid/widget/Toast;"),
                        &[
                            JValue::Object(&activity),
                            JValue::Object(&text_obj),
                            JValue::Int(1), // Toast.LENGTH_LONG
                        ],
                    )?
                    .l()?;
                env.call_method(&toast, jni_str!("show"), jni_sig!("()V"), &[])?;
                Ok(())
            });
            if let Err(e) = result {
                log::error!("velvet: toast failed: {e}");
                let _ = vm.attach_current_thread(|env: &mut Env<'_>| -> jni::errors::Result<()> {
                    if env.exception_occurred().is_some() {
                        env.exception_clear();
                    }
                    Ok(())
                });
            }
        }));
    }

    // -- GPU plumbing ---------------------------------------------------------

    struct Gfx {
        /// The adapter this context was created on. Surface re-attachment on
        /// resume (`attach_surface`) needs it for capability checks —
        /// device/pipelines/renderer survive window lifecycles, only the
        /// Surface is tied to the ANativeWindow.
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        /// The swapchain surface. `None` while the window is destroyed
        /// (backgrounded / lock screen) — everything else stays warm.
        surface: Option<wgpu::Surface<'static>>,
        /// Vello renderer, built as a second setup phase (`build_renderer`):
        /// compiling vello's pipelines is the single largest chunk of launch
        /// time on Android GPUs, so a solid placeholder frame is presented
        /// first and the renderer is compiled after it.
        renderer: Option<vello::Renderer>,
        blitter: wgpu::util::TextureBlitter,
        format: wgpu::TextureFormat,
        size: (u32, u32),
        /// Intermediate texture Vello rasterizes into; blitted onto the
        /// surface each frame (see `create_target`).
        target: wgpu::Texture,
        target_view: wgpu::TextureView,
        /// Adapter/backend string, surfaced on the launcher page.
        adapter_info: String,
        /// `wgpu::util::pipeline_cache_key` of the adapter: names the
        /// persisted driver pipeline cache file. `Some` only when the device
        /// actually carries `Features::PIPELINE_CACHE` — without that feature
        /// wgpu rejects cache creation and caches would silently never work.
        cache_key: Option<String>,
        /// Set by wgpu's uncaptured-error handler when the device dies (e.g.
        /// a Mali Vulkan driver killing its context); triggers a full GPU
        /// reinitialization, possibly on another backend.
        device_lost: Arc<AtomicBool>,
        /// Monotonic count of uncaptured wgpu errors; the loop watches the
        /// delta per frame to detect backends where every dispatch fails
        /// (e.g. invalid pipelines from failed shader compiles on GLES).
        gpu_errors: Arc<AtomicU64>,
        /// Index into the loop's `probes` vector this context came from —
        /// surface re-attachment needs the matching instance.
        probe_ix: usize,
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
    /// reconfigure the surface (when one is attached).
    fn resize_gfx(g: &mut Gfx, w: u32, h: u32) {
        let size = (w.max(1), h.max(1));
        if size != g.size {
            g.size = size;
            let (target, target_view) = create_target(&g.device, size);
            g.target = target;
            g.target_view = target_view;
        }
        if g.surface.is_some() {
            configure(g);
        }
    }

    /// One probed GPU backend: a wgpu Instance configured for exactly one
    /// backend plus its requested adapter (both reusable across surface
    /// lifecycles).
    struct BackendProbe {
        label: &'static str,
        instance: wgpu::Instance,
        adapter: Option<wgpu::Adapter>,
        /// Human-readable adapter string for logs + the launcher page.
        info: String,
    }

    /// Probe one backend: a wgpu Instance configured for it plus its
    /// requested adapter (both reusable across surface lifecycles). Adapters
    /// that fail to enumerate are kept with `adapter: None` and skipped when
    /// creating the GPU context.
    fn build_probe(backend: wgpu::Backends, label: &'static str) -> BackendProbe {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = backend;
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .ok();
        let mut info = "unavailable".to_string();
        if let Some(a) = &adapter {
            let i = a.get_info();
            info = format!("{} ({:?})", i.name, i.backend);
        }
        log::info!("velvet backend probe [{label}]: {info}");
        BackendProbe {
            label,
            instance,
            adapter,
            info,
        }
    }

    /// Probe order: Vulkan first, GLES second. Vulkan is built eagerly, but
    /// the GLES probe is deferred (`next_probe`) — requesting a second
    /// adapter at launch costs several hundred ms on some drivers and GLES is
    /// only ever needed when Vulkan setup fails outright. Measured on a Helio
    /// G80 / Mali-G52 (Galaxy A22): the DVK Vulkan driver creates every vello
    /// pipeline fine, while the GLES driver fails compute-pipeline creation
    /// for several vello stages (naga's ESSL output is rejected) — those
    /// pipelines come back "invalid" and every dispatch fails validation.
    const PROBE_ORDER: [(wgpu::Backends, &'static str); 2] = [
        (wgpu::Backends::VULKAN, "Vulkan"),
        (wgpu::Backends::GL, "OpenGL ES"),
    ];

    /// Build the next probe at or after `from_ix`, honoring the
    /// `WGPU_BACKEND` override. Returns None when no backend in the probe
    /// order remains (past the list, or filtered out by the override).
    fn next_probe(from_ix: usize, env_override: Option<&str>) -> Option<BackendProbe> {
        for ix in from_ix..PROBE_ORDER.len() {
            let (backend, label) = PROBE_ORDER[ix];
            if let Some(o) = env_override {
                let want = match o {
                    "vulkan" => wgpu::Backends::VULKAN,
                    "gl" | "gles" | "opengl" | "opengles" => wgpu::Backends::GL,
                    _ => wgpu::Backends::all(),
                };
                if !want.contains(backend) {
                    continue;
                }
            }
            return Some(build_probe(backend, label));
        }
        None
    }

    /// Request a device with limits clamped to what the adapter actually
    /// supports. wgpu's default limits request `max_texture_dimension_2d`
    /// of 8192, while a large share of Android GPUs (Mali/Adreno mid-range)
    /// only expose 4096 — an unclamped request fails device creation.
    /// Downlevel limits are the second rung for stricter drivers.
    fn request_device(
        adapter: &wgpu::Adapter,
        limits: wgpu::Limits,
        features: wgpu::Features,
    ) -> Result<(wgpu::Device, wgpu::Queue), wgpu::RequestDeviceError> {
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("velvet-android"),
            required_features: features,
            required_limits: limits,
            experimental_features: wgpu::ExperimentalFeatures::default(),
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
        }))
    }

    fn create_gfx<W: HasWindowHandle>(
        probe: &BackendProbe,
        probe_ix: usize,
        window: &W,
        win_w: u32,
        win_h: u32,
    ) -> Result<Gfx, String> {
        let adapter = probe
            .adapter
            .as_ref()
            .ok_or_else(|| format!("{}: no adapter", probe.label))?;
        let raw_window_handle = window.window_handle().map_err(|e| e.to_string())?.as_raw();
        let raw_display_handle = RawDisplayHandle::Android(AndroidDisplayHandle::new());
        let surface = unsafe {
            probe
                .instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(raw_display_handle),
                    raw_window_handle,
                })
                .map_err(|e| e.to_string())?
        };
        let adapter_limits = adapter.limits();
        let limits = wgpu::Limits::default().or_worse_values_from(&adapter_limits);
        // `Features::PIPELINE_CACHE` is what makes the persisted pipeline
        // cache work at all: wgpu 30 refuses `create_pipeline_cache` without
        // it (returning an error value → "default caching" → vello's pipelines
        // recompile from scratch on EVERY launch, which looked identical to
        // having no cache at all). Vulkan-only; other backends run without.
        let mut features = wgpu::Features::empty();
        if adapter.features().contains(wgpu::Features::PIPELINE_CACHE) {
            features |= wgpu::Features::PIPELINE_CACHE;
        }
        let (device, queue) = match request_device(adapter, limits, features) {
            Ok(dq) => dq,
            Err(primary) => {
                let downlevel =
                    wgpu::Limits::downlevel_defaults().or_worse_values_from(&adapter_limits);
                log::warn!(
                    "device request at default limits failed ({primary}); retrying at downlevel limits"
                );
                request_device(adapter, downlevel, features)
                    .map_err(|e| format!("device creation failed: {primary} / downlevel: {e}"))?
            }
        };
        // Surface wgpu validation errors in logcat instead of aborting the
        // process (wgpu's default uncaptured-error handler panics — one
        // driver validation quirk would otherwise take the whole app down).
        // A lost device is flagged so the loop can rebuild the GPU stack.
        let device_lost = Arc::new(AtomicBool::new(false));
        let gpu_errors = Arc::new(AtomicU64::new(0));
        let lost_flag = device_lost.clone();
        let err_count = gpu_errors.clone();
        device.on_uncaptured_error(Arc::new(move |err| {
            let msg = err.to_string().to_lowercase();
            if msg.contains("lost") {
                lost_flag.store(true, Ordering::Relaxed);
            }
            err_count.fetch_add(1, Ordering::Relaxed);
            log::error!("wgpu uncaptured error (frame may be skipped): {err}");
        }));
        let caps = surface.get_capabilities(adapter);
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
        let (target, target_view) = create_target(&device, size);
        let blitter = wgpu::util::TextureBlitter::new(&device, format);
        let cache_key = if device.features().contains(wgpu::Features::PIPELINE_CACHE) {
            wgpu::util::pipeline_cache_key(&adapter.get_info())
        } else {
            None
        };
        let gfx = Gfx {
            adapter: adapter.clone(),
            device,
            queue,
            surface: Some(surface),
            renderer: None,
            blitter,
            format,
            size,
            target,
            target_view,
            adapter_info: probe.info.clone(),
            cache_key,
            device_lost,
            gpu_errors,
            probe_ix,
        };
        // Configure the surface BEFORE the first get_current_texture. wgpu 30
        // panics with "Surface is not configured for presentation" otherwise —
        // which took the whole app down on the very first presented frame
        // (multi-second black screen = driver init + vello pipeline
        // compilation, then the panic). The other configure() call sites
        // (resize / outdated-surface recovery) can never run before a first
        // frame exists, so this was the actual launch crash all along.
        configure(&gfx);
        // Present a solid frame immediately: the vello renderer (the biggest
        // chunk of launch time — dozens of compute pipelines compiled by the
        // driver) is built afterwards in `build_renderer`, and until then the
        // app would otherwise sit on a black surface for seconds. Best-effort:
        // a hiccup here just delays the placeholder.
        present_placeholder(&gfx);
        Ok(gfx)
    }

    /// Present one solid dark frame (a 1x1 texture stretched over the
    /// surface) so the app shows content before vello's pipelines exist.
    fn present_placeholder(gfx: &Gfx) {
        let device = &gfx.device;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("velvet-placeholder"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        // Dark violet, matches the demo pages' background tone.
        gfx.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[0x14, 0x11, 0x1e, 0xff],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let t = match gfx
            .surface
            .as_ref()
            .expect("placeholder presented only with an attached surface")
            .get_current_texture()
        {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            _ => return,
        };
        let surface_view = t
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder =
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        gfx.blitter.copy(device, &mut encoder, &view, &surface_view);
        gfx.queue.submit([encoder.finish()]);
        gfx.queue.present(t);
    }

    /// Build the vello renderer (second GPU setup phase). Reuses the
    /// persisted driver pipeline cache when one exists for this adapter —
    /// on Android the GPU driver does not cache compiled pipelines between
    /// runs, so this turns multi-second repeat launches into fast ones.
    ///
    /// Runs on a **worker thread** (all inputs are owned clones): compiling
    /// vello's ~40 compute pipelines blocks for seconds on first launch, and
    /// doing that inline froze the event loop — no input, no lifecycle
    /// handling, just the placeholder frame. Off-thread the loop keeps
    /// pumping and the result is collected on the next iteration.
    fn build_renderer(
        device: wgpu::Device,
        cache_key: Option<String>,
        app: AndroidApp,
    ) -> Result<vello::Renderer, String> {
        let cache = cache_key.as_deref().and_then(|key| {
            let cache = load_pipeline_cache(&app, &device, key)?;
            log::info!("velvet: loaded persisted GPU pipeline cache '{key}'");
            Some(cache)
        });
        let started = Instant::now();
        let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            vello::Renderer::new(
                &device,
                vello::RendererOptions {
                    use_cpu: false,
                    // The engine only ever paints with `AaConfig::Area`;
                    // building the MSAA pipeline variants would add several
                    // seconds of driver shader compilation to startup.
                    antialiasing_support: vello::AaSupport::area_only(),
                    num_init_threads: None,
                    pipeline_cache: cache.clone(),
                },
            )
        }))
        .map_err(|p| format!("panic: {}", panic_msg(&p)))?
        .map_err(|e| e.to_string())?;
        log::info!(
            "velvet: vello renderer ready in {:.2}s",
            started.elapsed().as_secs_f64()
        );
        // Persist the (possibly fresh) cache for the next launch.
        if let (Some(key), Some(cache)) = (&cache_key, &cache) {
            save_pipeline_cache(&app, key, cache);
        }
        Ok(built)
    }

    /// Kick off (or collect) the background vello renderer build.
    /// Returns `Ok(Some(renderer))` when a build just finished successfully.
    fn poll_renderer_build(
        gfx: &mut Gfx,
        app: &AndroidApp,
        state: &mut Option<std::sync::mpsc::Receiver<Result<vello::Renderer, String>>>,
        attempts: &mut u32,
        next_attempt: &mut Option<Instant>,
    ) -> Result<Option<vello::Renderer>, bool> {
        // Collect a finished build.
        if let Some(rx) = state {
            match rx.try_recv() {
                Ok(Ok(renderer)) => {
                    *state = None;
                    return Ok(Some(renderer));
                }
                Ok(Err(err)) => {
                    *state = None;
                    *attempts += 1;
                    let attempts = *attempts;
                    log::error!(
                        "vello renderer creation failed (attempt {attempts}/{MAX_SETUP_ATTEMPTS}): {err}"
                    );
                    return Err(attempts >= MAX_SETUP_ATTEMPTS);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(None),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    // The worker died without a result (thread aborted).
                    *state = None;
                    *attempts += 1;
                    let attempts = *attempts;
                    log::error!(
                        "vello renderer build worker died (attempt {attempts}/{MAX_SETUP_ATTEMPTS})"
                    );
                    return Err(attempts >= MAX_SETUP_ATTEMPTS);
                }
            }
        }
        // Spawn a new build when the backoff allows it.
        if let Some(t) = next_attempt {
            if Instant::now() < *t {
                return Ok(None);
            }
            *next_attempt = None;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let device = gfx.device.clone();
        let cache_key = gfx.cache_key.clone();
        let app = app.clone();
        std::thread::Builder::new()
            .name("velvet-shader-build".into())
            .spawn(move || {
                let _ = tx.send(build_renderer(device, cache_key, app));
            })
            .ok();
        *state = Some(rx);
        Ok(None)
    }

    /// Load the persisted driver pipeline cache for `key`, if any.
    ///
    /// # Safety (contract of `Device::create_pipeline_cache`)
    /// The data fed here was produced by `PipelineCache::get_data` of the
    /// same wgpu version and written by `save_pipeline_cache` only.
    fn load_pipeline_cache(
        app: &AndroidApp,
        device: &wgpu::Device,
        key: &str,
    ) -> Option<wgpu::PipelineCache> {
        let dir = app.internal_data_path()?;
        let data = std::fs::read(dir.join(format!("{key}.bin"))).ok()?;
        // An invalid blob falls back to a fresh cache (`fallback: true`).
        Some(unsafe {
            device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                label: Some("velvet-pipeline-cache"),
                data: Some(&data),
                fallback: true,
            })
        })
    }

    /// Persist the driver pipeline cache atomically (tmp file + rename).
    fn save_pipeline_cache(app: &AndroidApp, key: &str, cache: &wgpu::PipelineCache) {
        let Some(data) = cache.get_data() else {
            return;
        };
        let Some(dir) = app.internal_data_path() else {
            return;
        };
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let tmp = dir.join(format!("{key}.tmp"));
        let dst = dir.join(format!("{key}.bin"));
        if std::fs::write(&tmp, data).is_ok() {
            let _ = std::fs::rename(&tmp, &dst);
        }
    }

    fn configure(gfx: &Gfx) {
        let Some(surface) = gfx.surface.as_ref() else {
            return;
        };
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
        surface.configure(&gfx.device, &config);
    }

    /// Re-attach the (kept-warm) GPU stack to a fresh `ANativeWindow`.
    ///
    /// This is the resume path (lock screen → unlock, app switch): the
    /// Surface is the only piece tied to the window — instance, adapter,
    /// device, compiled pipelines and the vello renderer are reused, so
    /// resume costs a surface creation + one frame instead of the full
    /// multi-second GPU re-initialization. `Err` means the fallback window
    /// offers nothing compatible and the caller should rebuild from scratch.
    fn attach_surface<W: HasWindowHandle>(
        g: &mut Gfx,
        probe: &BackendProbe,
        window: &W,
        win_w: u32,
        win_h: u32,
    ) -> Result<(), String> {
        let raw_window_handle = window.window_handle().map_err(|e| e.to_string())?.as_raw();
        let raw_display_handle = RawDisplayHandle::Android(AndroidDisplayHandle::new());
        let surface = unsafe {
            probe
                .instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(raw_display_handle),
                    raw_window_handle,
                })
                .map_err(|e| e.to_string())?
        };
        let caps = surface.get_capabilities(&g.adapter);
        // Same non-sRGB format constraint as `create_gfx` (see `create_target`).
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
        g.surface = Some(surface);
        if format != g.format {
            g.format = format;
            g.blitter = wgpu::util::TextureBlitter::new(&g.device, format);
        }
        // Resize the intermediate target to the CURRENT window size before
        // configuring: configuring the surface at the stale pre-suspend size
        // and presenting into it while the compositor animates the window
        // (notification panel closing) showed racing black-line artifacts.
        resize_gfx_no_configure(g, win_w, win_h);
        configure(g);
        Ok(())
    }

    /// Like `resize_gfx` but without reconfiguring the surface (used on the
    /// resume path before the fresh surface is configured).
    fn resize_gfx_no_configure(g: &mut Gfx, w: u32, h: u32) {
        let size = (w.max(1), h.max(1));
        if size != g.size {
            g.size = size;
            let (target, target_view) = create_target(&g.device, size);
            g.target = target;
            g.target_view = target_view;
        }
    }

    /// Describe a panic payload for logging (driver code may panic through
    /// wgpu's panic paths; `catch_unwind` turns those into backend skips).
    fn panic_msg(p: &Box<dyn std::any::Any + Send>) -> String {
        if let Some(s) = p.downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = p.downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic".to_string()
        }
    }

    /// Resolve a click to a launcher demo target: the tapped node (or any of
    /// its ancestors) carries an `id="demo-<name>"`.
    fn demo_target_from_click(doc: &Document, node: NodeId) -> Option<&'static str> {
        let mut ids: Vec<String> = Vec::new();
        if let Some(id) = doc.dom.node(node).element().and_then(|e| e.id()) {
            ids.push(id.to_string());
        }
        for a in doc.dom.ancestors(node) {
            if let Some(id) = doc.dom.node(a).element().and_then(|e| e.id()) {
                ids.push(id.to_string());
            }
        }
        DEMOS
            .iter()
            .find(|d| ids.iter().any(|id| *id == format!("demo-{d}")))
            .copied()
    }

    pub fn run(app: AndroidApp) {
        // Panic hook → logcat (stderr from a NativeActivity disappears).
        std::panic::set_hook(Box::new(|info| {
            log::error!("velvet panic: {info}");
        }));

        // Opened into the app (VIEW/SEND .html)? Otherwise start at the
        // launcher page.
        let mut page = match read_intent_html(&app) {
            Some(bytes) => {
                log::info!("velvet: opened .html from intent ({} bytes)", bytes.len());
                Page::File(String::from_utf8_lossy(&bytes).to_string())
            }
            None => Page::Launcher,
        };

        let mut doc: Option<Document> = None;
        let mut gfx: Option<Gfx> = None;
        let mut dpr = 1.0f32;
        // CSS-px scene + a device-scaled copy: the engine renders in CSS px
        // (`set_viewport` takes CSS px) and the scene is scaled by the DPR
        // into the device-sized target here.
        let mut scene = vello::Scene::new();
        let mut scaled_scene = vello::Scene::new();
        let start = Instant::now();
        let mut need_setup = true;
        // Probes are built lazily (Vulkan first; GLES only when Vulkan setup
        // fails) — requesting both adapters at launch costs several hundred
        // ms on some drivers.
        let mut probes: Vec<BackendProbe> = Vec::new();
        let mut probe_ix = 0usize;
        let wgpu_override = std::env::var("WGPU_BACKEND")
            .ok()
            .map(|b| b.to_ascii_lowercase());
        let mut setup_attempts = 0u32;
        let mut setup_gave_up = false;
        let mut setup_backoff_ms = 16u64;
        let mut rendered_frames = 0u32;
        let mut render_failures = 0u32;
        let mut frame_panics = 0u32;
        let mut gpu_errors_seen = 0u64;
        let mut error_frames = 0u32;
        let mut destroyed = false;
        // Window lifecycle flags set inside poll_events, handled after it.
        let mut init_window = false;
        let mut terminate_window = false;
        // Render one frame even when the engine reports nothing dirty (after
        // surface re-attachment the fresh window has no content yet).
        let mut force_repaint = false;
        // Background vello renderer build: `Some(rx)` while a worker compiles
        // shader pipelines. The main loop keeps pumping input + lifecycle
        // events meanwhile (the placeholder frame carries the screen).
        let mut renderer_build: Option<std::sync::mpsc::Receiver<Result<vello::Renderer, String>>> =
            None;
        let mut renderer_build_attempts = 0u32;
        let mut renderer_build_next: Option<Instant> = None;

        // Touch state for drag-to-scroll + tap disambiguation.
        let mut finger_down = false;
        let mut dragging = false;
        let mut drag_total = 0.0f32;
        let mut drag_accum = (0.0f32, 0.0f32);
        let mut last_pos = (0.0f32, 0.0f32);

        loop {
            // Frame pump. When the document is idle we block on OS events
            // (input, lifecycle) instead of spinning at 125 Hz: a static
            // screen costs no ticks, no scene encoding, no GPU work, no
            // presents — and on a phone, no battery. While animations run (or
            // setup/placeholder phases are active) we pump at frame rate; a
            // pending delayed animation wakes us exactly when it starts.
            let pump_timeout = if need_setup && !setup_gave_up && app.native_window().is_some() {
                // Setup epoch in flight (fresh window, bounded retries with
                // backoff): keep the loop moving.
                Some(Duration::from_millis(8))
            } else if gfx.is_none() || gfx.as_ref().unwrap().surface.is_none() {
                // No GPU stack yet, setup gave up, or the window is gone
                // (backgrounded / lock screen) with the warm stack parked:
                // nothing productive to do — block until lifecycle events
                // (InitWindow wakes the whole pipeline).
                None
            } else if gfx.as_ref().unwrap().renderer.is_none() {
                // Placeholder phase: the vello renderer compiles on a worker
                // thread. Events (input, lifecycle) wake the looper instantly
                // regardless of this timeout; it only bounds the idle wait.
                Some(Duration::from_millis(16))
            } else {
                // Evaluated at the CURRENT clock (not the last tick's): after
                // a blocking wait the last-ticked clock is stale, and
                // animations that came into flight meanwhile would read as
                // "idle" — the loop would sleep until their END and they
                // would jump to the final frame instead of playing.
                let now = start.elapsed().as_secs_f64();
                if doc.as_ref().map(|d| d.is_busy_at(now)).unwrap_or(true) {
                    // Animation frame pump: target the configured frame
                    // interval (VELVET_MAX_FPS, default 60) rather than every
                    // frame the GPU can manage — CSS animations gain nothing
                    // above that, the extra presents cost battery, and
                    // rapid-fire presents while the compositor resizes the
                    // surface (notification panel closing) can surface as
                    // racing-line tearing artifacts.
                    Some(Duration::from_secs_f64(velvet_core::frame_interval_secs()))
                } else {
                    match doc.as_ref().and_then(|d| d.next_wake(now)) {
                        Some(t) => Some(Duration::from_secs_f64((t - now).clamp(0.004, 1.0))),
                        None => None, // fully idle: block until the OS sends an event
                    }
                }
            };
            // Fresh clock for this iteration's tick/input/render work (the
            // pump above may have blocked for the whole frame interval).
            let now = start.elapsed().as_secs_f64();
            let mut input_batch: Vec<(MotionAction, f32, f32)> = Vec::new();
            let mut back_pressed = false;
            app.poll_events(pump_timeout, |event| match event {
                PollEvent::Main(MainEvent::InitWindow { .. }) => {
                    // A fresh ANativeWindow. Handled after the pump: attach
                    // the warm GPU stack to it, or start the setup epoch when
                    // there is none (first launch, device lost, backend
                    // fallback).
                    init_window = true;
                }
                PollEvent::Main(MainEvent::WindowResized { .. }) => {
                    if let Some(g) = gfx.as_mut() {
                        if let Some(w) = app.native_window() {
                            resize_gfx(g, w.width().max(1) as u32, w.height().max(1) as u32);
                        }
                        if let Some(doc) = doc.as_mut() {
                            doc.set_viewport(g.size.0 as f32 / dpr, g.size.1 as f32 / dpr, dpr);
                        }
                        force_repaint = true;
                    }
                }
                PollEvent::Main(MainEvent::RedrawNeeded { .. }) => {
                    if let Some(g) = gfx.as_mut() {
                        if let Some(w) = app.native_window() {
                            resize_gfx(g, w.width().max(1) as u32, w.height().max(1) as u32);
                        }
                        if let Some(doc) = doc.as_mut() {
                            doc.set_viewport(g.size.0 as f32 / dpr, g.size.1 as f32 / dpr, dpr);
                        }
                        // The compositor explicitly wants a frame — present
                        // even if the engine thinks nothing changed.
                        force_repaint = true;
                    }
                }
                PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                    // The window is going away (lock screen, backgrounding).
                    // Drop ONLY the surface: device, pipelines and the vello
                    // renderer stay warm so unlock/resume is not a re-launch.
                    terminate_window = true;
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
                        let more = iter.next(|e| match e {
                            InputEvent::MotionEvent(m) => {
                                if m.pointer_count() > 0 {
                                    let p = m.pointer_at_index(0);
                                    input_batch.push((m.action(), p.x(), p.y()));
                                }
                                InputStatus::Handled
                            }
                            InputEvent::KeyEvent(k) => {
                                let is_back = matches!(k.action(), KeyAction::Down)
                                    && matches!(k.key_code(), Keycode::Back);
                                // From a demo/file page Back returns to the
                                // launcher (consumed); at the launcher it
                                // falls through to the platform, which
                                // finishes the activity as usual.
                                if is_back && !matches!(page, Page::Launcher) {
                                    back_pressed = true;
                                    InputStatus::Handled
                                } else {
                                    InputStatus::Unhandled
                                }
                            }
                            _ => InputStatus::Unhandled,
                        });
                        if !more {
                            break;
                        }
                    }
                }
                _ => {}
            });
            if destroyed {
                break;
            }

            // Window lifecycle handling (deferred from the pump above).
            if terminate_window {
                terminate_window = false;
                if let Some(g) = gfx.as_mut() {
                    log::info!("velvet: window gone — GPU stack kept warm for resume");
                    g.surface = None;
                }
            }
            if init_window {
                init_window = false;
                if gfx
                    .as_ref()
                    .map(|g| g.device_lost.load(Ordering::Relaxed))
                    .unwrap_or(false)
                {
                    // The device died while we were away — nothing warm to
                    // attach; fall through to a full re-initialization.
                    gfx = None;
                    // A stale build result belongs to the dead GPU stack — drop it.
                    renderer_build = None;
                    renderer_build_attempts = 0;
                    renderer_build_next = None;
                }
                if let Some(g) = gfx.as_mut() {
                    let probe_ix = g.probe_ix;
                    let attached = probes
                        .get(probe_ix)
                        .ok_or_else(|| "probe no longer available".to_string())
                        .and_then(|probe| {
                            let window = app
                                .native_window()
                                .ok_or_else(|| "no native window after InitWindow")?;
                            attach_surface(
                                g,
                                probe,
                                &window,
                                window.width().max(1) as u32,
                                window.height().max(1) as u32,
                            )
                        });
                    match attached {
                        Ok(()) => {
                            if let Some(w) = app.native_window() {
                                resize_gfx(g, w.width().max(1) as u32, w.height().max(1) as u32);
                            }
                            if let Some(doc) = doc.as_mut() {
                                doc.set_viewport(g.size.0 as f32 / dpr, g.size.1 as f32 / dpr, dpr);
                            }
                            log::info!("velvet: resumed — GPU stack re-attached in place");
                            force_repaint = true;
                        }
                        Err(err) => {
                            log::warn!(
                                "velvet: surface re-attach failed ({err}) — full GPU re-init"
                            );
                            gfx = None;
                            // A stale build result belongs to the dead GPU stack — drop it.
                            renderer_build = None;
                            renderer_build_attempts = 0;
                            renderer_build_next = None;
                            need_setup = true;
                            setup_attempts = 0;
                            setup_gave_up = false;
                            setup_backoff_ms = 16;
                        }
                    }
                } else {
                    // No warm GPU stack (first launch, device loss, backend
                    // fallback): start a fresh setup epoch. Probes are kept —
                    // instances/adapters are reusable across device losses.
                    need_setup = true;
                    setup_attempts = 0;
                    setup_gave_up = false;
                    setup_backoff_ms = 16;
                }
            }

            // Back navigation: return to the launcher page.
            if back_pressed {
                page = Page::Launcher;
                if let (Some(doc), Some(g)) = (doc.as_mut(), gfx.as_ref()) {
                    let info = gfx
                        .as_ref()
                        .map(|g| g.adapter_info.clone())
                        .unwrap_or_default();
                    load_page(
                        &app,
                        doc,
                        &page,
                        &info,
                        g.size.0 as f32 / dpr,
                        g.size.1 as f32 / dpr,
                        dpr,
                        start.elapsed().as_secs_f64(),
                    );
                }
            }

            // Lazily create GPU + document once a native window exists.
            if need_setup && !setup_gave_up {
                if let Some(window) = app.native_window() {
                    // Build the probe for the current index on demand (Vulkan
                    // first; GLES is only probed when Vulkan setup fails).
                    while probes.len() <= probe_ix {
                        let Some(p) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                next_probe(probes.len(), wgpu_override.as_deref())
                            }))
                            .unwrap_or(None)
                        else {
                            break;
                        };
                        probes.push(p);
                    }
                    if probe_ix >= probes.len() {
                        setup_gave_up = true;
                        log::error!(
                            "velvet: every GPU backend failed setup; staying alive but black"
                        );
                        show_toast(&app, "velvet: GPU setup failed on all backends".into());
                        continue;
                    }
                    let probe = &probes[probe_ix];
                    let (ww, wh) = (window.width().max(1) as u32, window.height().max(1) as u32);
                    let created = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        create_gfx(probe, probe_ix, &window, ww, wh)
                    }))
                    .unwrap_or_else(|p| Err(format!("panic: {}", panic_msg(&p))));
                    match created {
                        Ok(g) => {
                            dpr = app
                                .config()
                                .density()
                                .map(|d| d as f32 / 160.0)
                                .unwrap_or(1.0)
                                .max(1.0);
                            if doc.is_none() {
                                let mut d = Document::new();
                                register_assets(&app, &mut d);
                                doc = Some(d);
                            }
                            if let Some(doc) = doc.as_mut() {
                                load_page(
                                    &app,
                                    doc,
                                    &page,
                                    &probe.info,
                                    g.size.0 as f32 / dpr,
                                    g.size.1 as f32 / dpr,
                                    dpr,
                                    start.elapsed().as_secs_f64(),
                                );
                            }
                            log::info!(
                                "velvet initialized via {}: {}x{} px, dpr {dpr:.2} — rendering first frame",
                                probe.label,
                                g.size.0,
                                g.size.1
                            );
                            gfx = Some(g);
                            need_setup = false;
                            setup_attempts = 0;
                            setup_backoff_ms = 16;
                            rendered_frames = 0;
                            render_failures = 0;
                            frame_panics = 0;
                            gpu_errors_seen = 0;
                            error_frames = 0;
                        }
                        Err(err) => {
                            // Retry a bounded number of times with backoff —
                            // a failed attempt frees its surface/device, so
                            // a tight retry loop would hammer the driver.
                            // Once the budget is spent, try the next backend
                            // probe instead of giving up on the GPU.
                            setup_attempts += 1;
                            log::error!(
                                "GPU setup failed on {} (attempt {setup_attempts}/{MAX_SETUP_ATTEMPTS}): {err}",
                                probe.label
                            );
                            if setup_attempts >= MAX_SETUP_ATTEMPTS {
                                let skipped = probe.label;
                                probe_ix += 1;
                                setup_attempts = 0;
                                if probe_ix < probes.len() {
                                    log::info!(
                                        "velvet: falling back from {skipped} to {}",
                                        probes[probe_ix].label
                                    );
                                    show_toast(
                                        &app,
                                        format!(
                                            "velvet: {skipped} unavailable, trying {}",
                                            probes[probe_ix].label
                                        ),
                                    );
                                }
                            } else {
                                std::thread::sleep(Duration::from_millis(setup_backoff_ms));
                                setup_backoff_ms = (setup_backoff_ms * 2).min(512);
                            }
                            continue;
                        }
                    }
                }
            }

            // Second setup phase: compile the vello renderer on a worker
            // thread (its pipelines dominate launch time; the placeholder
            // frame above already gave the app visible content, and the loop
            // stays responsive to input meanwhile). Uses the same bounded
            // retry budget with non-blocking backoff and falls back to the
            // next backend on sustained failure.
            if !need_setup && !setup_gave_up {
                if let Some(g) = gfx.as_mut() {
                    if g.renderer.is_none() {
                        match poll_renderer_build(
                            g,
                            &app,
                            &mut renderer_build,
                            &mut renderer_build_attempts,
                            &mut renderer_build_next,
                        ) {
                            Ok(Some(renderer)) => {
                                g.renderer = Some(renderer);
                                // The first content frame can paint now even
                                // if every dirty flag was already consumed.
                                force_repaint = true;
                            }
                            Ok(None) => {}
                            Err(fallback) => {
                                if fallback {
                                    probe_ix += 1;
                                    gfx = None;
                                    // A stale build result belongs to the dead GPU stack — drop it.
                                    renderer_build = None;
                                    renderer_build_attempts = 0;
                                    renderer_build_next = None;
                                    need_setup = true;
                                    continue;
                                }
                                renderer_build_next =
                                    Some(Instant::now() + Duration::from_millis(setup_backoff_ms));
                                setup_backoff_ms = (setup_backoff_ms * 2).min(512);
                            }
                        }
                    }
                }
            }

            // Input batch → engine pointer events (touch → hover emulation,
            // drag → scroll, release → clicks). Input arrives in window
            // pixels; the engine works in CSS px — convert by the DPR.
            let mut clicked: Option<&'static str> = None;
            if let Some(doc) = doc.as_mut() {
                for (action, x, y) in input_batch.drain(..) {
                    let (x, y) = (x / dpr, y / dpr);
                    match action {
                        MotionAction::Down => {
                            finger_down = true;
                            dragging = false;
                            drag_total = 0.0;
                            drag_accum = (0.0, 0.0);
                            last_pos = (x, y);
                            doc.pointer_move(x, y);
                            doc.pointer_down(x, y);
                        }
                        MotionAction::Move | MotionAction::HoverMove => {
                            if finger_down {
                                let dx = x - last_pos.0;
                                let dy = y - last_pos.1;
                                last_pos = (x, y);
                                drag_accum.0 += dx;
                                drag_accum.1 += dy;
                                drag_total += dx.abs() + dy.abs();
                                // Within the slop the finger is still a press:
                                // hover follows it. Past the slop it is a drag:
                                // hover must NOT move across the content (a
                                // moving finger used to restyle — and fully
                                // re-layout — the document on every 120 Hz
                                // touch sample, the bulk of the scroll jank).
                                if !dragging && drag_total <= DRAG_SLOP_PX {
                                    doc.pointer_move(x, y);
                                }
                                if drag_total > DRAG_SLOP_PX {
                                    dragging = true;
                                    // The innermost scrollable container under
                                    // the finger scrolls; the engine falls back
                                    // to the root viewport scroll by itself.
                                    let dx = -drag_accum.0;
                                    let dy = -drag_accum.1;
                                    doc.scroll(x, y, dx, dy);
                                    drag_accum = (0.0, 0.0);
                                }
                            } else {
                                doc.pointer_move(x, y);
                            }
                        }
                        MotionAction::Up | MotionAction::Cancel => {
                            let events = doc.pointer_up(x, y);
                            finger_down = false;
                            // Touch devices have no persistent hover: a lifted
                            // finger must not leave the tapped element styled
                            // as :hover forever.
                            doc.pointer_leave();
                            if !dragging {
                                for ev in events {
                                    if let UiEvent::Click { node, .. } = ev {
                                        if let Some(demo) = demo_target_from_click(doc, node) {
                                            clicked = Some(demo);
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            if let Some(demo) = clicked {
                log::info!("velvet: launcher → demo '{demo}'");
                page = Page::Demo(demo);
                if let (Some(doc), Some(g)) = (doc.as_mut(), gfx.as_ref()) {
                    let info = g.adapter_info.clone();
                    load_page(
                        &app,
                        doc,
                        &page,
                        &info,
                        g.size.0 as f32 / dpr,
                        g.size.1 as f32 / dpr,
                        dpr,
                        start.elapsed().as_secs_f64(),
                    );
                }
            }

            // Tick + render. `now` was computed at the top of the iteration —
            // it drives the animation clock and the idle wake-up schedule.
            if gfx
                .as_ref()
                .map(|g| g.device_lost.load(Ordering::Relaxed))
                .unwrap_or(false)
            {
                log::error!("velvet: GPU device lost — reinitializing");
                gfx = None;
                // A stale build result belongs to the dead GPU stack — drop it.
                renderer_build = None;
                renderer_build_attempts = 0;
                renderer_build_next = None;
                need_setup = true;
                setup_attempts = 0;
                continue;
            }
            let mut backend_failed = false;
            if let (Some(doc), Some(g)) = (doc.as_mut(), gfx.as_mut()) {
                if g.surface.is_none() {
                    // Window gone; lifecycle handling owns re-attachment.
                    std::thread::sleep(Duration::from_millis(16));
                } else {
                    // Panic guard: wgpu raises some surface-validation problems
                    // as panics (e.g. "Surface is not configured for
                    // presentation" from get_current_texture). A panic here must
                    // never take the app down — contain it, reconfigure the
                    // surface, and if it keeps happening fall back to the next
                    // backend.
                    let frame = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                        || -> Result<(), String> {
                            // Render when the engine changed something OR when a
                            // lifecycle event explicitly asked for a frame (fresh
                            // surface, compositor RedrawNeeded). An idle document
                            // costs nothing — no scene encoding, no GPU passes, no
                            // presents; the compositor keeps showing the last frame.
                            let needs_repaint = doc.tick(now) || std::mem::take(&mut force_repaint);
                            if needs_repaint {
                                // Vello pipelines may still be compiling (the renderer
                                // is the second setup phase); the placeholder frame
                                // carries the screen until then.
                                let Some(renderer) = g.renderer.as_mut() else {
                                    return Ok(());
                                };
                                let Some(surface) = g.surface.as_ref() else {
                                    return Ok(());
                                };
                                scene.reset();
                                doc.render(&mut scene);
                                // The scene is authored in CSS px; scale it into the
                                // device-pixel target (see `set_viewport`).
                                scaled_scene.reset();
                                scaled_scene
                                    .append(&scene, Some(peniko::kurbo::Affine::scale(dpr as f64)));
                                match surface.get_current_texture() {
                                    wgpu::CurrentSurfaceTexture::Success(t)
                                    | wgpu::CurrentSurfaceTexture::Suboptimal(t) => {
                                        let surface_view = t
                                            .texture
                                            .create_view(&wgpu::TextureViewDescriptor::default());
                                        let params = vello::RenderParams {
                                            base_color: peniko::Color::from_rgba8(
                                                255, 255, 255, 255,
                                            ),
                                            width: g.size.0.max(1),
                                            height: g.size.1.max(1),
                                            antialiasing_method: vello::AaConfig::Area,
                                        };
                                        renderer
                                            .render_to_texture(
                                                &g.device,
                                                &g.queue,
                                                &scaled_scene,
                                                &g.target_view,
                                                &params,
                                            )
                                            .map_err(|e| e.to_string())?;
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
                                        render_failures = 0;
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
                            Ok(())
                        },
                    ));
                    // Distinguish a contained panic from a failed render: panics
                    // count against the frame-panic budget, render errors against
                    // the render-failure budget. Both fall back to the next
                    // backend when sustained.
                    match frame {
                        Err(payload) => {
                            frame_panics += 1;
                            log::error!(
                            "velvet: frame panicked (#{frame_panics}/{MAX_FRAME_PANICS}): {} — reconfiguring surface",
                            panic_msg(&payload)
                        );
                            // The surface state is suspect after a mid-frame panic:
                            // reconfigure (or rebuild at the current window size).
                            if let Some(w) = app.native_window() {
                                let ww = w.width().max(1) as u32;
                                let wh = w.height().max(1) as u32;
                                if (ww, wh) != g.size {
                                    resize_gfx(g, ww, wh);
                                } else {
                                    configure(g);
                                }
                            }
                            if frame_panics >= MAX_FRAME_PANICS {
                                log::error!("velvet: repeated frame panics — falling back");
                                backend_failed = true;
                            }
                        }
                        Ok(Err(render_err)) => {
                            // Logged (rate-limited), not immediately fatal: the
                            // next frame retries. Sustained failure means this
                            // backend is unusable — fall back instead of spinning
                            // forever.
                            render_failures += 1;
                            if render_failures <= 5 || render_failures % 120 == 0 {
                                log::error!(
                                "vello render_to_texture failed (#{render_failures}): {render_err}"
                            );
                            }
                            if render_failures >= MAX_RENDER_FAILURES {
                                log::error!("velvet: sustained render failures — falling back");
                                backend_failed = true;
                            }
                        }
                        Ok(Ok(())) => {}
                    }
                    // Uncaptured-error accounting: some broken backends never
                    // make `render_to_texture` return Err — every dispatch just
                    // logs a validation error (invalid pipeline etc.) and the
                    // frame presents nothing (black screen). Watch the error
                    // counter's per-frame delta and fall back on consecutive
                    // error-carrying frames.
                    let errs = g.gpu_errors.load(Ordering::Relaxed);
                    if errs > gpu_errors_seen {
                        gpu_errors_seen = errs;
                        error_frames += 1;
                        if error_frames == 1 || error_frames % 10 == 0 {
                            log::error!(
                            "velvet: GPU errors on {error_frames} consecutive frames — falling back soon"
                        );
                        }
                        if error_frames >= MAX_ERROR_FRAMES {
                            log::error!("velvet: sustained GPU errors — falling back");
                            backend_failed = true;
                        }
                    } else {
                        error_frames = 0;
                    }
                }
            } else {
                std::thread::sleep(Duration::from_millis(16));
            }
            if backend_failed {
                gfx = None;
                // A stale build result belongs to the dead GPU stack — drop it.
                renderer_build = None;
                renderer_build_attempts = 0;
                renderer_build_next = None;
                need_setup = true;
                probe_ix += 1;
                setup_attempts = 0;
                continue;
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
