//! Dev-only layout dumper: loads an HTML file, runs cascade+layout and prints
//! paragraph boxes + element geometry. No GPU needed — layout is pure CPU.
//! Usage: dump_layout <page.html> [W] [H] [--check] [--styles]

use velvet_core::Document;

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let check = args.iter().any(|a| a == "--check");
    let styles = args.iter().any(|a| a == "--styles");
    args.retain(|a| !a.starts_with("--"));
    let path = args.first().expect("page.html");
    let w: f32 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(360.0);
    let h: f32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(780.0);
    // Optional "--tap x,y" / "--hover x,y" after the size args.
    let mut tap: Option<(f32, f32)> = None;
    let mut hover: Option<(f32, f32)> = None;
    let mut no_settle = false;
    let mut i = 3;
    while i < args.len() {
        if args[i] == "--tap" {
            let v = args[i + 1].clone();
            let (x, y) = v.split_once(',').unwrap();
            tap = Some((x.parse().unwrap(), y.parse().unwrap()));
            i += 2;
        } else if args[i] == "--hover" {
            let v = args[i + 1].clone();
            let (x, y) = v.split_once(',').unwrap();
            hover = Some((x.parse().unwrap(), y.parse().unwrap()));
            i += 2;
        } else if args[i] == "--no-settle" {
            no_settle = true;
            i += 1;
        } else {
            i += 1;
        }
    }

    let mut doc = Document::new();
    for weight in [400usize, 500, 600, 700] {
        let p = format!(
            "{}/../velvet/assets/fonts/Inter-latin-{}-normal.ttf",
            env!("CARGO_MANIFEST_DIR"),
            weight
        );
        let bytes = std::fs::read(&p).unwrap();
        doc.register_font_as(bytes.clone(), "Inter", Some(weight as f32));
        doc.register_font_as(bytes.clone(), "sans-serif", Some(weight as f32));
        doc.register_font_as(bytes.clone(), "system-ui", Some(weight as f32));
        if weight == 400 {
            doc.register_font_as(bytes, "monospace", Some(400.0));
        }
    }
    let html = std::fs::read_to_string(&path).unwrap();
    let dark = !html.contains("data-theme=\"light\"");
    doc.set_theme(dark);
    doc.set_viewport(w, h, 1.0);
    doc.set_html(&html);
    doc.tick(10.0); // settle entrance animations
    doc.render(&mut vello::Scene::new()); // force cascade + layout

    println!("== viewport {}x{}", w, h);
    for n in doc.dom.descendants(doc.dom.document) {
        if let Some(e) = doc.dom.node(n).element() {
            let cls = e.attr("class").unwrap_or("").to_string();
            if cls.contains("box") || cls.contains("pill") {
                let st = doc.effective_styles().get(&n).cloned();
                if let Some(st) = st {
                    println!(
                        "  {} transform={:?} opacity={}",
                        cls, st.transform, st.opacity
                    );
                }
            }
        }
    }
    {
        println!("== pseudo boxes:");
        let layout = doc.render_debug_layout();
        for ((n, p), g) in layout.pseudo_geometry.iter() {
            let cls = doc
                .dom
                .node(*n)
                .element()
                .and_then(|e| e.attr("class"))
                .unwrap_or("")
                .to_string();
            let content = doc
                .pseudo_style_of(*n, *p)
                .and_then(|s| s.content.clone())
                .unwrap_or_default();
            let info = doc
                .pseudo_style_of(*n, *p)
                .map(|s| {
                    let layers: Vec<String> = s
                        .background
                        .iter()
                        .map(|l| {
                            format!(
                                "color={:?} image={}",
                                l.color.map(|c| (
                                    (c.components[0] * 255.0) as u8,
                                    (c.components[1] * 255.0) as u8,
                                    (c.components[2] * 255.0) as u8
                                )),
                                l.image.is_some()
                            )
                        })
                        .collect();
                    format!(
                        "radius={:?} display={:?} layers=[{}]",
                        s.radius[0],
                        s.display,
                        layers.join(", ")
                    )
                })
                .unwrap_or_default();
            println!(
                "  pseudo {:?} {}.{}  {:?}  content={:?} {}",
                p,
                doc.dom.node(*n).tag(),
                cls,
                (g.x, g.y, g.w, g.h),
                content,
                info
            );
        }
    }
    if styles {
        println!("== styles:");
        for n in doc.dom.descendants(doc.dom.document) {
            if let Some(e) = doc.dom.node(n).element() {
                let c = e.attr("class").unwrap_or("").to_string();
                let id = e.id().unwrap_or("").to_string();
                if c.is_empty() && id.is_empty() {
                    continue;
                }
                if let Some(st) = doc.effective_styles().get(&n) {
                    println!(
                        "  {:?<14} display={:?} w={:?} h={:?} pos={:?} ar={:?}",
                        format!("{id}.{c}"),
                        st.display,
                        st.width,
                        st.height,
                        st.position,
                        st.aspect_ratio
                    );
                }
            }
        }
        return;
    }
    println!("== paragraphs (owner, x, y, w, h):");
    for (o, x, y, pw, ph) in doc.paragraph_debug() {
        println!(
            "  para {:?<14} {:7.1} {:7.1} {:7.1}x{:6.1}",
            desc(&doc, o),
            x,
            y,
            pw,
            ph
        );
    }
    if check {
        println!("== paragraph overflow check:");
        let mut bad = 0;
        for (o, x, y, pw, ph) in doc.paragraph_debug() {
            let Some((gx, gy, gw, gh)) = doc.geometry_of(o) else {
                continue;
            };
            // List markers legitimately sit left of their list item box.
            if x < gx - 1.0 {
                continue;
            }
            if pw > gw + 1.0 || ph > gh + 1.5 {
                bad += 1;
                println!(
                    "  OVERFLOW {:?<16} para {}x{} at {},{} vs box {}x{} at {},{}",
                    desc(&doc, o),
                    pw,
                    ph,
                    x,
                    y,
                    gw,
                    gh,
                    gx,
                    gy
                );
            }
        }
        println!("  {} overflowing paragraphs", bad);
        return;
    }
    println!("== element geometry:");
    dump_geo(
        &doc,
        doc.dom.element_children(doc.dom.document).next().unwrap(),
        0,
    );
}

fn desc(doc: &Document, n: velvet_core::dom::NodeId) -> String {
    let d = doc.dom.node(n);
    let mut s = d.tag().to_string();
    if let Some(e) = d.element() {
        if let Some(id) = e.id() {
            s.push_str(&format!("#{}", id));
        }
        if let Some(c) = e.attr("class") {
            s.push_str(&format!(".{}", c.replace(' ', ".")));
        }
    }
    s
}

fn dump_geo(doc: &Document, n: velvet_core::dom::NodeId, depth: usize) {
    let Some((x, y, w, h)) = doc.geometry_of(n) else {
        return;
    };
    if x > 5000.0 || y > 5000.0 {
        return;
    }
    println!(
        "  {: <width$}{:<20} {:7.1} {:7.1} {:7.1}x{:6.1}",
        "",
        desc(doc, n),
        x,
        y,
        w,
        h,
        width = depth * 2
    );
    for c in doc.dom.element_children(n) {
        dump_geo(doc, c, depth + 1);
    }
}
