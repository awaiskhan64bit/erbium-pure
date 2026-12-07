//! chrome: the native Rust browser chrome. No HTML, no webview: this module is
//! a plain state machine. Input goes in through [`ChromeState::handle_char`] and
//! [`ChromeState::handle_key`], intent comes out as [`Action`], and state turns
//! into paint-independent [`DrawCmd`]s through [`ChromeState::layout`].
//!
//! Owned by agent/chrome. Does not depend on `paint` or `window`; `DrawCmd` is
//! this module's own type so the paint layer can consume it without a cycle.

#![allow(dead_code)] // wired into main by the main agent later

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

/// Straight RGBA colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color(pub u8, pub u8, pub u8, pub u8);

pub const COLOR_TAB_BG: Color = Color(38, 40, 46, 255);
pub const COLOR_TOOLBAR_BG: Color = Color(30, 32, 37, 255);
pub const COLOR_ADDRESS_BG: Color = Color(48, 51, 59, 255);
pub const COLOR_ADDRESS_FOCUSED: Color = Color(62, 66, 76, 255);
pub const COLOR_MENU_BG: Color = Color(44, 47, 54, 255);
pub const COLOR_TEXT: Color = Color(230, 232, 236, 255);
pub const COLOR_MUTED: Color = Color(148, 152, 162, 255);

/// One primitive the paint layer can draw. Coordinates are in logical pixels;
/// `Text::y` is the text baseline.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawCmd {
    Rect { x: f32, y: f32, w: f32, h: f32, color: Color },
    Text { x: f32, y: f32, text: String, size: f32, color: Color },
}

// ---------------------------------------------------------------------------
// Layout metrics
// ---------------------------------------------------------------------------

pub const TAB_STRIP_H: f32 = 28.0;
pub const TOOLBAR_H: f32 = 36.0;
/// Height of the whole chrome strip (tab strip + toolbar).
pub const CHROME_H: f32 = TAB_STRIP_H + TOOLBAR_H;
pub const ADDRESS_BAR_H: f32 = 26.0;
pub const MENU_ITEM_H: f32 = 24.0;
pub const MENU_W: f32 = 180.0;
const TAB_CHIP_W: f32 = 140.0;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// What the chrome shows about one tab. The full tab model lives in `tabs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabSummary {
    pub title: String,
    pub url: String,
}

impl TabSummary {
    pub fn new(title: impl Into<String>, url: impl Into<String>) -> Self {
        Self { title: title.into(), url: url.into() }
    }
}

/// A key press the chrome understands. `CtrlL` is Ctrl+L (focus address bar).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Backspace,
    Enter,
    Escape,
    CtrlL,
}

/// What the rest of the browser should do after the chrome handled input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    Navigate(String),
    NewTab,
    NewIncognitoTab,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ToggleReader,
}

/// One entry in the chrome menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    NewTab,
    NewIncognitoTab,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Reader,
}

impl MenuItem {
    pub const ALL: [MenuItem; 6] = [
        MenuItem::NewTab,
        MenuItem::NewIncognitoTab,
        MenuItem::ZoomIn,
        MenuItem::ZoomOut,
        MenuItem::ZoomReset,
        MenuItem::Reader,
    ];

    pub fn label(self) -> &'static str {
        match self {
            MenuItem::NewTab => "New tab",
            MenuItem::NewIncognitoTab => "New Incognito tab",
            MenuItem::ZoomIn => "Zoom in",
            MenuItem::ZoomOut => "Zoom out",
            MenuItem::ZoomReset => "Reset zoom",
            MenuItem::Reader => "Reader mode",
        }
    }
}

/// Zoom limits, in percent.
pub const ZOOM_MIN: u32 = 25;
pub const ZOOM_MAX: u32 = 300;
const ZOOM_STEP: u32 = 10;

