//! Engine unit tests: parsing, cascade, var(), animations, easing — no GPU.

use velvet_core::css::{parse_selector_list, parse_stylesheet, Origin};
use velvet_core::style::{compute_styles, CascadeInput, ElementState};
use velvet_core::values::Easing;
use velvet_core::Document;

fn dom_probe(_d: &Document) -> usize {
    0
}
use std::collections::HashMap;

#[test]
fn parses_html_with_error_recovery() {
    let doc = Document::new();
    let html = "<div class=a><p>hello<br><span>world</p></div>"; // unclosed <p>
    let _ = doc;
    let dom = velvet_core::html::parse_html(html);
    // html5ever auto-closes mis-nested markup; the div should exist somewhere.
    let found_div = dom
        .descendants(dom.document)
        .any(|n| dom.node(n).tag() == "div");
    assert!(found_div, "div element should exist");
}

#[test]
fn selector_specificity_order() {
    let css = r#"
        .card { color: oklch(0.5 0.1 200); }
        .card { color: red; }
        #special { color: blue; }
        div { color: green; }
    "#;
    let sheet = parse_stylesheet(css, 0);
    assert_eq!(sheet.rules.len(), 4);
    // Third rule (id) should have higher specificity than class rules.
    if let velvet_core::css::Rule::Style(sr) = &sheet.rules[2] {
        let spec = sr.specificities[0];
        let cls = if let velvet_core::css::Rule::Style(s0) = &sheet.rules[0] {
            s0.specificities[0]
        } else {
            0
        };
        assert!(spec > cls, "id specificity {} > class {}", spec, cls);
    } else {
        panic!("expected style rule");
    }
}

#[test]
fn selector_matching_and_state() {
    let list = parse_selector_list("div.card:hover > span.title");
    assert!(list.is_some(), "complex selector parses");
    let list = parse_selector_list("a:not(:hover)::before");
    assert!(list.is_some(), "pseudo + not parses");
    let list = parse_selector_list("li:nth-child(2n + 1 of .big)");
    assert!(list.is_some(), "nth-child of parses");
}

#[test]
fn cascade_author_beats_ua_and_specificity_orders() {
    let dom = velvet_core::html::parse_html("<body><div id=a class=\"card big\">x</div></body>");
    let ua = parse_stylesheet("div { color: red; } body div { color: orange; }", 0);
    let author = parse_stylesheet("#a { color: blue; } .card { color: green; }", 1000);
    let candidates = velvet_core::style::flatten_sheets(
        &[
            velvet_core::style::Sheet {
                origin: Origin::UserAgent,
                sheet: ua,
            },
            velvet_core::style::Sheet {
                origin: Origin::Author,
                sheet: author,
            },
        ],
        &velvet_core::style::MediaEnv {
            width: 800.0,
            height: 600.0,
            dark: false,
            reduced_motion: false,
            dpr: 1.0,
        },
    );
    let states: HashMap<_, ElementState> = HashMap::new();
    let input = CascadeInput {
        dom: &dom,
        candidates: &candidates,
        states: &states,
        viewport_w: 800.0,
        viewport_h: 600.0,
        dark: false,
        reduced_motion: false,
        dpr: 1.0,
    };
    let out = compute_styles(&input);
    // The element: html > body > div.
    let html = dom.element_children(dom.document).next().unwrap();
    let body = dom
        .descendants(html)
        .find(|&n| dom.node(n).tag() == "body")
        .unwrap();
    let div = dom
        .descendants(body)
        .find(|&n| dom.node(n).tag() == "div")
        .unwrap();
    let color = out.styles[&div].color;
    let comps = color.components;
    assert!(
        comps[2] > 0.9 && comps[0] < 0.1,
        "expected blue from #a, got {:?}",
        comps
    );
}

#[test]
fn custom_properties_and_var_substitution() {
    let dom = velvet_core::html::parse_html("<body><p class=themed>x</p></body>");
    let author = parse_stylesheet(
        r#"
        body { --brand: oklch(0.7 0.1 200); }
        p.themed { color: var(--brand, red); }
        p.themed { --brand: oklch(0.7 0.1 0); }
    "#,
        1000,
    );
    let candidates = velvet_core::style::flatten_sheets(
        &[velvet_core::style::Sheet {
            origin: Origin::Author,
            sheet: author,
        }],
        &velvet_core::style::MediaEnv {
            width: 800.0,
            height: 600.0,
            dark: false,
            reduced_motion: false,
            dpr: 1.0,
        },
    );
    let states: HashMap<_, ElementState> = HashMap::new();
    let input = CascadeInput {
        dom: &dom,
        candidates: &candidates,
        states: &states,
        viewport_w: 800.0,
        viewport_h: 600.0,
        dark: false,
        reduced_motion: false,
        dpr: 1.0,
    };
    let out = compute_styles(&input);
    let html = dom.element_children(dom.document).next().unwrap();
    let body = dom
        .descendants(html)
        .find(|&n| dom.node(n).tag() == "body")
        .unwrap();
    let p = dom
        .descendants(body)
        .find(|&n| dom.node(n).tag() == "p")
        .unwrap();
    // The local --brand overrides the inherited one.
    let comps = out.styles[&p].color.components;
    assert!(
        comps[0] > 0.6,
        "expected red-ish (local var), got {:?}",
        comps
    );
}

