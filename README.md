<p align="center">
  <h1 align="center">velvet</h1>
  <p align="center">An embeddable HTML/CSS rendering engine built as a <strong>GUI toolkit</strong>.<br/>
  SDL3 + Rust. GPU-accelerated. No JavaScript.</p>
</p>

---

Velvet renders a carefully chosen subset of HTML/CSS — the parts real app UIs
actually use — with **browser-grade accuracy for everything it supports**, on
top of a fully GPU-accelerated pipeline. It embeds into your app like a GUI
toolkit: you hand it a window (or texture), HTML/CSS, and input events; it hands
you pixels and click events.

```
html5ever → cascade → taffy (flex/grid/block) → parley (text) → Vello (GPU paint)
```

| Layer | Crate |
|---|---|
| HTML5 parsing | `html5ever` (Servo) — spec tokenizer + tree builder incl. error recovery |
| Selectors / CSS tokens | `selectors` + `cssparser` (Servo's stylo family) |
| Layout | `taffy` — spec-compliant flexbox + grid + block |
| Text | `parley` — shaping, line breaking, bidi, variable fonts |
| Paint | **Vello on wgpu** — Vulkan/Metal/GL, Linux + Android |

Velvet owns: the SDL3 integration (window/surface/input/DPR), the restyle
pipeline, the animation driver (transitions + `@keyframes` with spec
before/after-change rules), the compositor road-map, and the embedder API.

## Highlights

- **First-class motion**: `transition`, `@keyframes`, `:hover`/`:active`/`:checked`
  interactions, individual `translate:`/`rotate:`/`scale:` properties — all
  flowing through one restyle chokepoint so *any* change animates correctly.
- **Modern paint**: oklch/oklab colors, linear/radial/conic gradients with
  perceptual interpolation, border radius with correct clipping, blurred
  box-shadows (GPU gaussian), `line-clamp`, `aspect-ratio`.
- **Dark mode**: `prefers-color-scheme` is first-class; so is
  `prefers-reduced-motion`.
- **No JS** (yet) — the architecture treats JS as just another producer of
  style changes; interactions today use the standard no-JS patterns
  (`:checked` + combinators, `details`/`summary`).

## Try it

```bash
# needs SDL3 on your system (or build with --features velvet-backend-sdl3/bundled)
cargo run -p velvet --bin velvet-demo hero
cargo run -p velvet --bin velvet-demo cards
cargo run -p velvet --bin velvet-demo controls
```

## Scope

The full HTML/CSS scope, tier list and explicit non-goals live in
[docs/SCOPE.md](docs/SCOPE.md). Short version: HTML5 parsing; full flexbox/grid;
block flow; positioning + stacking contexts; text with shaping/bidi; oklch
color; gradients; radius/shadows/filters; transforms (2D + 3D names); complete
transitions/animations; forms subset; `@media` incl. color-scheme and reduced
motion. Tier 2: `:has()`, container queries, `@property`, masks/blend modes,
subgrid, SVG icon subset, tables/floats.

## Accuracy

- Selector parsing/matching/specificity comes from Servo's `selectors` crate.
- Layout from `taffy`, which passes a large chunk of the CSS layout WPT suite.
- Golden-image render tests run the real engine headless on the GPU (lavapipe)
  in CI and compare against committed frames.
- Road-map: import the WPT subsets we claim and keep them green.

## Build

```bash
cargo build --workspace
cargo test --workspace      # unit + golden GPU tests (needs lavapipe in CI)
```

Linux: `libsdl3-dev` (or the `bundled` feature which builds SDL3 from the
vendored source). Android: `cargo ndk -t arm64-v8a build -p velvet-backend-sdl3
--features bundled` (CI does this on every push).

## Status

v0.1 walking skeleton: the whole pipeline is real and running — parse, cascade,
flex/grid layout, GPU paint, animations, SDL3 window, headless golden tests,
Linux + Android CI. Known gaps vs. the scope table are tracked in code comments
and issues; the next milestones are the compositor layer system (scroll
optimizations, backdrop-filter passes), stylo cascade integration, and the
inline-block/float work.

MIT licensed.