/// The whole chrome: address bar, menu, zoom, tab summaries.
#[derive(Debug, Clone, PartialEq)]
pub struct ChromeState {
    address: String,
    focused: bool,
    menu_open: bool,
    zoom_percent: u32,
    tabs: Vec<TabSummary>,
}

impl Default for ChromeState {
    fn default() -> Self {
        Self {
            address: String::new(),
            focused: false,
            menu_open: false,
            zoom_percent: 100,
            tabs: Vec::new(),
        }
    }
}

impl ChromeState {
    pub fn new() -> Self {
        Self::default()
    }

    // -- accessors ----------------------------------------------------------

    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn focused(&self) -> bool {
        self.focused
    }

    pub fn menu_open(&self) -> bool {
        self.menu_open
    }

    pub fn zoom_percent(&self) -> u32 {
        self.zoom_percent
    }

    pub fn tabs(&self) -> &[TabSummary] {
        &self.tabs
    }

    /// Replace the address text, e.g. after a tab switch or navigation.
    pub fn set_address(&mut self, address: impl Into<String>) {
        self.address = address.into();
    }

    /// Replace the tab summaries shown in the tab strip.
    pub fn set_tabs(&mut self, tabs: Vec<TabSummary>) {
        self.tabs = tabs;
    }

    // -- input --------------------------------------------------------------

    /// A printable character. Only reaches the address bar while it is focused.
    // shortcut: address editing is append/backspace only, no cursor or selection;
    // add them when the address bar becomes a real text editor.
    pub fn handle_char(&mut self, c: char) {
        if self.focused && !c.is_control() {
            self.address.push(c);
        }
    }

    /// A non-printable key press.
    pub fn handle_key(&mut self, key: Key) -> Action {
        match key {
            Key::Backspace => {
                if self.focused {
                    self.address.pop(); // removes a whole UTF-8 char, never a byte
                }
                Action::None
            }
            Key::Enter => {
                if self.menu_open {
                    self.menu_open = false;
                    return Action::None;
                }
                if !self.focused {
                    return Action::None;
                }
                let url = normalize_url(&self.address);
                if url.is_empty() {
                    Action::None
                } else {
                    Action::Navigate(url)
                }
            }
            Key::Escape => {
                self.focused = false;
                self.menu_open = false;
                Action::None
            }
            Key::CtrlL => {
                self.focused = true;
                self.menu_open = false;
                Action::None
            }
        }
    }

    /// Open or close the chrome menu.
    pub fn toggle_menu(&mut self) {
        self.menu_open = !self.menu_open;
    }

    /// Activate a menu item. Applies chrome-local state (zoom) and returns what
    /// the rest of the browser should do. Always closes the menu.
    pub fn menu_select(&mut self, item: MenuItem) -> Action {
        self.menu_open = false;
        match item {
            MenuItem::NewTab => Action::NewTab,
            MenuItem::NewIncognitoTab => Action::NewIncognitoTab,
            MenuItem::ZoomIn => {
                self.zoom_percent = (self.zoom_percent + ZOOM_STEP).min(ZOOM_MAX);
                Action::ZoomIn
            }
            MenuItem::ZoomOut => {
                self.zoom_percent = self.zoom_percent.saturating_sub(ZOOM_STEP).max(ZOOM_MIN);
                Action::ZoomOut
            }
            MenuItem::ZoomReset => {
                self.zoom_percent = 100;
                Action::ZoomReset
            }
            MenuItem::Reader => Action::ToggleReader,
        }
    }

    // -- layout -------------------------------------------------------------

