//! DOM tree: arena-allocated nodes with a real tree structure.
//! Designed JS-ready: every node can later become an `EventTarget`.

use std::collections::BTreeSet;

pub type NodeId = usize;
/// Sentinel for "no node".
pub const NO_NODE: NodeId = usize::MAX;

#[derive(Debug, Clone)]
pub enum NodeData {
    Document,
    Doctype,
    Element(ElementData),
    Text(String),
    Comment(String),
}

#[derive(Debug, Clone)]
pub struct ElementData {
    /// Lowercased tag name (e.g. "div").
    pub name: String,
    /// Attributes in source order.
    pub attrs: Vec<(String, String)>,
}

impl ElementData {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    pub fn id(&self) -> Option<&str> {
        self.attr("id")
    }
    pub fn class_list(&self) -> impl Iterator<Item = &str> {
        self.attr("class").unwrap_or("").split_ascii_whitespace()
    }
    pub fn has_class(&self, class: &str) -> bool {
        self.class_list().any(|c| c == class)
    }
    /// dataset keys (`data-*` attributes), with `data-` stripped and dashes mapped
    /// to camelCase, matching the DOM `dataset` API for future JS support.
    pub fn dataset(&self) -> Vec<(String, String)> {
        self.attrs
            .iter()
            .filter(|(k, _)| k.len() > 5 && k[..5].eq_ignore_ascii_case("data-"))
            .map(|(k, v)| {
                let rest = &k[5..];
                let mut out = String::with_capacity(rest.len());
                let mut upper = false;
                for c in rest.chars() {
                    if c == '-' {
                        upper = true;
                    } else if upper {
                        out.extend(c.to_uppercase());
                        upper = false;
                    } else {
                        out.push(c);
                    }
                }
                (out, v.clone())
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct Node {
    pub parent: NodeId,
    pub first_child: NodeId,
    pub last_child: NodeId,
    pub prev_sibling: NodeId,
    pub next_sibling: NodeId,
    pub data: NodeData,
}

impl Node {
    fn new(data: NodeData) -> Self {
        Node {
            parent: NO_NODE,
            first_child: NO_NODE,
            last_child: NO_NODE,
            prev_sibling: NO_NODE,
            next_sibling: NO_NODE,
            data,
        }
    }
    pub fn is_element(&self) -> bool {
        matches!(self.data, NodeData::Element(_))
    }
    pub fn is_text(&self) -> bool {
        matches!(self.data, NodeData::Text(_))
    }
    /// Element tag name, or "" for non-elements.
    pub fn tag(&self) -> &str {
        match &self.data {
            NodeData::Element(e) => &e.name,
            _ => "",
        }
    }
    pub fn element(&self) -> Option<&ElementData> {
        match &self.data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }
    pub fn element_mut(&mut self) -> Option<&mut ElementData> {
        match &mut self.data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }
    pub fn text(&self) -> Option<&str> {
        match &self.data {
            NodeData::Text(t) => Some(t),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Dom {
    pub nodes: Vec<Node>,
    pub document: NodeId,
}

impl Dom {
    pub fn new() -> Self {
        let mut nodes = Vec::new();
        nodes.push(Node::new(NodeData::Document));
        Dom { nodes, document: 0 }
    }

    pub fn alloc(&mut self, data: NodeData) -> NodeId {
        self.nodes.push(Node::new(data));
        self.nodes.len() - 1
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }
    pub fn node_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id]
    }

    pub fn is_element(&self, id: NodeId) -> bool {
        self.nodes[id].is_element()
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        let old_parent = self.nodes[child].parent;
        if old_parent != NO_NODE {
            self.detach(child);
        }
        let last = self.nodes[parent].last_child;
        self.nodes[child].parent = parent;
        self.nodes[child].prev_sibling = last;
        self.nodes[child].next_sibling = NO_NODE;
        if last != NO_NODE {
            self.nodes[last].next_sibling = child;
        } else {
            self.nodes[parent].first_child = child;
        }
        self.nodes[parent].last_child = child;
    }

    /// Insert `child` immediately before `sibling` (which must share the parent,
    /// or have no parent — html5ever may insert before a detached node).
    pub fn insert_before(&mut self, sibling: NodeId, child: NodeId) {
        let parent = self.nodes[sibling].parent;
        if self.nodes[child].parent != NO_NODE {
            self.detach(child);
        }
        if parent == NO_NODE {
            return; // detached: nothing to do
        }
        let prev = self.nodes[sibling].prev_sibling;
        self.nodes[child].parent = parent;
        self.nodes[child].prev_sibling = prev;
        self.nodes[child].next_sibling = sibling;
        self.nodes[sibling].prev_sibling = child;
        if prev != NO_NODE {
            self.nodes[prev].next_sibling = child;
        } else {
            self.nodes[parent].first_child = child;
        }
    }

    pub fn remove_from_parent(&mut self, child: NodeId) {
        if self.nodes[child].parent != NO_NODE {
            self.detach(child);
        }
    }

    fn detach(&mut self, child: NodeId) {
        let parent = self.nodes[child].parent;
        let prev = self.nodes[child].prev_sibling;
        let next = self.nodes[child].next_sibling;
        if prev != NO_NODE {
            self.nodes[prev].next_sibling = next;
        } else if parent != NO_NODE {
            self.nodes[parent].first_child = next;
        }
        if next != NO_NODE {
            self.nodes[next].prev_sibling = prev;
        } else if parent != NO_NODE {
            self.nodes[parent].last_child = prev;
        }
        self.nodes[child].parent = NO_NODE;
        self.nodes[child].prev_sibling = NO_NODE;
        self.nodes[child].next_sibling = NO_NODE;
    }

    pub fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut cur = self.nodes[id].first_child;
        std::iter::from_fn(move || {
            if cur == NO_NODE {
                None
            } else {
                let out = cur;
                cur = self.nodes[cur].next_sibling;
                Some(out)
            }
        })
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        let p = self.nodes[id].parent;
        if p == NO_NODE {
            None
        } else {
            Some(p)
        }
    }

    pub fn element_children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.children(id)
            .filter(move |&c| self.nodes[c].is_element())
    }

    /// Index of this element among its element siblings (for :nth-child).
    pub fn sibling_index(&self, id: NodeId) -> usize {
        let mut idx = 0;
        if let Some(p) = self.parent(id) {
            for c in self.element_children(p) {
                if c == id {
                    return idx;
                }
                idx += 1;
            }
        }
        idx
    }

    pub fn element_count(&self, id: NodeId) -> usize {
        self.parent(id)
            .map(|p| self.element_children(p).count())
            .unwrap_or(0)
    }

    /// Collect the classes of an element as a set (for has_class queries).
    pub fn class_set(&self, id: NodeId) -> BTreeSet<String> {
        self.nodes[id]
            .element()
            .map(|e| e.class_list().map(|s| s.to_string()).collect())
            .unwrap_or_default()
    }

    /// Depth-first iterator over element descendants of `root` (root itself excluded).
    pub fn descendants(&self, root: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut stack: Vec<NodeId> = self.element_children(root).collect::<Vec<_>>();
        stack.reverse();
        std::iter::from_fn(move || {
            let out = stack.pop()?;
            let kids: Vec<NodeId> = self.element_children(out).collect();
            for c in kids.into_iter().rev() {
                stack.push(c);
            }
            Some(out)
        })
    }

    /// Walk up from `id` to the root, returning ancestors (nearest first).
    pub fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut cur = self.nodes[id].parent;
        std::iter::from_fn(move || {
            if cur == NO_NODE {
                None
            } else {
                let out = cur;
                cur = self.nodes[cur].parent;
                Some(out)
            }
        })
    }

    /// Concatenated descendant text (used for form control values etc.).
    pub fn text_content(&self, id: NodeId) -> String {
        let mut s = String::new();
        for c in self.children(id) {
            match &self.nodes[c].data {
                NodeData::Text(t) => s.push_str(t),
                NodeData::Element(_) => s.push_str(&self.text_content(c)),
                _ => {}
            }
        }
        s
    }
}

impl Default for Dom {
    fn default() -> Self {
        Self::new()
    }
}
