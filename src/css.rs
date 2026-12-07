//! `css`: owned by agent/css.
//!
//! Stylesheet parsing, selector matching and the cascade. The module never
//! depends on `dom`: callers implement [`Element`] for a lightweight view over
//! their own tree.
//!
//! Supported: `tag`, `.class`, `#id`, `*`, descendant combinators, comma
//! lists, specificity, source order, inheritance of `color`, `font-size` and
//! `font-weight`, and the `color`, `font-size`, `font-weight`, `display` and
//! `margin` properties.
//!
//! Everything else is dropped, never guessed at: pseudo-classes/elements,
//! `>`, `+`, `~`, attribute selectors, at-rules, `!important`, inline styles,
//! `rgb()` colors, named colors outside the basic set, and lengths other than
//! `px`/`%`/`auto`.

use cssparser::{Delimiter, ParseError, Parser, Token};

// ---------------------------------------------------------------------------
// Element
// ---------------------------------------------------------------------------

/// A minimal view of one element in the caller's tree.
///
/// Implement it for a cheap `Copy` view (arena pointer + index) rather than
/// for the tree itself, so [`Element::parent`] can return an owned view
/// without cloning nodes.
pub trait Element: Sized {
    /// Tag name. Matching is ASCII case-insensitive, as in HTML.
    fn tag(&self) -> &str;
    /// `id` attribute, case-sensitive.
    fn id(&self) -> Option<&str>;
    /// Whether the `class` attribute contains this token, case-sensitive.
    fn has_class(&self, class: &str) -> bool;
    /// Parent element, or `None` for the root.
    fn parent(&self) -> Option<Self>;
}

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// An RGBA color, 8 bits per channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const BLACK: Color = Color { r: 0, g: 0, b: 0, a: 255 };
    pub const WHITE: Color = Color { r: 255, g: 255, b: 255, a: 255 };
    pub const TRANSPARENT: Color = Color { r: 0, g: 0, b: 0, a: 0 };

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Color { r, g, b, a: 255 }
    }

    /// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`.
    fn from_hex(hex: &str) -> Option<Self> {
        fn digit(byte: u8) -> Option<u8> {
            match byte {
                b'0'..=b'9' => Some(byte - b'0'),
                b'a'..=b'f' => Some(byte - b'a' + 10),
                b'A'..=b'F' => Some(byte - b'A' + 10),
                _ => None,
            }
        }
        let hex = hex.as_bytes();
        let mut channels = [255u8; 4];
        match hex.len() {
            3 | 4 => {
                for (channel, byte) in channels.iter_mut().zip(hex) {
                    *channel = digit(*byte)? * 17;
                }
            }
            6 | 8 => {
                for (channel, pair) in channels.iter_mut().zip(hex.chunks(2)) {
                    *channel = digit(pair[0])? * 16 + digit(pair[1])?;
                }
            }
            _ => return None,
        }
        Some(Color { r: channels[0], g: channels[1], b: channels[2], a: channels[3] })
    }

    /// The basic named colors plus `transparent`.
    fn from_name(name: &str) -> Option<Self> {
        Some(match name.to_ascii_lowercase().as_str() {
            "black" => Self::BLACK,
            "white" => Self::WHITE,
            "silver" => Self::rgb(192, 192, 192),
            "gray" | "grey" => Self::rgb(128, 128, 128),
            "maroon" => Self::rgb(128, 0, 0),
            "red" => Self::rgb(255, 0, 0),
            "orange" => Self::rgb(255, 165, 0),
            "yellow" => Self::rgb(255, 255, 0),
            "olive" => Self::rgb(128, 128, 0),
            "lime" => Self::rgb(0, 255, 0),
            "green" => Self::rgb(0, 128, 0),
            "teal" => Self::rgb(0, 128, 128),
            "aqua" => Self::rgb(0, 255, 255),
            "blue" => Self::rgb(0, 0, 255),
            "navy" => Self::rgb(0, 0, 128),
            "fuchsia" => Self::rgb(255, 0, 255),
            "purple" => Self::rgb(128, 0, 128),
            "transparent" => Self::TRANSPARENT,
            _ => return None,
        })
    }
}

/// A length as written in the stylesheet. Layout resolves `Percent` and `Auto`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Length {
    Px(f32),
    /// Percentage value, `50.0` meaning `50%`.
    Percent(f32),
    Auto,
}

/// The four margin sides.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Margin {
    pub top: Length,
    pub right: Length,
    pub bottom: Length,
    pub left: Length,
}

