//! `layout`: turns a small style tree into positioned text fragments.
//!
//! This module is deliberately decoupled from `dom` and `css`: it defines its
//! own input types and only produces flat output that `paint` can consume.
//!
//! # Model
//!
//! * The root establishes a block formatting context of the given width.
//! * A block box is placed in vertical flow; its margins offset its content
//!   box. Margins do **not** collapse (a documented simplification).
//! * Text and inline boxes form line boxes. Words are wrapped greedily; a
//!   word wider than the line is hard-broken by character. A line always makes
//!   progress, even at zero width (one character per line).
//! * Line boxes align text on a shared baseline; mixed font sizes on one line
//!   sit on the same baseline.
//! * A node's `text` is laid out before its children.
//! * Block boxes nested inside an inline box are pulled up into the nearest
//!   block flow, in document order.
//!
//! Text measurement is an approximation: each character advances
//! [`CHAR_ADVANCE`] of the font size, a space advances [`SPACE_ADVANCE`].
//! `paint` should use [`text_width`] so the two modules agree on metrics.

/// How a box participates in layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Display {
    /// Stacks vertically and establishes its own flow.
    #[default]
    Block,
    /// Flows horizontally into a line box with neighbouring text.
    Inline,
    /// Generates no box and no children.
    None,
}

/// A straight RGBA color, one byte per channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    /// Opaque black, the default text color.
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0, a: 255 };
}

impl Default for Rgba {
    fn default() -> Self {
        Self::BLACK
    }
}

/// Margin around a block box, in layout units.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Edges {
    pub const ZERO: Self = Self { top: 0.0, right: 0.0, bottom: 0.0, left: 0.0 };

    /// The same margin on every side.
    pub const fn all(px: f32) -> Self {
        Self { top: px, right: px, bottom: px, left: px }
    }
}

/// The subset of computed style layout cares about.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub display: Display,
    pub margin: Edges,
    pub font_size: f32,
    pub color: Rgba,
}

impl Default for Style {
    fn default() -> Self {
        Self { display: Display::Block, margin: Edges::ZERO, font_size: 16.0, color: Rgba::BLACK }
    }
}

/// An input box: a style, optional text, and children.
#[derive(Clone, Debug, Default)]
pub struct Node {
    pub style: Style,
    pub text: Option<String>,
    pub children: Vec<Node>,
}

/// One positioned piece of text, ready to paint.
///
/// `x`/`y` are the top-left corner of the glyph box and `h` is the font's line
/// height; [`Fragment::baseline`] gives the baseline this text sits on.
#[derive(Clone, Debug, PartialEq)]
pub struct Fragment {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub text: String,
    pub color: Rgba,
    pub font_size: f32,
}

impl Fragment {
    /// Distance from the fragment's top edge to its baseline.
    pub fn baseline(&self) -> f32 {
        self.y + self.font_size * ASCENT
    }
}

/// Advance per character, in font-size units.
const CHAR_ADVANCE: f32 = 0.5;
/// Advance per space, in font-size units.
const SPACE_ADVANCE: f32 = 0.25;
/// Line box height, in font-size units.
const LINE_HEIGHT: f32 = 1.2;
/// Ascent above the baseline, in font-size units.
const ASCENT: f32 = 0.8;

fn char_advance(c: char) -> f32 {
    match c {
        ' ' => SPACE_ADVANCE,
        '\t' => SPACE_ADVANCE * 4.0,
        _ => CHAR_ADVANCE,
    }
}

/// Approximate width of a single-line string at `font_size`.
///
/// Newlines are not special here; layout splits text on them before measuring.
pub fn text_width(text: &str, font_size: f32) -> f32 {
    text.chars().map(char_advance).sum::<f32>() * font_size
}

/// Lay out `root` into a flat, document-ordered list of fragments.
///
/// `width` is the root's content width; negative values are clamped to zero.
/// The returned fragments are in absolute coordinates with the origin at the
/// root's top-left margin edge.
pub fn layout(root: &Node, width: f32) -> Vec<Fragment> {
    let mut ctx = Ctx { fragments: Vec::new() };
    ctx.block(root, 0.0, 0.0, width.max(0.0));
    ctx.fragments
}

struct Ctx {
    fragments: Vec<Fragment>,
}

#[derive(Clone, Copy)]
struct Run<'a> {
    text: &'a str,
    font_size: f32,
    color: Rgba,
}

