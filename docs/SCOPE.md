# Velvet — HTML & CSS Scope

Velvet is an embeddable HTML/CSS rendering engine built as a **GUI toolkit**, not a browser.
SDL3 + Rust, GPU-accelerated (wgpu), Linux + Android. No JavaScript (a later milestone —
the architecture is designed so JS becomes just another *producer* of style changes).

Guiding rules:

1. **The 90% rule** — we implement what Interop 2023–2025 focus areas + real app UIs use,
   not everything the spec contains.
2. **Accuracy over breadth** — anything in the engine is spec-accurate (validated against
   WPT subsets + Chrome pixel reftests). Anything outside fails loudly in debug builds.
3. **Design-first** — the feature set must be able to express 2026-grade app UI:
   oklch gradients, glassmorphism, spring-ish easing, 3D card flips, dark mode.

---

## 1. HTML scope

Parsing: full HTML5 tokenizer + tree construction (`html5ever`), including error
recovery, entities, void elements, mis-nesting tolerance — browser-grade tolerance of
broken markup from day one.

| Status | Elements |
|---|---|
| v1 | `div span section article header footer nav main aside p h1–h6 ul ol li br hr img a button label form input textarea select option progress details summary b strong i em u s small code pre mark blockquote figure figcaption` |
| Tier 2 | `table` family (basic auto layout), `dialog`, `input[type=number/date/color/file]`, `picture`/`srcset`, inline **SVG icon subset** (shapes, paths, gradients, clip, transforms — near-free on Vello) |
| Never (v1) | `iframe`, `canvas`, `video`/`audio` (until the JS/media milestone), `template`, `object`/`embed`, MathML, shadow DOM / web components, `contenteditable` |

