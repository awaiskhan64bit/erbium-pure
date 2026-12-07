//! `dom`: an arena-backed HTML DOM built on html5ever.
//!
//! Nodes live in a flat `Vec<Node>` inside [`Document`] and are addressed by
//! [`NodeId`] (`usize`). The document node is always id `0`; its children are the
//! top-level nodes (normally a single `<html>` element).
//!
//! Only elements and text nodes are kept: comments, processing instructions and
//! the doctype are dropped while parsing. Whitespace text nodes are preserved
//! verbatim, because layout needs them.
//!
//! Element names come from html5ever's tree builder: HTML names are lowercase,
//! foreign (SVG/MathML) names keep their case. Namespaces are not tracked.
//!
//! ```ignore
//! let doc = Document::parse("<p>hi <b>there</b></p>");
//! let p = doc.find_by_tag(doc.root(), "p").next().unwrap();
//! assert_eq!(doc.text_content(p), "hi there");
//! ```

use std::borrow::Cow;
use std::cell::RefCell;

use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::{ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::{ns, parse_document, Attribute, LocalName, Namespace, ParseOpts, QualName};

/// Handle to a node: an index into [`Document`]'s arena.
pub type NodeId = usize;

/// One arena entry.
///
/// `tag` is `Some(name)` for elements (and `"#document"` for the document node)
/// and `None` for text nodes. `text` is only non-empty on text nodes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// Element name, or `None` for text nodes.
    pub tag: Option<String>,
    /// Attributes in source order, as `(name, value)`.
    pub attrs: Vec<(String, String)>,
    /// Parent node; `None` only for the document node.
    pub parent: Option<NodeId>,
    /// Child nodes in document order.
    pub children: Vec<NodeId>,
    /// Text of a text node; empty for elements.
    pub text: String,
}

/// A parsed HTML document: an arena of [`Node`]s.
#[derive(Clone, Debug)]
pub struct Document {
    nodes: Vec<Node>,
}

impl Document {
    /// Parse `html` into an arena DOM.
    ///
    /// Never fails: malformed markup is recovered per the HTML5 tree-construction
    /// rules (implicit `html`/`head`/`body`, implicit `tbody`, unclosed elements, ...).
    pub fn parse(html: &str) -> Document {
        parse_document(Sink::new(), ParseOpts::default()).one(html)
    }

    /// The document node, always id `0`. Its children are the top-level nodes.
    pub fn root(&self) -> NodeId {
        0
    }

    /// The node behind `id`.
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }

    /// Child ids in document order.
    pub fn children(&self, id: NodeId) -> &[NodeId] {
        &self.nodes[id].children
    }

    /// Element name, or `None` for text nodes. `Some("#document")` for the root.
    pub fn tag(&self, id: NodeId) -> Option<&str> {
        self.nodes[id].tag.as_deref()
    }

    /// Value of the first attribute matching `name` (ASCII case-insensitive),
    /// e.g. `attr(id, "href")`.
    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.nodes[id]
            .attrs
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Concatenated text of every text node under (and including) `id`, in
    /// document order. Whitespace and raw-text content (`<script>`) included.
    pub fn text_content(&self, id: NodeId) -> String {
        let mut out = String::new();
        for n in self.walk_preorder(id) {
            if self.nodes[n].tag.is_none() {
                out.push_str(&self.nodes[n].text);
            }
        }
        out
    }

    /// All descendants of `id` (including `id`) in preorder, without recursion.
    pub fn walk_preorder(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut stack = vec![id];
        std::iter::from_fn(move || {
            let next = stack.pop()?;
            stack.extend(self.nodes[next].children.iter().rev());
            Some(next)
        })
    }

    /// Descendant elements named `tag` (ASCII case-insensitive), in preorder.
    pub fn find_by_tag(&self, id: NodeId, tag: &str) -> impl Iterator<Item = NodeId> + '_ {
        let tag = tag.to_owned();
        self.walk_preorder(id).filter(move |&n| {
            self.nodes[n]
                .tag
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case(&tag))
        })
    }
}