    /// Lay out the chrome strip for a viewport `width` pixels wide. Returns the
    /// primitives top to bottom: tab strip, toolbar, and the menu when open.
    pub fn layout(&self, width: f32) -> Vec<DrawCmd> {
        let width = width.max(0.0);
        let mut cmds = Vec::new();

        // Tab strip.
        cmds.push(DrawCmd::Rect { x: 0.0, y: 0.0, w: width, h: TAB_STRIP_H, color: COLOR_TAB_BG });
        let mut x = 6.0;
        for tab in &self.tabs {
            if x + TAB_CHIP_W > width {
                break;
            }
            cmds.push(DrawCmd::Rect {
                x,
                y: 4.0,
                w: TAB_CHIP_W,
                h: TAB_STRIP_H - 8.0,
                color: COLOR_ADDRESS_BG,
            });
            cmds.push(DrawCmd::Text {
                x: x + 8.0,
                y: 20.0,
                text: tab.title.clone(),
                size: 12.0,
                color: COLOR_TEXT,
            });
            x += TAB_CHIP_W + 4.0;
        }

        // Toolbar.
        let toolbar_y = TAB_STRIP_H;
        cmds.push(DrawCmd::Rect { x: 0.0, y: toolbar_y, w: width, h: TOOLBAR_H, color: COLOR_TOOLBAR_BG });

        let menu_btn_w = 28.0;
        let menu_btn_x = (width - menu_btn_w - 8.0).max(0.0);
        let addr_x = 8.0;
        let addr_w = (menu_btn_x - 8.0 - addr_x).max(0.0);
        let addr_y = toolbar_y + (TOOLBAR_H - ADDRESS_BAR_H) / 2.0;
        let addr_color = if self.focused { COLOR_ADDRESS_FOCUSED } else { COLOR_ADDRESS_BG };

        cmds.push(DrawCmd::Rect { x: addr_x, y: addr_y, w: addr_w, h: ADDRESS_BAR_H, color: addr_color });

        let (shown, text_color) = if self.address.is_empty() {
            ("Search or enter address".to_string(), COLOR_MUTED)
        } else {
            (self.address.clone(), COLOR_TEXT)
        };
        cmds.push(DrawCmd::Text { x: addr_x + 8.0, y: addr_y + 17.0, text: shown, size: 13.0, color: text_color });

        if self.zoom_percent != 100 && addr_w > 64.0 {
            cmds.push(DrawCmd::Text {
                x: (addr_x + addr_w - 48.0).max(addr_x + 8.0),
                y: addr_y + 17.0,
                text: format!("{}%", self.zoom_percent),
                size: 12.0,
                color: COLOR_MUTED,
            });
        }

        cmds.push(DrawCmd::Rect {
            x: menu_btn_x,
            y: addr_y,
            w: menu_btn_w,
            h: ADDRESS_BAR_H,
            color: if self.menu_open { COLOR_MENU_BG } else { COLOR_ADDRESS_BG },
        });
        cmds.push(DrawCmd::Text {
            x: menu_btn_x + 8.0,
            y: addr_y + 18.0,
            text: "\u{2261}".to_string(), // ≡
            size: 16.0,
            color: COLOR_TEXT,
        });

        // Menu dropdown, drawn over the page below the toolbar.
        if self.menu_open {
            let menu_x = (width - MENU_W - 8.0).max(0.0);
            let menu_y = toolbar_y + TOOLBAR_H;
            let menu_w = MENU_W.min(width);
            cmds.push(DrawCmd::Rect {
                x: menu_x,
                y: menu_y,
                w: menu_w,
                h: MENU_ITEM_H * MenuItem::ALL.len() as f32 + 8.0,
                color: COLOR_MENU_BG,
            });
            for (i, item) in MenuItem::ALL.iter().enumerate() {
                cmds.push(DrawCmd::Text {
                    x: menu_x + 10.0,
                    y: menu_y + 4.0 + MENU_ITEM_H * i as f32 + 16.0,
                    text: item.label().to_string(),
                    size: 13.0,
                    color: COLOR_TEXT,
                });
            }
        }

        cmds
    }
}

// ---------------------------------------------------------------------------
// URL handling
// ---------------------------------------------------------------------------

