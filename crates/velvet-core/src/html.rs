//! HTML5 parsing: bridges `html5ever`'s spec-compliant tokenizer/tree builder
//! (including error recovery) into our DOM.

use crate::dom::{Dom, NodeData, NodeId};
use html5ever::interface::{Attribute, ElementFlags, NodeOrText, QualName, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use std::cell::RefCell;

/// Owned element-name wrapper so `elem_name` can return data without borrowing
/// the sink (the DOM arena lives in a RefCell).
#[derive(Debug, Clone)]
pub struct SinkElemName(QualName);

impl html5ever::interface::ElemName for SinkElemName {
    fn ns(&self) -> &html5ever::Namespace {
        &self.0.ns
    }
    fn local_name(&self) -> &html5ever::LocalName {
        &self.0.local
    }
}

pub struct HtmlSink {
    dom: RefCell<Dom>,
    qual_names: RefCell<Vec<Option<QualName>>>,
}

impl HtmlSink {
    pub fn new() -> Self {
        HtmlSink {
            dom: RefCell::new(Dom::new()),
            qual_names: RefCell::new(Vec::new()),
        }
    }
}

impl Default for HtmlSink {
    fn default() -> Self {
        Self::new()
    }
}

impl TreeSink for HtmlSink {
    type Handle = NodeId;
    type Output = Dom;
    type ElemName<'a> = SinkElemName;

    fn finish(self) -> Self::Output {
        self.dom.into_inner()
    }

    fn parse_error(&self, _msg: std::borrow::Cow<'static, str>) {}

    fn get_document(&self) -> Self::Handle {
        self.dom.borrow().document
    }

    fn elem_name<'a>(&'a self, target: &'a Self::Handle) -> Self::ElemName<'a> {
        let q = self.qual_names.borrow()[*target].clone().unwrap();
        SinkElemName(q)
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        _flags: ElementFlags,
    ) -> Self::Handle {
        let tag = name.local.to_string();
        let attrs: Vec<(String, String)> = attrs
            .into_iter()
            .map(|a| {
                let key = a.name.local.to_string();
                (key.to_ascii_lowercase(), a.value.to_string())
            })
            .collect();
        let mut dom = self.dom.borrow_mut();
        let id = dom.alloc(NodeData::Element(crate::dom::ElementData {
            name: tag,
            attrs,
        }));
        drop(dom);
        let mut qn = self.qual_names.borrow_mut();
        while qn.len() <= id {
            qn.push(None);
        }
        qn[id] = Some(name);
        id
    }

    fn create_comment(&self, text: StrTendril) -> Self::Handle {
        self.dom
            .borrow_mut()
            .alloc(NodeData::Comment(text.to_string()))
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> Self::Handle {
        self.dom
            .borrow_mut()
            .alloc(NodeData::Comment(String::new()))
    }

    fn append(&self, parent: &Self::Handle, child: NodeOrText<Self::Handle>) {
        match child {
            NodeOrText::AppendNode(n) => {
                self.dom.borrow_mut().append_child(*parent, n);
            }
            NodeOrText::AppendText(t) => {
                let mut dom = self.dom.borrow_mut();
                // Coalesce with a previous text sibling (html5ever sends text in chunks).
                let last = dom.node(*parent).last_child;
                if last != crate::dom::NO_NODE && dom.node(last).is_text() {
                    if let NodeData::Text(existing) = &mut dom.node_mut(last).data {
                        existing.push_str(&t);
                        return;
                    }
                }
                let n = dom.alloc(NodeData::Text(t.to_string()));
                dom.append_child(*parent, n);
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Self::Handle,
        prev_element: &Self::Handle,
        child: NodeOrText<Self::Handle>,
    ) {
        if self.dom.borrow().parent(*element).is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        _name: StrTendril,
        _public_id: StrTendril,
        _system_id: StrTendril,
    ) {
        self.dom.borrow_mut().alloc(NodeData::Doctype);
    }

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        *target
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Self::Handle, new_node: NodeOrText<Self::Handle>) {
        match new_node {
            NodeOrText::AppendNode(n) => {
                self.dom.borrow_mut().insert_before(*sibling, n);
            }
            NodeOrText::AppendText(t) => {
                let mut dom = self.dom.borrow_mut();
                let prev = dom.nodes[*sibling].prev_sibling;
                if prev != crate::dom::NO_NODE && dom.node(prev).is_text() {
                    if let NodeData::Text(existing) = &mut dom.node_mut(prev).data {
                        existing.push_str(&t);
                        return;
                    }
                }
                let n = dom.alloc(NodeData::Text(t.to_string()));
                dom.insert_before(*sibling, n);
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<Attribute>) {
        let mut dom = self.dom.borrow_mut();
        if let NodeData::Element(el) = &mut dom.node_mut(*target).data {
            for a in attrs {
                let key = a.name.local.to_string().to_ascii_lowercase();
                if !el.attrs.iter().any(|(k, _)| *k == key) {
                    el.attrs.push((key, a.value.to_string()));
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        self.dom.borrow_mut().remove_from_parent(*target);
    }

    fn reparent_children(&self, node: &Self::Handle, new_parent: &Self::Handle) {
        let kids: Vec<NodeId> = self.dom.borrow().children(*node).collect();
        let mut dom = self.dom.borrow_mut();
        for k in kids {
            dom.append_child(*new_parent, k);
        }
    }

    fn is_mathml_annotation_xml_integration_point(&self, _handle: &Self::Handle) -> bool {
        false
    }
}

/// Parse an HTML document string into a DOM. Spec-accurate error recovery included.
pub fn parse_html(input: &str) -> Dom {
    let sink = HtmlSink::new();
    let parser = html5ever::driver::parse_document(sink, html5ever::driver::ParseOpts::default());
    parser.one(input)
}

/// Parse a document fragment (context semantics simplified).
pub fn parse_fragment(input: &str) -> Dom {
    parse_html(input)
}