/// `TreeSink` implementation writing straight into the arena.
struct Sink {
    arena: RefCell<Vec<Node>>,
}

/// Element name handed back to html5ever. Owned, because the arena is behind a
/// `RefCell` and cannot be borrowed for the sink's lifetime.
#[derive(Debug)]
struct Elem {
    ns: Namespace,
    local: LocalName,
}

impl ElemName for Elem {
    fn ns(&self) -> &Namespace {
        &self.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.local
    }
}

impl Sink {
    fn new() -> Sink {
        let document = Node {
            tag: Some("#document".to_owned()),
            attrs: Vec::new(),
            parent: None,
            children: Vec::new(),
            text: String::new(),
        };
        Sink {
            arena: RefCell::new(vec![document]),
        }
    }

    fn push_node(&self, tag: Option<String>, attrs: Vec<(String, String)>, text: String) -> NodeId {
        let mut arena = self.arena.borrow_mut();
        let id = arena.len();
        arena.push(Node {
            tag,
            attrs,
            parent: None,
            children: Vec::new(),
            text,
        });
        id
    }
}

/// Attributes we are not interested in (comments, PIs) carry a `#` tag and are
/// never linked into the tree.
fn is_ignored(nodes: &[Node], id: NodeId) -> bool {
    matches!(nodes[id].tag.as_deref(), Some(t) if t.starts_with('#'))
}

fn detach(nodes: &mut [Node], id: NodeId) {
    if let Some(parent) = nodes[id].parent.take() {
        nodes[parent].children.retain(|&c| c != id);
    }
}

fn append_text(nodes: &mut Vec<Node>, parent: NodeId, text: StrTendril) {
    if text.is_empty() {
        return;
    }
    if let Some(&last) = nodes[parent].children.last() {
        if nodes[last].tag.is_none() {
            nodes[last].text.push_str(&text);
            return;
        }
    }
    let id = nodes.len();
    nodes.push(Node {
        tag: None,
        attrs: Vec::new(),
        parent: Some(parent),
        children: Vec::new(),
        text: text.to_string(),
    });
    nodes[parent].children.push(id);
}

fn attr_name(name: &QualName) -> String {
    match &name.prefix {
        Some(prefix) => format!("{prefix}:{}", name.local),
        None => name.local.to_string(),
    }
}

impl TreeSink for Sink {
    type Handle = NodeId;
    type Output = Document;
    type ElemName<'a>
        = Elem
    where
        Self: 'a;

    fn finish(self) -> Document {
        Document {
            nodes: self.arena.into_inner(),
        }
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {
        // Malformed input is recovered by the tree builder; we keep the result.
    }

    fn get_document(&self) -> NodeId {
        0
    }

    fn elem_name<'a>(&'a self, target: &'a NodeId) -> Elem {
        let arena = self.arena.borrow();
        // shortcut: namespaces are not tracked, everything is HTML. Enough for
        // HTML documents; revisit if SVG/MathML integration points matter.
        Elem {
            ns: ns!(html),
            local: LocalName::from(arena[*target].tag.as_deref().unwrap_or("")),
        }
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        _flags: ElementFlags,
    ) -> NodeId {
        let attrs = attrs
            .iter()
            .map(|a| (attr_name(&a.name), a.value.to_string()))
            .collect();
        self.push_node(Some(name.local.to_string()), attrs, String::new())
    }