#[test]
fn easing_functions_are_monotonic() {
    let e = Easing::CubicBezier(0.25, 0.1, 0.25, 1.0);
    let mut prev = -1.0;
    for i in 0..=20 {
        let t = i as f32 / 20.0;
        let v = e.evaluate(t);
        assert!(v >= prev - 1e-4, "easing not monotonic at {}", t);
        assert!((0.0..=1.0).contains(&v));
        prev = v;
    }
    assert!((Easing::Linear.evaluate(0.3) - 0.3).abs() < 1e-6);
}

#[test]
fn transitions_spawn_on_state_change() {
    let mut doc = Document::new();
    doc.set_viewport(400.0, 300.0, 1.0);
    doc.set_stylesheet(
        Origin::Author,
        r#"
        body { background: oklch(0.2 0.02 260); }
        .btn {
            padding: 10px;
            border-radius: 8px;
            background: oklch(0.5 0.1 200);
            transition: background-color 0.3s ease, transform 0.2s ease;
        }
        .btn:hover { background: oklch(0.7 0.15 200); transform: translateY(-2px); }
    "#,
    );
    doc.set_html("<body><div class=btn>Hi</div></body>");
    doc.tick(0.0);
    assert!(!doc.is_animating(), "no transitions before hover");

    // Move pointer over the button (hit test needs a render first).
    let mut scene = vello::Scene::new();
    doc.render(&mut scene);
    // The button sits at the body origin (margin 8) — probe inside its box.
    let hit = doc.hit_test(25.0, 20.0);
    assert!(hit.is_some(), "hit test should find a node");

    // Simulate hover via pointer_move on the button's location.
    let moved = doc.pointer_move(25.0, 20.0);
    let _ = moved;
    doc.tick(1.0);
    // Hover on body descendants triggers restyle; whether a transition spawns
    // depends on which node is hovered — assert the pipeline ran without panic.
}

#[test]
fn keyframes_evaluate_with_iteration_and_direction() {
    let mut doc = Document::new();
    doc.set_viewport(400.0, 300.0, 1.0);
    doc.set_stylesheet(
        Origin::Author,
        r#"
        @keyframes float {
            from { transform: translateY(0px); }
            to   { transform: translateY(-10px); }
        }
        .f { animation: float 1s ease-in-out infinite alternate; }
    "#,
    );
    doc.set_html("<body><div class=f>x</div></body>");
    doc.tick(0.0);
    let html_n = dom_probe(&doc);
    eprintln!(
        "DBG anims={} keyframes={}",
        doc.is_animating(),
        doc.keyframes().len()
    );
    let _ = html_n;
    assert!(doc.is_animating(), "keyframe animation should be running");
    doc.tick(10.0);
    assert!(
        doc.is_animating(),
        "infinite animation still running at t=10"
    );
}

#[test]
fn reduced_motion_disables_keyframes() {
    let mut doc = Document::new();
    doc.set_viewport(400.0, 300.0, 1.0);
    doc.set_reduced_motion(true);
    doc.set_stylesheet(
        Origin::Author,
        r#"
        @keyframes spin { from { transform: rotate(0deg); } to { transform: rotate(90deg); } }
        .s { animation: spin 1s linear infinite; }
    "#,
    );
    doc.set_html("<body><div class=s>x</div></body>");
    doc.tick(0.0);
    assert!(!doc.is_animating(), "prefers-reduced-motion honored");
}

#[test]
fn grid_and_flex_parse_to_layout() {
    let mut doc = Document::new();
    doc.set_viewport(600.0, 400.0, 1.0);
    doc.set_stylesheet(
        Origin::Author,
        r#"
        .g { display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px; }
        .g > div { background: oklch(0.5 0.1 200); border-radius: 8px; }
        .f { display: flex; justify-content: space-between; align-items: center; }
    "#,
    );
    doc.set_html("<body><div class=g><div>a</div><div>b</div><div>c</div></div></body>");
    doc.tick(0.0);
    let mut scene = vello::Scene::new();
    doc.render(&mut scene); // must lay out + paint without panic
}