impl Margin {
    pub const ZERO: Margin = Margin {
        top: Length::Px(0.0),
        right: Length::Px(0.0),
        bottom: Length::Px(0.0),
        left: Length::Px(0.0),
    };

    /// CSS shorthand expansion for one to four values.
    fn from_values(values: &[Length]) -> Option<Self> {
        let (top, right, bottom, left) = match *values {
            [all] => (all, all, all, all),
            [vertical, horizontal] => (vertical, horizontal, vertical, horizontal),
            [top, horizontal, bottom] => (top, horizontal, bottom, horizontal),
            [top, right, bottom, left] => (top, right, bottom, left),
            _ => return None,
        };
        Some(Margin { top, right, bottom, left })
    }
}

/// The `display` values this engine knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    Inline,
    Block,
    InlineBlock,
    None,
}

/// The resolved style of one element.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ComputedStyle {
    pub color: Color,
    pub font_size_px: f32,
    pub font_weight: u16,
    pub display: Display,
    pub margin: Margin,
}

impl ComputedStyle {
    /// CSS initial values, used for the root element.
    pub fn initial() -> Self {
        ComputedStyle {
            color: Color::BLACK,
            font_size_px: 16.0,
            font_weight: 400,
            display: Display::Inline,
            margin: Margin::ZERO,
        }
    }

    /// Start from the parent: inheritable properties carry over, the rest
    /// reset to their initial value.
    fn inherit_from(parent: &Self) -> Self {
        ComputedStyle {
            color: parent.color,
            font_size_px: parent.font_size_px,
            font_weight: parent.font_weight,
            display: Display::Inline,
            margin: Margin::ZERO,
        }
    }
}

// ---------------------------------------------------------------------------
// Selectors
// ---------------------------------------------------------------------------

/// `(id count, class count, tag count)`. Field order is CSS precedence order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Specificity {
    pub ids: u32,
    pub classes: u32,
    pub tags: u32,
}

/// One compound selector such as `div#main.card`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
}

impl Compound {
    fn matches<E: Element>(&self, element: &E) -> bool {
        if let Some(tag) = &self.tag {
            if !element.tag().eq_ignore_ascii_case(tag) {
                return false;
            }
        }
        if let Some(id) = &self.id {
            if element.id() != Some(id.as_str()) {
                return false;
            }
        }
        self.classes.iter().all(|class| element.has_class(class))
    }
}

/// A complex selector: compounds joined by descendant combinators.
#[derive(Clone, Debug)]
struct Selector {
    /// Source order: ancestors first, the subject (rightmost) last.
    parts: Vec<Compound>,
    specificity: Specificity,
}

impl Selector {
    fn matches<E: Element>(&self, element: &E) -> bool {
        let Some(subject) = self.parts.last() else {
            return false;
        };
        if !subject.matches(element) {
            return false;
        }
        let mut ancestor = element.parent();
        for part in self.parts.iter().rev().skip(1) {
            let mut found = false;
            while let Some(node) = ancestor {
                ancestor = node.parent();
                if part.matches(&node) {
                    found = true;
                    break;
                }
            }
            if !found {
                return false;
            }
        }
        true
    }
}

/// Parse a selector list. `None` if any selector is unsupported: an invalid
/// selector invalidates the whole list (CSS 2.1 4.1.7), so the rule is dropped
/// rather than applied to part of the list.
fn parse_selector_list(prelude: &str) -> Option<Vec<Selector>> {
    let mut parser = Parser::new(prelude);
    let mut selectors = Vec::new();
    loop {
        let (selector, more) = parse_selector(&mut parser)?;
        selectors.push(selector);
        if !more {
            return Some(selectors);
        }
    }
}