/// Turn address-bar text into a URL to navigate to.
///
/// - empty input stays empty (nothing to navigate),
/// - text with a scheme (`https://`, `about:`, `file:`, `data:`) is kept as typed,
/// - host-like text gets a scheme (`http` for localhost/loopback, `https` otherwise),
/// - everything else becomes a Google search.
pub fn normalize_url(input: &str) -> String {
    let s = input.trim();
    if s.is_empty() {
        return String::new();
    }

    if let Some((scheme, _)) = s.split_once("://") {
        let valid = !scheme.is_empty()
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if valid {
            return s.to_string();
        }
    }
    if s.starts_with("about:") || s.starts_with("file:") || s.starts_with("data:") {
        return s.to_string();
    }

    if looks_like_host(s) {
        let local = s.starts_with("localhost")
            || s.starts_with("127.")
            || s.starts_with("[::1]");
        // shortcut: only loopback defaults to http; other intranet hosts get https.
        return format!("{}{}", if local { "http://" } else { "https://" }, s);
    }

    search_url(s)
}

/// A Google search URL for `query`.
pub fn search_url(query: &str) -> String {
    format!("https://www.google.com/search?q={}", percent_encode(query))
}

fn looks_like_host(s: &str) -> bool {
    if s.starts_with("localhost") || s.starts_with("127.") || s.starts_with("[::1]") {
        return true;
    }
    !s.contains(char::is_whitespace) && s.contains('.') && !s.starts_with('.') && !s.ends_with('.')
}

