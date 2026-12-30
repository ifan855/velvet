use selectors::context::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, SelectorCaches,
};
use selectors::matching::matches_selector;
use selectors::Element as _;
use velvet_core::css::parse_selector_list;
use velvet_core::html::parse_html;
use velvet_core::style::{ElementState, SelElementProxy};

#[test]
fn debug_root_sel() {
    let dom = parse_html("<html><body><p>x</p></body></html>");
    let html_n = dom.element_children(dom.document).next().unwrap();
    let states = std::collections::HashMap::new();
    let proxy = SelElementProxy {
        dom: &dom,
        id: html_n,
        states: &states,
        target_pseudo: None,
    };
    println!(
        "tag={} parent_is_doc={}",
        dom.node(html_n).tag(),
        dom.parent(html_n) == Some(dom.document)
    );
    println!("is_root={}", proxy.is_root());
    let list = parse_selector_list(":root").unwrap();
    println!("FIXED-CHECK");
    println!(
        "sels={} spec={} dbg={:?}",
        list.slice().len(),
        list.slice()[0].specificity(),
        list.slice()[0]
    );
    let mut caches = SelectorCaches::default();
    let mut ctx = MatchingContext::new(
        MatchingMode::Normal,
        None,
        &mut caches,
        selectors::context::QuirksMode::NoQuirks,
        NeedsSelectorFlags::No,
        MatchingForInvalidation::No,
    );
    println!(
        "match: {}",
        matches_selector(&list.slice()[0], 0, None, proxy, &mut ctx)
    );
}