/// Parse one selector. The bool is true when a comma follows.
fn parse_selector<'i>(parser: &mut Parser<'i>) -> Option<(Selector, bool)> {
    let mut parts = Vec::new();
    let mut current = Compound::default();
    let mut started = false;
    let mut more = false;

    loop {
        match parser.next_including_whitespace() {
            Err(_) => break,
            Ok(Token::WhiteSpace(_)) => {
                if started {
                    parts.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            Ok(Token::Comma) => {
                more = true;
                break;
            }
            Ok(Token::Ident(name)) => {
                if current.tag.is_some() {
                    return None;
                }
                current.tag = Some(name.to_string());
                started = true;
            }
            Ok(Token::IDHash(id)) => {
                if current.id.is_some() {
                    return None;
                }
                current.id = Some(id.to_string());
                started = true;
            }
            Ok(Token::Delim('.')) => match parser.next_including_whitespace() {
                Ok(Token::Ident(class)) => {
                    current.classes.push(class.to_string());
                    started = true;
                }
                _ => return None,
            },
            // `*` matches anything, so it adds nothing to the compound.
            Ok(Token::Delim('*')) => started = true,
            // Everything else (`:`, `>`, `+`, `~`, `[`, `#123`, ...) is unsupported.
            Ok(_) => return None,
        }
    }

    if started {
        parts.push(current);
    }
    if parts.is_empty() {
        return None;
    }

    let mut specificity = Specificity::default();
    for part in &parts {
        if part.id.is_some() {
            specificity.ids += 1;
        }
        specificity.classes += part.classes.len() as u32;
        if part.tag.is_some() {
            specificity.tags += 1;
        }
    }
    Some((Selector { parts, specificity }, more))
}

// ---------------------------------------------------------------------------
// Declarations
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Declaration {
    Color(Color),
    FontSizePx(f32),
    FontWeight(u16),
    Display(Display),
    Margin(Margin),
}

impl Declaration {
    fn apply(self, style: &mut ComputedStyle) {
        match self {
            Declaration::Color(color) => style.color = color,
            Declaration::FontSizePx(px) => style.font_size_px = px,
            Declaration::FontWeight(weight) => style.font_weight = weight,
            Declaration::Display(display) => style.display = display,
            Declaration::Margin(margin) => style.margin = margin,
        }
    }
}

fn parse_length<'i>(input: &mut Parser<'i>) -> Result<Length, ()> {
    match input.next().map_err(|_| ())? {
        Token::Dimension { value, unit, .. } if unit.eq_ignore_ascii_case("px") => {
            Ok(Length::Px(*value))
        }
        Token::Percentage { unit_value, .. } => Ok(Length::Percent(unit_value * 100.0)),
        Token::Number { value, .. } if *value == 0.0 => Ok(Length::Px(0.0)),
        Token::Ident(name) if name.eq_ignore_ascii_case("auto") => Ok(Length::Auto),
        _ => Err(()),
    }
}

fn parse_margin<'i>(input: &mut Parser<'i>) -> Result<Margin, ()> {
    let mut values = Vec::new();
    while !input.is_exhausted() {
        values.push(parse_length(input)?);
        if values.len() > 4 {
            return Err(());
        }
    }
    Margin::from_values(&values).ok_or(())
}

/// Parse one declaration value. Unknown properties are consumed and ignored;
/// an invalid value is dropped by the caller.
fn parse_value<'i>(name: &str, input: &mut Parser<'i>) -> Result<Option<Declaration>, ()> {
    let declaration = match name {
        "color" => Declaration::Color(match input.next().map_err(|_| ())? {
            Token::Hash(hex) | Token::IDHash(hex) => Color::from_hex(hex).ok_or(())?,
            Token::Ident(name) => Color::from_name(name).ok_or(())?,
            _ => return Err(()),
        }),
        "font-size" => Declaration::FontSizePx(match input.next().map_err(|_| ())? {
            Token::Dimension { value, unit, .. }
                if unit.eq_ignore_ascii_case("px") && *value >= 0.0 =>
            {
                *value
            }
            Token::Number { value, .. } if *value == 0.0 => 0.0,
            _ => return Err(()),
        }),
        "font-weight" => Declaration::FontWeight(match input.next().map_err(|_| ())? {
            Token::Ident(name) if name.eq_ignore_ascii_case("normal") => 400,
            Token::Ident(name) if name.eq_ignore_ascii_case("bold") => 700,
            Token::Number { value, .. } if (1.0..=1000.0).contains(value) => *value as u16,
            _ => return Err(()),
        }),
        "display" => Declaration::Display(match input.next().map_err(|_| ())? {
            Token::Ident(name) if name.eq_ignore_ascii_case("block") => Display::Block,
            Token::Ident(name) if name.eq_ignore_ascii_case("inline") => Display::Inline,
            Token::Ident(name) if name.eq_ignore_ascii_case("inline-block") => Display::InlineBlock,
            Token::Ident(name) if name.eq_ignore_ascii_case("none") => Display::None,
            _ => return Err(()),
        }),
        "margin" => Declaration::Margin(parse_margin(input)?),
        _ => {
            // A property this engine does not know: consume it and move on.
            while input.next().is_ok() {}
            return Ok(None);
        }
    };
    input.expect_exhausted().map_err(|_| ())?;
    Ok(Some(declaration))
}

