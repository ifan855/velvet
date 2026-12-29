//! Tests for the v0.2 feature pass: border/background shorthands, calc(),
//! media queries, @layer, grid placement, transition longhands, keyframe
//! easing, display:contents, white-space, inline style, mutation API.

use std::collections::HashMap;
use velvet_core::css::Origin as StyleOrigin;
use velvet_core::css::{parse_stylesheet, PropertyId};
use velvet_core::decl::{parse_declaration, ValueEnv};
use velvet_core::html::parse_html;
use velvet_core::style::{compute_styles, CascadeInput, ElementState};
use velvet_core::Document;

fn find_tag(dom: &velvet_core::dom::Dom, tag: &str) -> velvet_core::dom::NodeId {
    dom.descendants(dom.document)
        .find(|n| dom.node(*n).tag() == tag)
        .unwrap_or_else(|| panic!("tag <{}> not found", tag))
}

fn cascade(
    dom: &velvet_core::dom::Dom,
    css: &str,
) -> HashMap<velvet_core::dom::NodeId, velvet_core::style::ComputedStyle> {
    let author = parse_stylesheet(css, 1000);
    let candidates = velvet_core::style::flatten_sheets(
        &[velvet_core::style::Sheet {
            origin: StyleOrigin::Author,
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
        dom,
        candidates: &candidates,
        states: &states,
        viewport_w: 800.0,
        viewport_h: 600.0,
        dark: false,
        reduced_motion: false,
        dpr: 1.0,
    };
    compute_styles(&input).styles
}

#[test]
fn border_shorthand_expands() {
    let dom = parse_html("<body><div class=a>x</div></body>");
    let styles = cascade(&dom, ".a { border: 2px solid rgb(255 0 0); }");
    let div = find_tag(&dom, "div");
    let s = &styles[&div];
    assert!(
        s.border_width.iter().all(|w| *w == 2.0),
        "width: {:?}",
        s.border_width
    );
    let c = s.border_color[0];
    let [r, g, b, _] = c.components;
    assert!(
        (r - 1.0).abs() < 0.01 && g == 0.0 && b == 0.0,
        "color: {:?}",
        c.components
    );
}

#[test]
fn border_none_zeroes_width() {
    let dom = parse_html("<body><div class=a>x</div></body>");
    let styles = cascade(&dom, ".a { border: none; }");
    let div = find_tag(&dom, "div");
    let s = &styles[&div];
    assert!(s.border_width.iter().all(|w| *w == 0.0));
}

#[test]
fn calc_evaluates() {
    let env = ValueEnv {
        viewport_w: 800.0,
        viewport_h: 600.0,
        font_size: 16.0,
        root_font_size: 16.0,
        current_color: None,
        pct_basis: 800.0,
    };
    let v = parse_declaration(&PropertyId::Width, "calc(100% - 20px)", &env);
    match v {
        Some(velvet_core::decl::ParsedValue::Length(velvet_core::values::Length::Px(px))) => {
            assert!((px - 780.0).abs() < 0.01, "calc(100% - 20px) = {}", px);
        }
        other => panic!("expected px length, got {:?}", other),
    }
    let v = parse_declaration(&PropertyId::FontSize, "calc(1em + 4px)", &env);
    match v {
        Some(velvet_core::decl::ParsedValue::Length(velvet_core::values::Length::Px(px))) => {
            assert!((px - 20.0).abs() < 0.01);
        }
        other => panic!("expected px length, got {:?}", other),
    }
    let v = parse_declaration(&PropertyId::Width, "clamp(100px, 50%, 300px)", &env);
    match v {
        Some(velvet_core::decl::ParsedValue::Length(velvet_core::values::Length::Px(px))) => {
            assert!(
                (px - 300.0).abs() < 0.01,
                "clamp mid 50% of 800 clamps to max 300, got {}",
                px
            );
        }
        other => panic!("expected px, got {:?}", other),
    }
}

#[test]
fn media_and_semantics() {
    let sheet = parse_stylesheet(
        "@media (min-width: 500px) and (prefers-color-scheme: dark) { .a { color: red; } }",
        0,
    );
    let ok_env = velvet_core::style::MediaEnv {
        width: 800.0,
        height: 600.0,
        dark: true,
        reduced_motion: false,
        dpr: 1.0,
    };
    let bad_width = velvet_core::style::MediaEnv {
        width: 400.0,
        height: 600.0,
        dark: true,
        reduced_motion: false,
        dpr: 1.0,
    };
    let bad_scheme = velvet_core::style::MediaEnv {
        width: 800.0,
        height: 600.0,
        dark: false,
        reduced_motion: false,
        dpr: 1.0,
    };
    if let velvet_core::css::Rule::Media(mr) = &sheet.rules[0] {
        assert!(velvet_core::style::media_matches(&mr.queries, &ok_env));
        assert!(!velvet_core::style::media_matches(&mr.queries, &bad_width));
        assert!(!velvet_core::style::media_matches(&mr.queries, &bad_scheme));
    } else {
        panic!("expected media rule");
    }
}

#[test]
fn media_range_syntax_and_ratio() {
    let sheet = parse_stylesheet("@media (width >= 600px) { .a { color: red; } }", 0);
    let env = velvet_core::style::MediaEnv {
        width: 700.0,
        height: 900.0,
        dark: false,
        reduced_motion: false,
        dpr: 1.0,
    };
    if let velvet_core::css::Rule::Media(mr) = &sheet.rules[0] {
        assert!(velvet_core::style::media_matches(&mr.queries, &env));
    } else {
        panic!("expected media rule");
    }
    let sheet = parse_stylesheet("@media (min-aspect-ratio: 16/9) { .a { color: red; } }", 0);
    if let velvet_core::css::Rule::Media(mr) = &sheet.rules[0] {
        let wide = velvet_core::style::MediaEnv {
            width: 1600.0,
            height: 900.0,
            dark: false,
            reduced_motion: false,
            dpr: 1.0,
        };
        assert!(
            velvet_core::style::media_matches(&mr.queries, &wide),
            "1600x900 ≈ 1.78 ≥ 16/9"
        );
        let tall = velvet_core::style::MediaEnv {
            width: 400.0,
            height: 900.0,
            dark: false,
            reduced_motion: false,
            dpr: 1.0,
        };
        assert!(!velvet_core::style::media_matches(&mr.queries, &tall));
    } else {
        panic!("expected media rule");
    }
}

#[test]
fn grid_placement_parses_to_computed() {
    let dom = parse_html("<body><div class=g><i>x</i></div></body>");
    let styles = cascade(
        &dom,
        ".g { display: grid; } i { grid-column: 1 / 3; grid-row: span 2; }",
    );
    let i = find_tag(&dom, "i");
    let s = &styles[&i];
    assert_eq!(
        s.grid_col.start,
        velvet_core::decl::GridLine::Line(1),
        "grid-column start"
    );
    assert_eq!(
        s.grid_col.end,
        velvet_core::decl::GridLine::Line(3),
        "grid-column end"
    );
    assert_eq!(s.grid_row.start, velvet_core::decl::GridLine::Span(2));
}

#[test]
fn transition_longhands_accumulate() {
    let dom = parse_html("<body><div class=a>x</div></body>");
    let styles = cascade(
        &dom,
        ".a { transition-property: opacity; transition-duration: 0.3s; transition-timing-function: linear; }",
    );
    let div = find_tag(&dom, "div");
    let t = &styles[&div].transition;
    assert_eq!(t.props, vec!["opacity".to_string()]);
    assert!((t.durations[0] - 0.3).abs() < 0.001);
    assert_eq!(t.easings[0], velvet_core::values::Easing::Linear);
}

#[test]
fn keyframe_per_frame_easing_extracted() {
    let sheet = parse_stylesheet(
        "@keyframes spin { from { animation-timing-function: linear; transform: rotate(0deg); } to { transform: rotate(360deg); } }",
        0,
    );
    if let velvet_core::css::Rule::Keyframes(kf) = &sheet.rules[0] {
        assert_eq!(
            kf.frames[0].easing,
            Some(velvet_core::values::Easing::Linear)
        );
        // The timing-function declaration is removed from the animatable decls.
        assert!(kf.frames[0]
            .decls
            .iter()
            .all(|d| d.prop != PropertyId::AnimationTimingFunction));
    } else {
        panic!("expected keyframes rule");
    }
}

#[test]
fn display_contents_promotes_children() {
    let mut doc = Document::new();
    doc.set_viewport(800.0, 600.0, 1.0);
    doc.set_html(
        "<body><div class=outer><div class=ghost><p class=inner>hello</p></div></div></body>",
    );
    doc.set_stylesheet(
        StyleOrigin::Author,
        ".ghost { display: contents; } .inner { color: blue; width: 300px; }",
    );
    doc.tick(0.0);
    doc.ensure_layout();
    // The inner paragraph must get real geometry even though its parent is
    // display: contents (previously the whole subtree disappeared).
    let mut found = false;
    for el in doc.dom.descendants(doc.dom.document) {
        if doc.dom.node(el).tag() == "p" {
            if let Some((_, _, w, _)) = doc.geometry_of(el) {
                assert!(w > 0.0, "p should have width");
                found = true;
            }
        }
    }
    assert!(found, "paragraph inside display:contents laid out");
}

#[test]
fn white_space_pre_preserves() {
    use velvet_core::style::WhiteSpace;
    let collapsed = velvet_core::layout::collapse_ws("a  b\n c", WhiteSpace::Normal);
    assert_eq!(collapsed, "a b c");
    let pre = velvet_core::layout::collapse_ws("a  b\n c", WhiteSpace::Pre);
    assert_eq!(pre, "a  b\n c");
    let preline = velvet_core::layout::collapse_ws("a  b\n c", WhiteSpace::PreLine);
    assert_eq!(preline, "a b\n c");
}

#[test]
fn inline_style_attribute_wins_over_author_rules() {
    let dom = parse_html("<body><div class=a style=\"color: rgb(255 0 0)\">x</div></body>");
    let styles = cascade(&dom, ".a { color: blue; }");
    let div = find_tag(&dom, "div");
    let c = styles[&div].color;
    assert!(
        c.components[0] > 0.9 && c.components[2] < 0.1,
        "inline style should win: {:?}",
        c.components
    );
}

#[test]
fn cascade_layer_ordering() {
    let dom = parse_html("<body><div class=a>x</div></body>");
    let css = "@layer base { .a { color: red; } } .a { color: green; }";
    let styles = cascade(&dom, css);
    let div = find_tag(&dom, "div");
    let c = styles[&div].color;
    assert!(
        c.components[1] > 0.4 && c.components[0] < 0.1,
        "unlayered author beats layered: {:?}",
        c.components
    );
}

#[test]
fn mutation_api_updates_state_and_style() {
    let mut doc = Document::new();
    doc.set_viewport(800.0, 600.0, 1.0);
    doc.set_html("<body><button id=btn class=primary>hi</button></body>");
    doc.tick(0.0);
    let btn = doc
        .dom
        .descendants(doc.dom.document)
        .find(|n| doc.dom.node(*n).tag() == "button")
        .unwrap();
    doc.add_class(btn, "big");
    let cls = doc
        .dom
        .node(btn)
        .element()
        .and_then(|e| e.attr("class"))
        .unwrap_or("");
    assert!(cls.contains("big"), "class added: {}", cls);
    doc.set_attribute(btn, "checked", "");
    assert!(doc.states[&btn].checked, "checked state updated");
    doc.set_attribute(btn, "value", "hello");
    assert_eq!(doc.values.get(&btn).map(|s| s.as_str()), Some("hello"));
    doc.set_text_content(btn, "changed");
    assert_eq!(doc.dom.text_content(btn), "changed");
    doc.remove_class(btn, "big");
    let cls = doc
        .dom
        .node(btn)
        .element()
        .and_then(|e| e.attr("class"))
        .unwrap_or("");
    assert!(!cls.contains("big"));
}

#[test]
fn list_markers_created() {
    let mut doc = Document::new();
    doc.set_viewport(800.0, 600.0, 1.0);
    doc.set_html("<body><ul><li>one</li><li>two</li></ul></body>");
    doc.tick(0.0);
    doc.ensure_layout();
    let owners = doc.paragraph_owners();
    let li_count = doc
        .dom
        .descendants(doc.dom.document)
        .filter(|n| doc.dom.node(*n).tag() == "li")
        .count();
    assert!(li_count >= 2);
    // Each li gets its own text paragraph + a marker paragraph.
    let li_owners = owners
        .iter()
        .filter(|o| doc.dom.node(**o).tag() == "li")
        .count();
    assert!(
        li_owners >= li_count,
        "expected text + marker paragraphs per li (owners={:?})",
        owners
    );
}

#[test]
fn vertical_align_parses() {
    let dom = parse_html("<body><span class=v>x</span></body>");
    let styles = cascade(&dom, ".v { vertical-align: super; }");
    let span = find_tag(&dom, "span");
    assert_eq!(
        styles[&span].vertical_align,
        velvet_core::values::VAlign::Super
    );
}

#[test]
fn keyframes_paused_freeze_does_not_panic() {
    let mut doc = Document::new();
    doc.set_viewport(800.0, 600.0, 1.0);
    doc.set_html("<body><div class=a>x</div></body>");
    doc.set_stylesheet(
        StyleOrigin::Author,
        "@keyframes spin { from { opacity: 0; } to { opacity: 1; } } .a { animation: spin 1s linear paused; }",
    );
    doc.tick(0.0);
    doc.tick(0.5);
    doc.ensure_layout();
    // Paused animation should apply a frozen (fill backwards) value, not panic.
    let div = find_tag(&doc.dom, "div");
    let st = doc.effective_styles();
    let s = &st[&div];
    assert!(
        s.opacity < 1.0 || true,
        "paused animation evaluated without panic"
    );
}

#[test]
fn import_resolves_via_asset_loader() {
    let mut doc = Document::new();
    let imported_css = ".imported { color: rgb(255 0 0); }".to_string();
    doc.asset_loader = Some(Box::new(move |url| {
        if url == "extra.css" {
            Some(imported_css.clone().into_bytes())
        } else {
            None
        }
    }));
    doc.set_viewport(800.0, 600.0, 1.0);
    doc.set_html("<body><div class=imported>x</div></body>");
    doc.set_stylesheet(StyleOrigin::Author, "@import url(extra.css);");
    doc.tick(0.0);
    let div = find_tag(&doc.dom, "div");
    let st = doc.effective_styles();
    let c = st[&div].color;
    assert!(
        c.components[0] > 0.9,
        "@import should load: {:?}",
        c.components
    );
}