    fn create_comment(&self, _text: StrTendril) -> NodeId {
        self.push_node(Some("#comment".to_owned()), Vec::new(), String::new())
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> NodeId {
        self.push_node(Some("#pi".to_owned()), Vec::new(), String::new())
    }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        let mut nodes = self.arena.borrow_mut();
        match child {
            NodeOrText::AppendNode(id) => {
                if is_ignored(&nodes, id) {
                    return;
                }
                detach(&mut nodes, id);
                nodes[id].parent = Some(*parent);
                nodes[*parent].children.push(id);
            }
            NodeOrText::AppendText(text) => append_text(&mut nodes, *parent, text),
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &NodeId,
        prev_element: &NodeId,
        child: NodeOrText<NodeId>,
    ) {
        let has_parent = self.arena.borrow()[*element].parent.is_some();
        if has_parent {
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
    }

    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        // shortcut: no separate template-contents fragment; children go straight
        // into the <template> element. Fine while template content stays inert.
        *target
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &NodeId, new_node: NodeOrText<NodeId>) {
        let mut nodes = self.arena.borrow_mut();
        let Some(parent) = nodes[*sibling].parent else {
            return;
        };
        match new_node {
            NodeOrText::AppendNode(id) => {
                if is_ignored(&nodes, id) {
                    return;
                }
                detach(&mut nodes, id);
                let Some(index) = nodes[parent].children.iter().position(|&c| c == *sibling) else {
                    return;
                };
                nodes[id].parent = Some(parent);
                nodes[parent].children.insert(index, id);
            }
            NodeOrText::AppendText(text) => {
                if text.is_empty() {
                    return;
                }
                let Some(index) = nodes[parent].children.iter().position(|&c| c == *sibling) else {
                    return;
                };
                if index > 0 {
                    let prev = nodes[parent].children[index - 1];
                    if nodes[prev].tag.is_none() {
                        nodes[prev].text.push_str(&text);
                        return;
                    }
                }
                let id = nodes.len();
                nodes.push(Node {
                    tag: None,
                    attrs: Vec::new(),
                    parent: Some(parent),
                    children: Vec::new(),
                    text: text.to_string(),
                });
                nodes[parent].children.insert(index, id);
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        let mut nodes = self.arena.borrow_mut();
        for attr in attrs {
            let name = attr_name(&attr.name);
            if !nodes[*target]
                .attrs
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(&name))
            {
                nodes[*target].attrs.push((name, attr.value.to_string()));
            }
        }
    }

    fn remove_from_parent(&self, target: &NodeId) {
        detach(&mut self.arena.borrow_mut(), *target);
    }

    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        let mut nodes = self.arena.borrow_mut();
        let moved = std::mem::take(&mut nodes[*node].children);
        for &child in &moved {
            nodes[child].parent = Some(*new_parent);
        }
        nodes[*new_parent].children.extend(moved);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(doc: &Document, tag: &str) -> NodeId {
        doc.find_by_tag(doc.root(), tag)
            .next()
            .unwrap_or_else(|| panic!("no <{tag}> in document"))
    }

    fn child_tags(doc: &Document, id: NodeId) -> Vec<String> {
        doc.children(id)
            .iter()
            .map(|&c| doc.tag(c).unwrap_or("#text").to_owned())
            .collect()
    }

    #[test]
    fn empty_input_yields_html_skeleton() {
        let doc = Document::parse("");
        assert_eq!(doc.tag(doc.root()), Some("#document"));
        let html = doc.children(doc.root())[0];
        assert_eq!(doc.tag(html), Some("html"));
        assert_eq!(child_tags(&doc, html), ["head", "body"]);
        assert_eq!(doc.text_content(doc.root()), "");
    }

    #[test]
    fn nesting_and_parent_links() {
        let doc = Document::parse("<div><p>hi</p><span>x</span></div>");
        let div = first(&doc, "div");
        let p = first(&doc, "p");
        let span = first(&doc, "span");
        assert_eq!(doc.children(div), &[p, span]);
        assert_eq!(doc.node(p).parent, Some(div));
        assert_eq!(doc.node(span).parent, Some(div));
        assert_eq!(doc.tag(p), Some("p"));
        assert_eq!(doc.text_content(p), "hi");
    }

    #[test]
    fn attributes_are_kept_in_source_order() {
        let doc = Document::parse(r#"<a href="/x?a=1&amp;b=2" class="y z" data-n=1>go</a>"#);
        let a = first(&doc, "a");
        assert_eq!(doc.attr(a, "href"), Some("/x?a=1&b=2"));
        assert_eq!(doc.attr(a, "class"), Some("y z"));
        assert_eq!(doc.attr(a, "data-n"), Some("1"));
        assert_eq!(doc.attr(a, "HREF"), Some("/x?a=1&b=2"));
        assert_eq!(doc.attr(a, "missing"), None);
        let names: Vec<_> = doc.node(a).attrs.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["href", "class", "data-n"]);
    }

    #[test]
    fn character_entities_are_decoded() {
        let doc = Document::parse("<p>a &amp; b &lt;tag&gt; &#65;&nbsp;end</p>");
        assert_eq!(doc.text_content(first(&doc, "p")), "a & b <tag> A\u{a0}end");
    }

    #[test]
    fn table_gets_implicit_tbody() {
        let doc = Document::parse("<table><tr><td>cell</td></tr></table>");
        let table = first(&doc, "table");
        let tbody = doc.children(table)[0];
        assert_eq!(doc.tag(tbody), Some("tbody"));
        let tr = doc.children(tbody)[0];
        assert_eq!(doc.tag(tr), Some("tr"));
        let td = doc.children(tr)[0];
        assert_eq!(doc.tag(td), Some("td"));
        assert_eq!(doc.text_content(td), "cell");
    }

    #[test]
    fn text_content_concatenates_descendants() {
        let doc = Document::parse("<div>Hello <b>world</b>!</div>");
        assert_eq!(doc.text_content(first(&doc, "div")), "Hello world!");
        assert_eq!(doc.text_content(doc.root()), "Hello world!");
    }

    #[test]
    fn whitespace_text_nodes_are_preserved() {
        let doc = Document::parse("<div>  a\n b  </div>");
        let div = first(&doc, "div");
        let kids = doc.children(div);
        assert_eq!(kids.len(), 1);
        assert_eq!(doc.tag(kids[0]), None);
        assert_eq!(doc.node(kids[0]).text, "  a\n b  ");
    }

    #[test]
    fn comments_and_doctype_are_dropped() {
        let doc = Document::parse("<!doctype html><!-- top --><div>a<!-- mid -->b</div>");
        assert_eq!(doc.find_by_tag(doc.root(), "#comment").count(), 0);
        let div = first(&doc, "div");
        assert_eq!(doc.children(div).len(), 1, "adjacent text should merge");
        assert_eq!(doc.text_content(div), "ab");
        assert_eq!(doc.text_content(doc.root()), "ab");
    }

    #[test]
    fn adjacent_text_is_merged() {
        let doc = Document::parse("<p>a<!--x-->b</p>");
        let p = first(&doc, "p");
        assert_eq!(doc.children(p).len(), 1);
        assert_eq!(doc.node(doc.children(p)[0]).text, "ab");
    }

    #[test]
    fn script_text_is_kept_raw() {
        let doc = Document::parse("<script>if (a < b) x();</script>");
        assert_eq!(doc.text_content(first(&doc, "script")), "if (a < b) x();");
    }

    #[test]
    fn find_by_tag_is_preorder_and_case_insensitive() {
        let doc = Document::parse("<div id=a><div id=b></div></div><DIV id=c></div>");
        let ids: Vec<_> = doc
            .find_by_tag(doc.root(), "DiV")
            .map(|n| doc.attr(n, "id").unwrap().to_owned())
            .collect();
        assert_eq!(ids, ["a", "b", "c"]);
    }

    #[test]
    fn walk_preorder_visits_parent_before_children() {
        let doc = Document::parse("<section><h1>t</h1><p>x</p></section>");
        let elements: Vec<_> = doc
            .walk_preorder(doc.root())
            .filter_map(|n| doc.tag(n))
            .collect();
        assert_eq!(
            elements,
            ["#document", "html", "head", "body", "section", "h1", "p"]
        );
    }

    #[test]
    fn malformed_html_is_recovered() {
        let doc = Document::parse("<div><p>one<p>two</div></span>");
        let div = first(&doc, "div");
        assert_eq!(doc.find_by_tag(div, "p").count(), 2);
        assert_eq!(doc.text_content(div), "onetwo");

        for html in ["<div><p>unclosed", "<<<>>>", "<div", "a < b && c", "</span>stray"] {
            let doc = Document::parse(html);
            assert_eq!(doc.tag(doc.root()), Some("#document"));
            let _ = doc.text_content(doc.root());
        }
    }
}