/// Minimal application/x-www-form-urlencoded encoder for the search query.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn focused() -> ChromeState {
        let mut s = ChromeState::new();
        s.handle_key(Key::CtrlL);
        s
    }

    fn type_str(s: &mut ChromeState, text: &str) {
        for c in text.chars() {
            s.handle_char(c);
        }
    }

    #[test]
    fn typing_only_reaches_a_focused_address_bar() {
        let mut s = ChromeState::new();
        type_str(&mut s, "ignored");
        assert_eq!(s.address(), "");

        s.handle_key(Key::CtrlL);
        assert!(s.focused());
        type_str(&mut s, "example");
        assert_eq!(s.address(), "example");
    }

    #[test]
    fn backspace_removes_whole_utf8_chars() {
        let mut s = focused();
        type_str(&mut s, "héllo🦀");
        s.handle_key(Key::Backspace);
        assert_eq!(s.address(), "héllo");
        s.handle_key(Key::Backspace);
        assert_eq!(s.address(), "héll");
        s.handle_key(Key::Backspace);
        assert_eq!(s.address(), "hél");
    }

    #[test]
    fn backspace_on_empty_address_is_safe() {
        let mut s = focused();
        assert_eq!(s.handle_key(Key::Backspace), Action::None);
        assert_eq!(s.address(), "");
    }

    #[test]
    fn enter_navigates_with_normalized_url() {
        let mut s = focused();
        type_str(&mut s, "example.com");
        assert_eq!(s.handle_key(Key::Enter), Action::Navigate("https://example.com".into()));
    }

    #[test]
    fn enter_falls_back_to_google_search() {
        let mut s = focused();
        type_str(&mut s, "rust browser");
        assert_eq!(
            s.handle_key(Key::Enter),
            Action::Navigate("https://www.google.com/search?q=rust+browser".into())
        );
    }

    #[test]
    fn enter_with_empty_address_does_nothing() {
        let mut s = focused();
        assert_eq!(s.handle_key(Key::Enter), Action::None);
    }

    #[test]
    fn enter_without_focus_does_nothing() {
        let mut s = ChromeState::new();
        s.set_address("example.com");
        assert_eq!(s.handle_key(Key::Enter), Action::None);
    }

    #[test]
    fn normalize_keeps_known_schemes() {
        assert_eq!(normalize_url("https://example.com/a?b=1"), "https://example.com/a?b=1");
        assert_eq!(normalize_url("http://example.com"), "http://example.com");
        assert_eq!(normalize_url("about:blank"), "about:blank");
        assert_eq!(normalize_url("  example.com  "), "https://example.com");
    }

    #[test]
    fn normalize_defaults_loopback_to_http() {
        assert_eq!(normalize_url("localhost:8080"), "http://localhost:8080");
        assert_eq!(normalize_url("127.0.0.1:3000"), "http://127.0.0.1:3000");
    }

    #[test]
    fn normalize_searches_free_text_and_encodes_it() {
        assert_eq!(normalize_url("hello world"), "https://www.google.com/search?q=hello+world");
        assert_eq!(normalize_url("a & b"), "https://www.google.com/search?q=a+%26+b");
        assert_eq!(normalize_url(""), "");
    }

    #[test]
    fn escape_blurs_and_closes_menu() {
        let mut s = focused();
        s.toggle_menu();
        assert!(s.menu_open());
        s.handle_key(Key::Escape);
        assert!(!s.focused());
        assert!(!s.menu_open());
    }

    #[test]
    fn ctrl_l_focuses_and_closes_menu() {
        let mut s = ChromeState::new();
        s.toggle_menu();
        s.handle_key(Key::CtrlL);
        assert!(s.focused());
        assert!(!s.menu_open());
    }

    #[test]
    fn menu_items_dispatch_actions() {
        let mut s = ChromeState::new();
        s.toggle_menu();
        assert_eq!(s.menu_select(MenuItem::NewTab), Action::NewTab);
        assert!(!s.menu_open());
        assert_eq!(s.menu_select(MenuItem::NewIncognitoTab), Action::NewIncognitoTab);
        assert_eq!(s.menu_select(MenuItem::Reader), Action::ToggleReader);
        assert_eq!(s.menu_select(MenuItem::ZoomIn), Action::ZoomIn);
        assert!(s.zoom_percent() > 100);
    }

    #[test]
    fn zoom_clamps_between_25_and_300() {
        let mut s = ChromeState::new();
        for _ in 0..100 {
            s.menu_select(MenuItem::ZoomIn);
        }
        assert_eq!(s.zoom_percent(), ZOOM_MAX);
        for _ in 0..100 {
            s.menu_select(MenuItem::ZoomOut);
        }
        assert_eq!(s.zoom_percent(), ZOOM_MIN);
        s.menu_select(MenuItem::ZoomReset);
        assert_eq!(s.zoom_percent(), 100);
    }

    #[test]
    fn layout_emits_address_bar_rect_and_text() {
        let mut s = ChromeState::new();
        s.set_address("example.com");
        let cmds = s.layout(800.0);

        let addr = cmds
            .iter()
            .find_map(|c| match c {
                DrawCmd::Rect { x, y, w, h, color } if *color == COLOR_ADDRESS_BG => Some((*x, *y, *w, *h)),
                _ => None,
            })
            .expect("address bar rect");
        assert!(addr.2 > 0.0 && addr.3 > 0.0);

        assert!(cmds
            .iter()
            .any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "example.com")));
    }

    #[test]
    fn layout_draws_placeholder_when_address_is_empty() {
        let cmds = ChromeState::new().layout(800.0);
        assert!(cmds
            .iter()
            .any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Search or enter address")));
    }

    #[test]
    fn layout_draws_tabs_and_menu_items() {
        let mut s = ChromeState::new();
        s.set_tabs(vec![TabSummary::new("Erbium", "https://example.com")]);
        s.toggle_menu();
        let cmds = s.layout(800.0);
        let texts: Vec<&str> = cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(texts.contains(&"Erbium"));
        for item in MenuItem::ALL {
            assert!(texts.contains(&item.label()), "missing menu label {}", item.label());
        }
    }

    #[test]
    fn layout_survives_a_tiny_width() {
        let cmds = ChromeState::new().layout(10.0);
        assert!(!cmds.is_empty());
        for c in &cmds {
            match c {
                DrawCmd::Rect { w, h, .. } => assert!(*w >= 0.0 && *h >= 0.0),
                DrawCmd::Text { .. } => {}
            }
        }
    }
}