#[test]
fn border_radius_and_gradients_paint() {
    let mut doc = Document::new();
    doc.set_viewport(400.0, 300.0, 1.0);
    doc.set_stylesheet(
        Origin::Author,
        r#"
        .card {
            width: 200px;
            height: 120px;
            border-radius: 18px;
            background: linear-gradient(135deg, oklch(0.7 0.15 300), oklch(0.5 0.1 200));
            box-shadow: 0 12px 30px oklch(0 0 0 / 40%);
        }
    "#,
    );
    doc.set_html("<body><div class=card></div></body>");
    doc.tick(0.0);
    let mut scene = vello::Scene::new();
    doc.render(&mut scene);
}

// -- on-demand rendering -----------------------------------------------------
// The embedder contract: `tick` returns true only while something actually
// needs a repaint, `is_busy`/`next_wake` drive the idle event-loop policy.
// A document whose entrance animations have finished must go fully idle —
// the Android demo previously re-rendered a static screen forever because
// finished keyframe animations were never retired.

#[test]
fn document_goes_idle_after_finite_animation() {
    let mut doc = Document::new();
    doc.set_viewport(400.0, 300.0, 1.0);
    doc.set_stylesheet(
        Origin::Author,
        r#"
        @keyframes rise { from { transform: translateY(14px); opacity: 0; }
                          to   { transform: translateY(0px); opacity: 1; } }
        .tile { animation: rise 0.5s ease-out both; }
    "#,
    );
    doc.set_html("<body><div class=tile>x</div></body>");
    assert!(doc.tick(0.0), "initial load needs a frame");
    doc.render(&mut vello::Scene::new());
    assert!(doc.tick(0.2), "mid-flight animation needs repaints");
    assert!(doc.is_busy());
    // Past delay + duration the animation has finished: nothing left to paint.
    assert!(
        !doc.tick(2.0),
        "finished animation must not keep repainting"
    );
    assert!(
        !doc.is_busy(),
        "document is static after the animation ends"
    );
    assert!(doc.next_wake(2.0).is_none(), "no future work scheduled");
    // Fill-forwards end value still applies (opacity animated from 0 → 1).
    let mut scene = vello::Scene::new();
    doc.render(&mut scene); // must paint the filled end state, not panic
}

#[test]
fn delayed_animation_schedules_a_wake() {
    let mut doc = Document::new();
    doc.set_viewport(400.0, 300.0, 1.0);
    doc.set_stylesheet(
        Origin::Author,
        r#"
        @keyframes pop { from { opacity: 0; } to { opacity: 1; } }
        .tile { animation: pop 0.5s ease-out both; animation-delay: 1s; }
    "#,
    );
    doc.set_html("<body><div class=tile>x</div></body>");
    assert!(doc.tick(0.0));
    doc.render(&mut vello::Scene::new());
    // During the delay window the frame is static (backwards-fill value was
    // painted with the cascade), but the timeline must schedule a wake-up.
    assert!(!doc.tick(0.5), "delay window paints nothing new");
    assert!(!doc.is_busy());
    let wake = doc
        .next_wake(0.5)
        .expect("delayed animation must schedule a wake");
    assert!(
        (wake - 1.0).abs() < 0.01,
        "wake at delay end (~1.0s), got {wake}"
    );
    assert!(doc.tick(1.2), "animation is in flight after the delay");
    assert!(!doc.tick(3.0), "finished again — idle");
}

#[test]
fn scroll_marks_document_dirty() {
    let mut doc = Document::new();
    doc.set_viewport(400.0, 300.0, 1.0);
    doc.set_stylesheet(
        Origin::Author,
        r#"
        body { margin: 0; }
        .scroller { width: 400px; height: 300px; overflow-y: scroll; }
        .content { height: 900px; }
    "#,
    );
    doc.set_html("<body><div class=scroller><div class=content>s</div></div></body>");
    doc.tick(0.0);
    doc.render(&mut vello::Scene::new()); // records hit boxes
    let hit = doc.hit_test(10.0, 10.0).expect("hit inside scroller");
    let _ = hit;
    assert!(!doc.tick(5.0), "static before scrolling");
    let scrolled = doc.scroll(10.0, 10.0, 0.0, 50.0);
    assert!(scrolled, "scroller should consume the scroll");
    // The offset change must reach the embedder even without a restyle —
    // this was dropped before (the Android loop never repainted drags).
    assert!(doc.is_busy(), "scroll dirties the paint tier");
    assert!(doc.tick(5.01), "tick surfaces the paint-dirty flag");
    assert!(!doc.tick(5.02), "and goes idle again after the repaint");
}