fn parse_declarations<'i>(input: &mut Parser<'i>) -> Vec<Declaration> {
    let mut declarations = Vec::new();
    while !input.is_exhausted() {
        if input.try_parse(|input| input.expect_semicolon()).is_ok() {
            continue;
        }
        let name = match input.expect_ident_cloned() {
            Ok(name) => name.to_ascii_lowercase(),
            Err(_) => {
                let _ = input.next();
                continue;
            }
        };
        if input.expect_colon().is_err() {
            skip_to_semicolon(input);
            continue;
        }
        let parsed = input.parse_until_before(Delimiter::Semicolon, |input| {
            Ok::<_, ParseError<()>>(parse_value(&name, input).ok().flatten())
        });
        if let Ok(Some(declaration)) = parsed {
            declarations.push(declaration);
        }
        let _ = input.expect_semicolon();
    }
    declarations
}

fn skip_to_semicolon<'i>(input: &mut Parser<'i>) {
    let _ = input.parse_until_before(Delimiter::Semicolon, |input| {
        while input.next().is_ok() {}
        Ok::<(), ParseError<()>>(())
    });
    let _ = input.expect_semicolon();
}

// ---------------------------------------------------------------------------
// Stylesheet and cascade
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Rule {
    selectors: Vec<Selector>,
    declarations: Vec<Declaration>,
}

/// A parsed stylesheet, ready to compute styles against an element tree.
#[derive(Clone, Debug, Default)]
pub struct Stylesheet {
    rules: Vec<Rule>,
}