/// Document-ordered inline/block items produced by flattening an inline box.
enum Item<'a> {
    Run(Run<'a>),
    Block(&'a Node),
}

impl Ctx {
    /// Lay out one block box whose margin edge starts at (`x`, `y`) inside a
    /// container of `avail` width. Returns the margin-box height.
    fn block(&mut self, node: &Node, x: f32, y: f32, avail: f32) -> f32 {
        if node.style.display == Display::None {
            return 0.0;
        }
        let m = node.style.margin;
        let content_x = x + m.left;
        let content_w = (avail - m.left - m.right).max(0.0);
        let mut cursor = y + m.top;

        // Node text first, then children in order; inline boxes are flattened
        // so a block nested in an inline box still interrupts the line flow.
        let mut items: Vec<Item> = Vec::new();
        if let Some(text) = &node.text {
            items.push(Item::Run(Run { text, font_size: node.style.font_size, color: node.style.color }));
        }
        for child in &node.children {
            match child.style.display {
                Display::None => {}
                Display::Block => items.push(Item::Block(child)),
                Display::Inline => flatten_inline(child, &mut items),
            }
        }

        let mut pending: Vec<Run> = Vec::new();
        for item in items {
            match item {
                Item::Run(run) => pending.push(run),
                Item::Block(child) => {
                    if !pending.is_empty() {
                        cursor += self.inline(&pending, content_x, cursor, content_w);
                        pending.clear();
                    }
                    cursor += self.block(child, content_x, cursor, content_w);
                }
            }
        }
        if !pending.is_empty() {
            cursor += self.inline(&pending, content_x, cursor, content_w);
        }

        (cursor - y) + m.bottom
    }

    fn inline(&mut self, runs: &[Run], x: f32, y: f32, width: f32) -> f32 {
        let mut inliner = Inliner::new(&mut self.fragments, x, y, width.max(0.0));
        for run in runs {
            inliner.text(run.text, run.font_size, run.color);
        }
        inliner.finish()
    }
}

fn flatten_inline<'a>(node: &'a Node, out: &mut Vec<Item<'a>>) {
    if node.style.display == Display::None {
        return;
    }
    if let Some(text) = &node.text {
        out.push(Item::Run(Run { text, font_size: node.style.font_size, color: node.style.color }));
    }
    for child in &node.children {
        match child.style.display {
            Display::None => {}
            Display::Block => out.push(Item::Block(child)),
            Display::Inline => flatten_inline(child, out),
        }
    }
}

#[derive(Default)]
struct Line {
    pieces: Vec<Piece>,
    width: f32,
    max_font: f32,
}

struct Piece {
    text: String,
    x: f32,
    w: f32,
    font_size: f32,
    color: Rgba,
}

/// Builds line boxes for one inline formatting context.
struct Inliner<'a> {
    out: &'a mut Vec<Fragment>,
    origin_x: f32,
    start_y: f32,
    line_top: f32,
    width: f32,
    line: Line,
}

impl<'a> Inliner<'a> {
    fn new(out: &'a mut Vec<Fragment>, x: f32, y: f32, width: f32) -> Self {
        Self { out, origin_x: x, start_y: y, line_top: y, width, line: Line::default() }
    }

    /// Feed text, honouring explicit newlines and whitespace runs.
    fn text(&mut self, text: &str, font_size: f32, color: Rgba) {
        for (i, part) in text.split('\n').enumerate() {
            if i > 0 {
                self.flush();
            }
            let mut idx = 0;
            while idx < part.len() {
                let rest = &part[idx..];
                let is_space = rest.chars().next().is_some_and(|c| c == ' ' || c == '\t');
                let end = rest
                    .char_indices()
                    .skip(1)
                    .find(|&(_, c)| (c == ' ' || c == '\t') != is_space)
                    .map_or(part.len(), |(j, _)| idx + j);
                let token = &part[idx..end];
                if is_space {
                    self.space(token, font_size, color);
                } else {
                    self.word(token, font_size, color);
                }
                idx = end;
            }
        }
    }

    fn word(&mut self, word: &str, font_size: f32, color: Rgba) {
        let w = text_width(word, font_size);
        if self.line.width > 0.0 && self.line.width + w > self.width {
            self.flush();
        }
        if w <= self.width {
            self.push(word, w, font_size, color);
        } else {
            self.hard_break(word, font_size, color);
        }
    }