Attributes: `id class style data-* hidden disabled checked value placeholder alt src
width/height tabindex title`, plus pass-through `role`/`aria-*` (a11y tree is on the
roadmap — it's a GUI toolkit).

DOM: a real DOM, not a render-tree shortcut — proper node types, `EventTarget` base,
capture/bubble event phases implemented now (the `:hover`/`:active`/`:checked` state
machinery and the future JS binding both want it).

## 2. CSS scope

### Selectors & cascade
- Type, class, ID, universal; all attribute selectors; combinators (` `, `>`, `+`, `~`);
  pseudo-classes `:hover :active :focus :focus-visible :focus-within :disabled :enabled
  :checked :root :empty :first/last/only-child :first/last/only-of-type :nth-child()/
  :nth-of-type() (An+B) :not()`; pseudo-elements `::before ::after ::placeholder`.
- Specificity, source order, `!important`, `inherit/initial/unset`, UA/embedder/author
  origins (the embedder origin is the toolkit's theme layer).
- Tier 2: `:has()`, `@layer`, `@container` + `cqw/cqi` units, `@scope`, `::selection`,
  `::marker`.

### Values, units, @rules
- Custom properties `var()` with inheritance + fallbacks; `@property` in tier 2.
- `calc() min() max() clamp()`.
- Units: `px em rem % deg/rad/turn s/ms fr vw/vh/vmin/vmax dvh/svh ch/ex`; px scaled by
  device pixel ratio; `env(safe-area-inset-*)`.
- `@media @keyframes @font-face @supports`; `@import` (synchronous, embedder-provided
  sheets only).
- Media features: `width/height/aspect-ratio orientation resolution`,
  `prefers-color-scheme` (dark mode is first-class), `prefers-reduced-motion`.

### Layout
- `display`: block, inline, inline-block, flow-root, flex, inline-flex, grid,
  inline-grid, none, contents.
- Flexbox: full spec. Grid: full spec (repeat/minmax/auto-fill/auto-fit, line + named
  placement, areas, span, implicit tracks, gap, alignment). Subgrid when our layout
  engine ships it.
- Block flow with **margin collapsing** (spec-accurate), BFC via `flow-root`.
- Position: static, relative, absolute, fixed, **sticky**; full **stacking-context**
  rules for z-index.
- `min/max-*`, `aspect-ratio`, `overflow` with engine-drawn scrollbars
  (`scrollbar-width`, `scrollbar-color`).
- Deferred: floats, multi-column, `writing-mode`, tables.

### Text & fonts
HarfBuzz-grade shaping, per-script fallback stacks (CJK/emoji/Arabic), **bidi** +
`direction: rtl`; font stacks, variable-font axes, `font-feature-settings`,
`font-variant-numeric` (tabular-nums), line-height, letter/word-spacing, text-align
(incl. justify), text-transform, full `text-decoration-*`, text-shadow, `white-space`
(all values), `overflow-wrap`/`word-break`, `text-overflow: ellipsis`, **`line-clamp`**
(incl. `-webkit-line-clamp`), vertical-align, caret-color, accent-color, user-select,
cursor.

### Color & paint (the "gorgeous" list)
- Color: hex, `rgb() hsl() hwb() lab/lch oklab/oklch() color() color-mix()`, currentColor
  — rendered in a wide-gamut, linear-light pipeline.
- Backgrounds: color, url() images (png/jpg/webp/gif-static), multiple layers, size /
  position / repeat / origin / clip.
- Gradients: linear, radial, **conic**; oklab/oklch/srgb interpolation per modern syntax.
- `border-radius` (elliptical + %, correct clipping interaction with `overflow`),
  `box-shadow` (multiple, inset, spread), `filter` (all standard fns + drop-shadow),
  **`backdrop-filter`** (blur/brightness/saturate/contrast — glassmorphism is a headline
  feature), `clip-path` basic shapes, opacity, visibility, object-fit/object-position,
  pointer-events.
- Tier 2: masks, blend modes, `background-clip: text`, border-image, `image-set()`.

### Transforms — first-class
All 2D + 3D functions, `transform-origin`, `perspective`, `backface-visibility`,
the **individual properties** `translate:` `rotate:` `scale:`, `will-change` honored as
layer promotion. `transform-style: flat` first, `preserve-3d` in tier 2.

### Transitions & animations — first-class, spec-accurate
- Transitions on all animatable properties; easings linear/ease*/steps()/cubic-bezier()
  (+ `linear()` tier 2); interpolation per the CSSWG per-property tables.
- `@keyframes` with per-keyframe easing, missing-keyframe synthesis, multiple concurrent
  animations, fill modes, direction, play-state.
- Interaction without JS: `:hover`/`:active` for press/release; click-toggled state via
  `:checked` + sibling combinators and `details`/`summary` — the standard no-JS patterns
  that work in real browsers too.
- Touch: tap produces transient hover+active emulation (like mobile Chrome).

### Restyle & animation architecture (the day-one commitment)
Every style invalidation — pseudo-class flips, class/attribute changes from the
embedder, media flips, font loads, later JS — flows through **one pipeline**:
*before-change style → compute → diff → spawn/retarget transitions* (spec rules,
including interrupted-transition restart from the current animated value).

Compositor split: `transform/translate/rotate/scale/opacity/filter/backdrop-filter/
clip-path` evaluated at vsync on the GPU path, no relayout; layout-affecting properties
animate on the main thread with per-frame layout, flagged by `will-change`.

### Forms (v1 subset)
`appearance: none`-styleable: text inputs (+ `::placeholder`), checkbox/radio
(custom-drawn, `:checked`-driven), range, textarea, select with engine-owned popup,
progress.

## 3. Rendering stack

| Layer | Crate |
|---|---|
| HTML parse | `html5ever` (Servo) |
| Selectors / CSS tokenization | `selectors` / `cssparser` (Servo's stylo family; full stylo cascade is milestone M1) |
| Layout | `taffy` (spec-compliant flexbox + grid + block) |
| Text | `parley` + shaping |
| Paint | **Vello on wgpu** (Vulkan/Metal/GL — Linux + Android) |

Velvet owns: SDL3 integration (window/surface/cursor/input/DPR), the compositor (layer
caching, dirty regions, backdrop-filter passes, scroll), the animation driver, the
embedder API, asset loading (memory + Android assets).

Targets: 120 fps compositor-only animations on mid-range Android; ~0 cost static frames;
~2–4 ms layout for 1k-node UIs on desktop.

## 4. Accuracy plan

1. WPT subsets for everything we claim (selectors, cascade, flex/grid, parsing,
   transforms, color) kept green in CI.
2. Pixel reftests against headless Chrome for visual features (small tolerance).
3. No feature ships without its test fixtures; demo pages only use tested features.

## 5. Explicit v1 non-goals

JS (milestone 2), canvas/video/audio, iframes, shadow DOM, floats & tables (tier 2),
scroll-driven timelines & view transitions (after JS), print, zoom, Houdini, full SVG
(icon subset only), contenteditable.

## 6. v0.1 skeleton status (this repo)

Walking skeleton: html5ever → cascade (subset) → taffy layout → parley text → Vello
paint; transitions + `@keyframes` + `:hover`/`:active` through the restyle chokepoint;
SDL3 window backend; headless GPU render test on Linux CI; Android cross-compile CI.
Known gaps vs the table above are tracked in code comments and the issue tracker.