impl Stylesheet {
    pub fn parse(css: &str) -> Self {
        let mut parser = Parser::new(css);
        let mut rules = Vec::new();
        let mut prelude_start = parser.position();
        loop {
            let token_start = parser.position();
            match parser.next_including_whitespace_and_comments() {
                Ok(Token::CurlyBracketBlock) => {
                    let prelude = parser.slice(prelude_start..token_start);
                    let at_rule = prelude.trim_start().starts_with('@');
                    let mut declarations = Vec::new();
                    let _ = parser.parse_nested_block(|input| -> Result<(), ParseError<()>> {
                        if at_rule {
                            // At-rules are unsupported: consume the block, keep nothing.
                            while input.next().is_ok() {}
                        } else {
                            declarations = parse_declarations(input);
                        }
                        Ok(())
                    });
                    if !at_rule && !declarations.is_empty() {
                        if let Some(selectors) = parse_selector_list(prelude) {
                            rules.push(Rule { selectors, declarations });
                        }
                    }
                    prelude_start = parser.position();
                }
                Ok(Token::Semicolon) => prelude_start = parser.position(),
                // An unmatched closing token cannot be part of a selector.
                Ok(Token::CloseCurlyBracket)
                | Ok(Token::CloseSquareBracket)
                | Ok(Token::CloseParenthesis) => prelude_start = parser.position(),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        Stylesheet { rules }
    }

    /// Compute an element's style, resolving inheritance by walking its
    /// ancestors. For a whole tree, prefer [`Stylesheet::compute_with_parent`]
    /// and reuse each parent's result: this convenience recomputes ancestors
    /// for every element.
    pub fn compute<E: Element>(&self, element: &E) -> ComputedStyle {
        let parent = element.parent().map(|parent| self.compute(&parent));
        self.compute_with_parent(element, parent.as_ref())
    }

    /// Compute an element's style given its parent's already computed style.
    pub fn compute_with_parent<E: Element>(
        &self,
        element: &E,
        parent: Option<&ComputedStyle>,
    ) -> ComputedStyle {
        let mut style = match parent {
            Some(parent) => ComputedStyle::inherit_from(parent),
            None => ComputedStyle::initial(),
        };

        // (specificity, declaration), pushed in source order. The stable sort
        // below keeps source order for equal specificity, which is the cascade.
        let mut matched: Vec<(Specificity, Declaration)> = Vec::new();
        for rule in &self.rules {
            let mut best: Option<Specificity> = None;
            for selector in &rule.selectors {
                if selector.matches(element) {
                    best = Some(best.map_or(selector.specificity, |b| b.max(selector.specificity)));
                }
            }
            if let Some(specificity) = best {
                for declaration in &rule.declarations {
                    matched.push((specificity, *declaration));
                }
            }
        }
        matched.sort_by_key(|(specificity, _)| *specificity);
        for (_, declaration) in matched {
            declaration.apply(&mut style);
        }
        style
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Flat arena: index 0 is the root.
    struct Node {
        tag: &'static str,
        id: Option<&'static str>,
        classes: &'static [&'static str],
        parent: Option<usize>,
    }

    const TREE: &[Node] = &[
        Node { tag: "html", id: None, classes: &[], parent: None },
        Node { tag: "body", id: None, classes: &[], parent: Some(0) },
        Node { tag: "div", id: Some("main"), classes: &["card"], parent: Some(1) },
        Node { tag: "p", id: None, classes: &["lead"], parent: Some(2) },
        Node { tag: "span", id: None, classes: &[], parent: Some(3) },
        Node { tag: "p", id: None, classes: &[], parent: Some(1) },
    ];

    const HTML: usize = 0;
    const DIV: usize = 2;
    const P_LEAD: usize = 3;
    const SPAN: usize = 4;
    const P: usize = 5;

    #[derive(Clone, Copy)]
    struct El<'a> {
        tree: &'a [Node],
        index: usize,
    }

    impl<'a> Element for El<'a> {
        fn tag(&self) -> &str {
            self.tree[self.index].tag
        }

        fn id(&self) -> Option<&str> {
            self.tree[self.index].id
        }

        fn has_class(&self, class: &str) -> bool {
            self.tree[self.index].classes.iter().any(|c| *c == class)
        }

        fn parent(&self) -> Option<Self> {
            self.tree[self.index].parent.map(|parent| El { tree: self.tree, index: parent })
        }
    }

    fn style_at(css: &str, index: usize) -> ComputedStyle {
        Stylesheet::parse(css).compute(&El { tree: TREE, index })
    }

    const RED: Color = Color::rgb(255, 0, 0);
    const GREEN: Color = Color::rgb(0, 128, 0);
    const BLUE: Color = Color::rgb(0, 0, 255);

    #[test]
    fn root_gets_initial_values() {
        assert_eq!(style_at("", HTML), ComputedStyle::initial());
    }

    #[test]
    fn specificity_id_beats_class_beats_tag() {
        assert_eq!(style_at("#main { color: red } .card { color: green } div { color: blue }", DIV).color, RED);
        assert_eq!(style_at(".card { color: green } div { color: blue }", DIV).color, GREEN);
        assert_eq!(style_at("div { color: blue }", DIV).color, BLUE);
    }

    #[test]
    fn specificity_counts_every_compound() {
        // (0,0,2) beats (0,0,1) even though the single-tag rule comes later.
        assert_eq!(style_at("div p { color: red } p { color: blue }", P_LEAD).color, RED);
    }

    #[test]
    fn inheritance_carries_inheritable_properties_only() {
        let css = "body { color: blue; font-size: 20px; font-weight: bold; display: block; margin: 10px }";
        let style = style_at(css, SPAN); // span > p.lead > div > body
        assert_eq!(style.color, BLUE);
        assert_eq!(style.font_size_px, 20.0);
        assert_eq!(style.font_weight, 700);
        assert_eq!(style.display, Display::Inline);
        assert_eq!(style.margin, Margin::ZERO);
    }

    #[test]
    fn inheritance_is_overridden_on_the_child() {
        let css = "body { color: blue } p { color: red }";
        assert_eq!(style_at(css, P_LEAD).color, RED);
        assert_eq!(style_at(css, SPAN).color, RED); // span inherits p's red
    }

    #[test]
    fn cascade_order_later_rule_wins_on_ties() {
        assert_eq!(style_at("p { color: red } p { color: blue }", P).color, BLUE);
    }

    #[test]
    fn cascade_order_specificity_beats_source_order() {
        assert_eq!(style_at(".lead { color: green } p { color: red }", P_LEAD).color, GREEN);
    }

    #[test]
    fn descendant_selector_matches_deep_ancestors() {
        assert_eq!(style_at("div span { color: red }", SPAN).color, RED); // span > p.lead > div
        assert_eq!(style_at("div p { color: red }", P).color, Color::BLACK); // p is not inside div
    }

    #[test]
    fn descendant_requires_an_ancestor_in_order() {
        assert_eq!(style_at("span p { color: red }", P_LEAD).color, Color::BLACK);
    }

    #[test]
    fn compound_selector_needs_every_simple_selector() {
        assert_eq!(style_at("div#main.card p.lead { color: red }", P_LEAD).color, RED);
        assert_eq!(style_at("div#other p { color: red }", P_LEAD).color, Color::BLACK);
        assert_eq!(style_at("div.card.other p { color: red }", P_LEAD).color, Color::BLACK);
    }

    #[test]
    fn universal_selector_matches_everything() {
        assert_eq!(style_at("* { color: red }", SPAN).color, RED);
    }

    #[test]
    fn selector_list_applies_each_selector() {
        let css = "h1, .lead { color: red }";
        assert_eq!(style_at(css, P_LEAD).color, RED);
        assert_eq!(style_at(css, P).color, Color::BLACK);
    }

    #[test]
    fn selector_list_uses_most_specific_matching_selector() {
        // `.lead` matches the p, so the declaration counts as (0,1,0), not (0,0,1).
        let css = ".lead, p { color: red } p { color: blue }";
        assert_eq!(style_at(css, P_LEAD).color, RED);
        assert_eq!(style_at(css, P).color, BLUE);
    }

    #[test]
    fn unsupported_selectors_are_dropped_not_misapplied() {
        for css in [
            "p:hover { color: red }",
            "p::before { color: red }",
            "div > p { color: red }",
            "p + p { color: red }",
            "p ~ p { color: red }",
            "[data-x] { color: red }",
            "#123 { color: red }",
        ] {
            assert_eq!(style_at(css, P).color, Color::BLACK, "{css}");
        }
    }

    #[test]
    fn unsupported_selector_in_a_list_drops_the_whole_rule() {
        assert_eq!(style_at("p, p:hover { color: red }", P).color, Color::BLACK);
    }

    #[test]
    fn invalid_declarations_are_dropped_and_parsing_continues() {
        let css = "p { color: notacolor; font-size: 12; font-weight: 9999; display: banana; \
                   margin: 1px 2px 3px 4px 5px; color: green }";
        let style = style_at(css, P);
        assert_eq!(style.color, GREEN);
        assert_eq!(style.font_size_px, 16.0);
        assert_eq!(style.font_weight, 400);
        assert_eq!(style.display, Display::Inline);
        assert_eq!(style.margin, Margin::ZERO);
    }

    #[test]
    fn margin_shorthand_expands_one_to_four_values() {
        let cases = [
            ("margin: 1px", [1.0, 1.0, 1.0, 1.0]),
            ("margin: 1px 2px", [1.0, 2.0, 1.0, 2.0]),
            ("margin: 1px 2px 3px", [1.0, 2.0, 3.0, 2.0]),
            ("margin: 1px 2px 3px 4px", [1.0, 2.0, 3.0, 4.0]),
        ];
        for (declaration, [top, right, bottom, left]) in cases {
            let margin = style_at(&format!("p {{ {declaration} }}"), P).margin;
            let expected = Margin {
                top: Length::Px(top),
                right: Length::Px(right),
                bottom: Length::Px(bottom),
                left: Length::Px(left),
            };
            assert_eq!(margin, expected, "{declaration}");
        }
    }

    #[test]
    fn margin_accepts_auto_and_percent() {
        let margin = style_at("p { margin: 0 auto }", P).margin;
        assert_eq!(margin.top, Length::Px(0.0));
        assert_eq!(margin.right, Length::Auto);
        assert_eq!(margin.left, Length::Auto);
        assert_eq!(style_at("p { margin: 50% }", P).margin.top, Length::Percent(50.0));
    }

    #[test]
    fn colors_parse_from_hex_and_names() {
        assert_eq!(style_at("p { color: #f00 }", P).color, RED);
        assert_eq!(style_at("p { color: #FF0000 }", P).color, RED);
        assert_eq!(style_at("p { color: #00ff0080 }", P).color, Color { r: 0, g: 255, b: 0, a: 128 });
        assert_eq!(style_at("p { color: transparent }", P).color, Color::TRANSPARENT);
    }

    #[test]
    fn comments_and_whitespace_are_ignored() {
        let css = "/* c */ div /* x */ span { color: red; }";
        assert_eq!(style_at(css, SPAN).color, RED);
        assert_eq!(style_at("p{color:red}", P).color, RED);
    }

    #[test]
    fn at_rules_and_malformed_rules_are_dropped() {
        let css = "@media screen { p { color: red } } p { color: green }";
        assert_eq!(style_at(css, P).color, GREEN);
        assert_eq!(style_at("p { color: red", P).color, RED); // unclosed rule closes at EOF
        assert_eq!(style_at("} p { color: red }", P).color, RED);
    }
}