    fn space(&mut self, s: &str, font_size: f32, color: Rgba) {
        if self.line.width <= 0.0 {
            return; // leading spaces are dropped
        }
        let w = text_width(s, font_size);
        if self.line.width + w > self.width {
            self.flush(); // trailing space is dropped by flush
            return;
        }
        self.push(s, w, font_size, color);
    }

    /// Break a word that cannot fit on a line of its own, one character at a
    /// time. Always places at least one character per line.
    fn hard_break(&mut self, word: &str, font_size: f32, color: Rgba) {
        let mut buf = String::new();
        let mut buf_w = 0.0;
        for ch in word.chars() {
            let cw = char_advance(ch) * font_size;
            if !buf.is_empty() && self.line.width + buf_w + cw > self.width {
                self.push(&buf, buf_w, font_size, color);
                buf.clear();
                buf_w = 0.0;
                self.flush();
            }
            buf.push(ch);
            buf_w += cw;
        }
        if !buf.is_empty() {
            self.push(&buf, buf_w, font_size, color);
        }
    }

    fn push(&mut self, text: &str, w: f32, font_size: f32, color: Rgba) {
        self.line.max_font = self.line.max_font.max(font_size);
        if let Some(last) = self.line.pieces.last_mut() {
            if last.font_size == font_size && last.color == color {
                last.text.push_str(text);
                last.w += w;
                self.line.width += w;
                return;
            }
        }
        let x = self.line.width;
        self.line.pieces.push(Piece { text: text.to_string(), x, w, font_size, color });
        self.line.width += w;
    }

    /// Emit the current line, drop trailing whitespace, and advance the cursor.
    fn flush(&mut self) {
        // Spaces may have been merged into the last piece, so trim text, not
        // just whole pieces.
        let mut removed = 0.0;
        while let Some(last) = self.line.pieces.last_mut() {
            let len = last.text.len();
            let trimmed = last.text.trim_end_matches([' ', '\t']).len();
            if trimmed == len {
                break;
            }
            let rw = text_width(&last.text[trimmed..], last.font_size);
            last.text.truncate(trimmed);
            last.w -= rw;
            removed += rw;
            if last.text.is_empty() {
                self.line.pieces.pop();
            }
        }
        self.line.width -= removed;
        if self.line.pieces.is_empty() {
            self.line = Line::default();
            return;
        }
        let line_h = self.line.max_font * LINE_HEIGHT;
        let max_ascent = self.line.max_font * ASCENT;
        for p in self.line.pieces.drain(..) {
            self.out.push(Fragment {
                x: self.origin_x + p.x,
                y: self.line_top + (max_ascent - p.font_size * ASCENT),
                w: p.w,
                h: p.font_size * LINE_HEIGHT,
                text: p.text,
                color: p.color,
                font_size: p.font_size,
            });
        }
        self.line_top += line_h;
        self.line = Line::default();
    }