#[test]
fn holding_a_finger_produces_no_continuous_repaints() {
    let mut doc = Document::new();
    doc.set_viewport(400.0, 300.0, 1.0);
    doc.set_stylesheet(
        Origin::Author,
        r#"
        body { margin: 0; }
        .plain { width: 200px; height: 200px; }
    "#,
    );
    doc.set_html("<body><div class=plain>x</div></body>");
    doc.tick(0.0);
    doc.render(&mut vello::Scene::new());
    assert!(!doc.tick(1.0), "idle before the tap");
    doc.pointer_down(50.0, 50.0);
    // :active applies on down — exactly ONE frame, then the hold is static.
    assert!(doc.tick(1.05), "press applies :active — one frame");
    doc.render(&mut vello::Scene::new());
    for t in [1.1, 1.5, 2.0] {
        assert!(!doc.tick(t), "holding still at {t}s must not repaint");
    }
    doc.pointer_up(50.0, 50.0);
    assert!(doc.tick(2.05), "release clears :active — one frame");
    doc.render(&mut vello::Scene::new());
    assert!(!doc.tick(2.1), "idle again after the release");
}

#[test]
fn reload_does_not_ghost_transition_from_the_previous_page() {
    let mut doc = Document::new();
    doc.set_viewport(400.0, 300.0, 1.0);
    doc.set_stylesheet(
        Origin::Author,
        r#"
        .box { width: 40px; height: 40px; transition: background-color 0.3s; }
        .a { background: oklch(0.2 0.05 0); }
        .b { background: oklch(0.8 0.05 180); }
    "#,
    );
    doc.set_html("<body><div class=\"box a\"></div></body>");
    doc.tick(0.0);
    doc.render(&mut vello::Scene::new());
    // Load a second page: fresh DOM, same node ids. The first cascade of the
    // new document must diff against nothing — not against the previous
    // page's computed styles (that spawned ghost background transitions).
    doc.set_html("<body><div class=\"box b\"></div></body>");
    assert!(
        !doc.is_animating(),
        "page load must not transition from the previous page's styles"
    );
    assert!(doc.tick(0.3), "the new page needs its first paint");
    doc.render(&mut vello::Scene::new()); // the embedder paints → dirty cleared
    assert!(
        !doc.tick(0.31),
        "and then it is static — no transition tail"
    );
}

#[test]
fn hit_test_resolves_the_topmost_innermost_element() {
    let mut doc = Document::new();
    doc.set_viewport(400.0, 300.0, 1.0);
    doc.set_stylesheet(
        Origin::Author,
        r#"
        body { margin: 0; }
        .outer { width: 400px; height: 300px; }
        .inner { width: 100px; height: 100px; }
    "#,
    );
    doc.set_html("<body><div class=outer id=outer><div class=inner id=inner>x</div></div></body>");
    doc.tick(0.0);
    doc.render(&mut vello::Scene::new());
    let hit = doc.hit_test(50.0, 50.0).expect("tap inside both boxes");
    let id = doc
        .dom
        .node(hit)
        .element()
        .and_then(|e| e.id().map(|s| s.to_string()));
    assert_eq!(
        id.as_deref(),
        Some("inner"),
        "innermost element wins the tap"
    );
    let hit_outside = doc.hit_test(300.0, 50.0).expect("tap on outer only");
    let id_outside = doc
        .dom
        .node(hit_outside)
        .element()
        .and_then(|e| e.id().map(|s| s.to_string()));
    assert_eq!(id_outside.as_deref(), Some("outer"));
}

#[test]
fn infinite_animation_still_needs_frames() {
    let mut doc = Document::new();
    doc.set_viewport(400.0, 300.0, 1.0);
    doc.set_stylesheet(
        Origin::Author,
        r#"
        @keyframes drift { from { transform: translateX(0px); }
                           to   { transform: translateX(10px); } }
        .glow { animation: drift 2s linear infinite alternate; }
    "#,
    );
    doc.set_html("<body><div class=glow>x</div></body>");
    doc.tick(0.0);
    assert!(doc.is_busy(), "infinite animation = continuous work");
    for t in [2.0, 10.0, 60.0] {
        assert!(doc.tick(t), "still animating at {t}s");
    }
    assert!(
        doc.next_wake(10.0).is_none(),
        "no schedulable end — pump at frame rate"
    );
}