    /// Flush the last line and return the total height consumed.
    fn finish(mut self) -> f32 {
        self.flush();
        self.line_top - self.start_y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block with no margins at the given font size.
    fn block(font_size: f32, children: Vec<Node>) -> Node {
        Node { style: Style { font_size, ..Default::default() }, children, ..Default::default() }
    }

    /// A block holding one text run.
    fn text_block(text: &str, font_size: f32) -> Node {
        Node { text: Some(text.to_string()), ..block(font_size, Vec::new()) }
    }

    #[test]
    fn text_width_is_deterministic() {
        // 0.5 per character, 0.25 per space, all scaled by the font size.
        assert_eq!(text_width("abcd", 10.0), 20.0);
        assert_eq!(text_width("a b", 10.0), 12.5);
        assert_eq!(text_width("", 10.0), 0.0);
    }

    #[test]
    fn wrapping_counts() {
        // Width 50 at font 10: each 4-letter word is 20 wide, a space 2.5.
        // Two words plus a space fit (42.5); a third does not (65).
        let frags = layout(&text_block("aaaa bbbb cccc dddd", 10.0), 50.0);
        assert_eq!(frags.len(), 2);
        assert_eq!(frags[0].text, "aaaa bbbb");
        assert_eq!(frags[1].text, "cccc dddd");
        // Line height is 1.2 * font size.
        assert_eq!(frags[0].y, 0.0);
        assert!((frags[1].y - 12.0).abs() < 1e-4);
        assert_eq!(frags[0].w, 42.5);
    }

    #[test]
    fn nested_margins() {
        // Root margin 10 -> content at 10. Child margin 5 -> content at 15.
        let tree = Node {
            style: Style { margin: Edges::all(10.0), ..Default::default() },
            children: vec![Node {
                style: Style { margin: Edges::all(5.0), ..Default::default() },
                ..text_block("hi", 16.0)
            }],
            ..Default::default()
        };
        let frags = layout(&tree, 100.0);
        assert_eq!(frags.len(), 1);
        assert_eq!(frags[0].x, 15.0);
        assert_eq!(frags[0].y, 15.0);
    }

    #[test]
    fn sibling_margins_do_not_collapse() {
        // Two blocks, each margin 10 top/bottom, font 10 (line height 12).
        // Second block starts at 10 + 12 + 10 + 10 = 42.
        let tree = Node {
            children: vec![
                Node { style: Style { margin: Edges::all(10.0), font_size: 10.0, ..Default::default() }, ..text_block("aa", 10.0) },
                Node { style: Style { margin: Edges::all(10.0), font_size: 10.0, ..Default::default() }, ..text_block("bb", 10.0) },
            ],
            ..Default::default()
        };
        let frags = layout(&tree, 100.0);
        assert_eq!(frags.len(), 2);
        assert_eq!(frags[0].y, 10.0);
        assert_eq!(frags[1].y, 42.0);
    }

    #[test]
    fn min_width_clamp() {
        // Negative width behaves like zero: one character per line, and every
        // character still makes progress instead of looping forever.
        let frags = layout(&text_block("abc", 10.0), -50.0);
        assert_eq!(frags.len(), 3);
        assert!(frags.iter().all(|f| f.x == 0.0 && f.w == 5.0));
        assert_eq!(frags[0].text, "a");
        assert_eq!(frags[1].text, "b");
        assert_eq!(frags[2].text, "c");
    }

    #[test]
    fn hidden_nodes() {
        let hidden = Node {
            style: Style { display: Display::None, margin: Edges::all(100.0), ..Default::default() },
            text: Some("hidden".into()),
            ..Default::default()
        };
        let tree = Node { children: vec![hidden, text_block("shown", 10.0)], ..Default::default() };
        let frags = layout(&tree, 100.0);
        assert_eq!(frags.len(), 1);
        assert_eq!(frags[0].text, "shown");
        assert_eq!(frags[0].y, 0.0);

        // A hidden root produces nothing at all.
        let hidden_root = Node { style: Style { display: Display::None, ..Default::default() }, ..tree };
        assert!(layout(&hidden_root, 100.0).is_empty());
    }

    #[test]
    fn empty_text() {
        assert!(layout(&text_block("", 16.0), 100.0).is_empty());
        // Whitespace-only text produces no line box either.
        assert!(layout(&text_block("   \t ", 16.0), 100.0).is_empty());
    }

    #[test]
    fn long_word_breaks() {
        // Width 15 at font 10: 5 per char, so 3 chars per line.
        let frags = layout(&text_block("abcdefgh", 10.0), 15.0);
        let texts: Vec<&str> = frags.iter().map(|f| f.text.as_str()).collect();
        assert_eq!(texts, ["abc", "def", "gh"]);
        assert!(frags.iter().all(|f| f.w <= 15.0));
    }

    #[test]
    fn baseline_aligns_mixed_font_sizes() {
        let tree = Node {
            children: vec![
                Node { style: Style { display: Display::Inline, font_size: 10.0, ..Default::default() }, text: Some("small".into()), ..Default::default() },
                Node { style: Style { display: Display::Inline, font_size: 20.0, ..Default::default() }, text: Some("big".into()), ..Default::default() },
            ],
            ..Default::default()
        };
        let frags = layout(&tree, 1000.0);
        assert_eq!(frags.len(), 2);
        assert_eq!(frags[0].baseline(), frags[1].baseline());
        // The smaller run is pushed down so both share the baseline.
        assert!(frags[0].y > frags[1].y);
    }

    #[test]
    fn explicit_newlines_start_new_lines() {
        let frags = layout(&text_block("aa\nbb", 10.0), 100.0);
        assert_eq!(frags.len(), 2);
        assert_eq!(frags[0].text, "aa");
        assert_eq!(frags[1].text, "bb");
        assert!((frags[1].y - 12.0).abs() < 1e-4);
    }
}
