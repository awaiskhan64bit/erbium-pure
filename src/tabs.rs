//! `tabs`: the browser's tab and session model.
//!
//! A [`Tab`] owns everything per-page that is not the layout tree itself:
//! title, URL, scroll offset, zoom, private-mode flag and a bounded
//! back/forward [`History`]. Numeric state (`id`, `scroll_y`, `zoom`,
//! `private`) is kept in plain `Copy` scalars so it can be snapshotted
//! cheaply; only strings and history entries allocate.
//!
//! [`TabSet`] maintains the invariants a browser needs:
//! - there is always at least one tab,
//! - the active index is always in range,
//! - the number of tabs never exceeds its cap.
//!
//! Sessions serialize to JSON with a version field and are restored under a
//! hard cap on tabs and bytes; corrupt or future-format input is rejected
//! with a [`SessionError`] instead of panicking.

use serde::{Deserialize, Serialize};

/// Stable handle for a tab within a [`TabSet`].
pub type TabId = u64;

/// Default bound for a tab's back/forward stack.
pub const HISTORY_LIMIT: usize = 64;
/// Hard ceiling for a restored tab's history stack.
pub const MAX_HISTORY_LIMIT: usize = 1024;

/// Smallest allowed zoom factor.
pub const MIN_ZOOM: f32 = 0.25;
/// Largest allowed zoom factor.
pub const MAX_ZOOM: f32 = 5.0;
/// Zoom factor of a fresh tab.
pub const DEFAULT_ZOOM: f32 = 1.0;

/// Current session format version.
pub const SESSION_VERSION: u32 = 1;
/// Hard cap on the number of tabs in a session or [`TabSet`].
pub const MAX_SESSION_TABS: usize = 256;
/// Hard cap on the serialized session size accepted on restore.
pub const MAX_SESSION_BYTES: usize = 8 * 1024 * 1024;

fn default_history_limit() -> usize {
    HISTORY_LIMIT
}

/// One visited page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub scroll_y: f32,
}

/// Bounded back/forward history for one tab.
///
/// `back` holds past pages oldest-first, `forward` holds pages to revisit
/// with the nearest one last, and `current` is the page on screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct History {
    current: Option<HistoryEntry>,
    back: Vec<HistoryEntry>,
    forward: Vec<HistoryEntry>,
    #[serde(default = "default_history_limit")]
    limit: usize,
}

impl Default for History {
    fn default() -> Self {
        Self::new(HISTORY_LIMIT)
    }
}

impl History {
    /// Creates empty history bounded to `limit` entries per stack (at least 1).
    pub fn new(limit: usize) -> Self {
        Self {
            current: None,
            back: Vec::new(),
            forward: Vec::new(),
            limit: limit.max(1),
        }
    }

    /// Maximum number of entries kept in each stack.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Changes the bound, dropping the oldest entries if it shrinks.
    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit.max(1);
        self.truncate();
    }

    fn truncate(&mut self) {
        if self.back.len() > self.limit {
            self.back.drain(..self.back.len() - self.limit);
        }
        if self.forward.len() > self.limit {
            self.forward.drain(..self.forward.len() - self.limit);
        }
    }

    /// The page currently shown, if any.
    pub fn current(&self) -> Option<&HistoryEntry> {
        self.current.as_ref()
    }

    /// Number of pages that can be reached with [`go_back`](Self::go_back).
    pub fn back_len(&self) -> usize {
        self.back.len()
    }

    /// Number of pages that can be reached with [`go_forward`](Self::go_forward).
    pub fn forward_len(&self) -> usize {
        self.forward.len()
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Records a new page: the current page moves to the back stack and the
    /// forward stack is dropped, as in every browser.
    pub fn navigate(&mut self, entry: HistoryEntry) {
        if let Some(current) = self.current.replace(entry) {
            self.back.push(current);
            self.truncate();
        }
        self.forward.clear();
    }

    /// Moves to the previous page. Returns a copy of the new current entry.
    pub fn go_back(&mut self) -> Option<HistoryEntry> {
        let entry = self.back.pop()?;
        if let Some(current) = self.current.replace(entry) {
            self.forward.push(current);
        }
        self.current.clone()
    }

    /// Moves to the next page. Returns a copy of the new current entry.
    pub fn go_forward(&mut self) -> Option<HistoryEntry> {
        let entry = self.forward.pop()?;
        if let Some(current) = self.current.replace(entry) {
            self.back.push(current);
            self.truncate();
        }
        self.current.clone()
    }
}

/// One browser tab.
///
/// `url` and `title` mirror the current history entry for cheap display;
/// [`navigate`](Self::navigate), [`go_back`](Self::go_back) and
/// [`go_forward`](Self::go_forward) keep them in sync. Later each tab will
/// also own its layout tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub id: TabId,
    pub title: String,
    pub url: String,
    pub scroll_y: f32,
    pub zoom: f32,
    pub private: bool,
    pub history: History,
}

impl Tab {
    /// A fresh, empty tab with the given id.
    pub fn new(id: TabId) -> Self {
        Self {
            id,
            title: String::from("New Tab"),
            url: String::new(),
            scroll_y: 0.0,
            zoom: DEFAULT_ZOOM,
            private: false,
            history: History::default(),
        }
    }

    /// Points the tab at `url`, resetting scroll and recording history.
    pub fn navigate(&mut self, url: impl Into<String>) {
        let url = url.into();
        self.url = url.clone();
        self.scroll_y = 0.0;
        self.history.navigate(HistoryEntry {
            url,
            title: self.title.clone(),
            scroll_y: 0.0,
        });
    }

    /// Restores the previous page. Returns whether there was one.
    pub fn go_back(&mut self) -> bool {
        match self.history.go_back() {
            Some(entry) => {
                self.apply(entry);
                true
            }
            None => false,
        }
    }

    /// Restores the next page. Returns whether there was one.
    pub fn go_forward(&mut self) -> bool {
        match self.history.go_forward() {
            Some(entry) => {
                self.apply(entry);
                true
            }
            None => false,
        }
    }

    fn apply(&mut self, entry: HistoryEntry) {
        self.url = entry.url;
        self.title = entry.title;
        self.scroll_y = entry.scroll_y;
    }

    /// Clamps caller-controlled state into valid ranges (used after restore).
    fn sanitize(&mut self) {
        if !self.zoom.is_finite() {
            self.zoom = DEFAULT_ZOOM;
        }
        self.zoom = self.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        if !self.scroll_y.is_finite() || self.scroll_y < 0.0 {
            self.scroll_y = 0.0;
        }
        self.history
            .set_limit(self.history.limit().clamp(1, MAX_HISTORY_LIMIT));
    }
}

/// An ordered collection of tabs with one active tab.
#[derive(Debug, Clone)]
pub struct TabSet {
    tabs: Vec<Tab>,
    active: usize,
    next_id: TabId,
    cap: usize,
}

impl TabSet {
    /// Creates a set with one blank tab. `cap` is clamped to
    /// `1..=MAX_SESSION_TABS`.
    pub fn new(cap: usize) -> Self {
        let cap = cap.clamp(1, MAX_SESSION_TABS);
        Self {
            tabs: vec![Tab::new(1)],
            active: 0,
            next_id: 2,
            cap,
        }
    }

    /// Maximum number of tabs this set may hold.
    pub fn cap(&self) -> usize {
        self.cap
    }

    /// Number of open tabs; never zero.
    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    /// All tabs in display order.
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// Index of the active tab, always a valid index into [`tabs`](Self::tabs).
    pub fn active_index(&self) -> usize {
        self.active
    }

    /// The active tab.
    pub fn active(&self) -> &Tab {
        &self.tabs[self.active]
    }

    /// The active tab, mutably.
    pub fn active_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    /// Looks a tab up by id.
    pub fn get(&self, id: TabId) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    /// Looks a tab up by id, mutably.
    pub fn get_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    /// Opens a tab at the end and activates it. Returns `None` at the cap.
    pub fn open(&mut self, url: impl Into<String>) -> Option<TabId> {
        if self.tabs.len() >= self.cap {
            return None;
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut tab = Tab::new(id);
        let url = url.into();
        if !url.is_empty() {
            tab.navigate(url);
        }
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        Some(id)
    }

    /// Closes `id`. The last remaining tab cannot be closed, so the set is
    /// never empty. Returns whether a tab was closed.
    pub fn close(&mut self, id: TabId) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        if self.tabs.len() == 1 {
            return false;
        }
        self.tabs.remove(index);
        if index < self.active {
            self.active -= 1;
        } else if index == self.active {
            self.active = self.active.min(self.tabs.len() - 1);
        }
        true
    }

    /// Makes `id` active. Returns false for an unknown id.
    pub fn activate(&mut self, id: TabId) -> bool {
        match self.index_of(id) {
            Some(index) => {
                self.active = index;
                true
            }
            None => false,
        }
    }

    /// Activates the next tab, wrapping around. Returns the new active id.
    pub fn next(&mut self) -> TabId {
        self.active = (self.active + 1) % self.tabs.len();
        self.active().id
    }

    /// Activates the previous tab, wrapping around. Returns the new active id.
    pub fn prev(&mut self) -> TabId {
        self.active = (self.active + self.tabs.len() - 1) % self.tabs.len();
        self.active().id
    }

    /// Snapshot of the set in its serialized shape.
    ///
    /// Private tabs are included: this is a mechanical snapshot. Callers that
    /// must not persist private browsing should filter before saving.
    pub fn to_session(&self) -> Session {
        Session {
            version: SESSION_VERSION,
            active: self.active,
            tabs: self.tabs.clone(),
        }
    }

    /// Serializes the set for later restore.
    pub fn save_json(&self) -> Result<String, SessionError> {
        serde_json::to_string(&self.to_session()).map_err(|err| SessionError::Json(err.to_string()))
    }

    /// Rebuilds a set from [`save_json`](Self::save_json) output.
    ///
    /// The result is truncated to `cap` tabs (never more than
    /// [`MAX_SESSION_TABS`]), its active index is clamped, and hostile values
    /// (zoom, scroll, history bounds) are sanitized. Empty, oversized,
    /// malformed or future-version sessions are rejected.
    pub fn restore_json(json: &str, cap: usize) -> Result<Self, SessionError> {
        if json.len() > MAX_SESSION_BYTES {
            return Err(SessionError::TooLarge);
        }
        let session: Session =
            serde_json::from_str(json).map_err(|err| SessionError::Json(err.to_string()))?;
        Self::from_session(session, cap)
    }

    /// Validates and rebuilds a set from a [`Session`].
    pub fn from_session(mut session: Session, cap: usize) -> Result<Self, SessionError> {
        if session.version != SESSION_VERSION {
            return Err(SessionError::UnsupportedVersion(session.version));
        }
        if session.tabs.is_empty() {
            return Err(SessionError::Empty);
        }

        let cap = cap.clamp(1, MAX_SESSION_TABS);
        session.tabs.truncate(cap);
        let active = session.active.min(session.tabs.len() - 1);

        let mut seen = std::collections::HashSet::with_capacity(session.tabs.len());
        let mut spare = 1;
        for tab in &mut session.tabs {
            tab.sanitize();
            if !seen.insert(tab.id) {
                while seen.contains(&spare) {
                    spare += 1;
                }
                tab.id = spare;
                seen.insert(spare);
            }
        }
        let next_id = seen.iter().copied().max().unwrap_or(0) + 1;

        Ok(Self {
            tabs: session.tabs,
            active,
            next_id,
            cap,
        })
    }
}

/// Serialized form of a [`TabSet`]. `version` guards the format.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    pub active: usize,
    pub tabs: Vec<Tab>,
}

/// Why a session could not be saved or restored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    /// The JSON blob is larger than [`MAX_SESSION_BYTES`].
    TooLarge,
    /// The blob is not valid session JSON.
    Json(String),
    /// The blob was written by an incompatible format version.
    UnsupportedVersion(u32),
    /// The blob contains no tabs.
    Empty,
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => write!(f, "session is too large"),
            Self::Json(err) => write!(f, "invalid session JSON: {err}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported session version {version}")
            }
            Self::Empty => write!(f, "session has no tabs"),
        }
    }
}

impl std::error::Error for SessionError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(url: &str) -> HistoryEntry {
        HistoryEntry {
            url: url.into(),
            ..Default::default()
        }
    }

    #[test]
    fn new_set_has_one_active_tab() {
        let set = TabSet::new(4);
        assert_eq!(set.len(), 1);
        assert_eq!(set.active_index(), 0);
        assert_eq!(set.active().id, set.tabs()[0].id);
    }

    #[test]
    fn cap_is_clamped() {
        assert_eq!(TabSet::new(0).cap(), 1);
        assert_eq!(TabSet::new(usize::MAX).cap(), MAX_SESSION_TABS);
    }

    #[test]
    fn open_activates_and_respects_cap() {
        let mut set = TabSet::new(2);
        let first = set.active().id;
        let second = set.open("https://b.example").unwrap();
        assert_eq!(set.len(), 2);
        assert_eq!(set.active().id, second);
        assert!(set.get(first).is_some());
        assert_eq!(set.open("https://c.example"), None);
        assert_eq!(set.len(), 2);
    }

    #[test]
    fn close_last_tab_is_refused() {
        let mut set = TabSet::new(4);
        let id = set.active().id;
        assert!(!set.close(id));
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn close_keeps_active_valid() {
        let mut set = TabSet::new(8);
        let a = set.active().id;
        let b = set.open("https://b.example").unwrap();
        let c = set.open("https://c.example").unwrap();

        // Active is c at index 2; closing b shifts it to index 1.
        assert!(set.close(b));
        assert_eq!(set.active().id, c);
        assert_eq!(set.active_index(), 1);

        // Closing the active tab falls back to a valid neighbour.
        assert!(set.close(c));
        assert_eq!(set.active().id, a);
        assert_eq!(set.active_index(), 0);

        assert!(!set.close(a));
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn close_unknown_id_is_ignored() {
        let mut set = TabSet::new(4);
        assert!(!set.close(999));
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn activate_unknown_id_is_ignored() {
        let mut set = TabSet::new(4);
        assert!(!set.activate(999));
        assert_eq!(set.active_index(), 0);
    }

    #[test]
    fn next_and_prev_wrap() {
        let mut set = TabSet::new(4);
        let a = set.active().id;
        let b = set.open("https://b.example").unwrap();

        assert_eq!(set.next(), a);
        assert_eq!(set.prev(), b);
        assert_eq!(set.prev(), a);
        assert_eq!(set.next(), b);
    }

    #[test]
    fn history_truncates_oldest() {
        let mut history = History::new(3);
        for i in 0..10 {
            history.navigate(entry(&format!("https://e/{i}")));
        }
        assert_eq!(history.back_len(), 3);
        assert_eq!(history.current().unwrap().url, "https://e/9");
        assert!(history.can_go_back());

        for expected in ["https://e/8", "https://e/7", "https://e/6"] {
            assert_eq!(history.go_back().unwrap().url, expected);
        }
        assert!(history.go_back().is_none());
        assert_eq!(history.forward_len(), 3);
    }

    #[test]
    fn navigate_clears_forward() {
        let mut history = History::new(8);
        history.navigate(entry("a"));
        history.navigate(entry("b"));
        assert!(history.go_back().is_some());
        assert!(history.can_go_forward());

        history.navigate(entry("c"));
        assert!(!history.can_go_forward());
        assert_eq!(history.current().unwrap().url, "c");
        assert_eq!(history.back_len(), 1);
    }

    #[test]
    fn shrinking_limit_truncates() {
        let mut history = History::new(10);
        for i in 0..10 {
            history.navigate(entry(&format!("https://e/{i}")));
        }
        history.set_limit(2);
        assert_eq!(history.limit(), 2);
        assert_eq!(history.back_len(), 2);
        assert_eq!(history.current().unwrap().url, "https://e/9");
    }

    #[test]
    fn tab_back_and_forward_restore_url() {
        let mut tab = Tab::new(1);
        tab.navigate("https://a.example");
        tab.navigate("https://b.example");

        assert!(tab.go_back());
        assert_eq!(tab.url, "https://a.example");
        assert!(tab.go_forward());
        assert_eq!(tab.url, "https://b.example");
    }

    #[test]
    fn session_round_trips() {
        let mut set = TabSet::new(8);
        set.active_mut().navigate("https://a.example");
        set.active_mut().title = "A".into();
        set.active_mut().scroll_y = 42.5;
        set.active_mut().zoom = 1.5;

        let b = set.open("https://b.example").unwrap();
        set.get_mut(b).unwrap().private = true;
        set.get_mut(b).unwrap().navigate("https://b2.example");
        set.get_mut(b).unwrap().go_back();

        let json = set.save_json().unwrap();
        let restored = TabSet::restore_json(&json, 8).unwrap();
        assert_eq!(restored.len(), set.len());
        assert_eq!(restored.active_index(), set.active_index());
        assert_eq!(restored.tabs(), set.tabs());
    }

    #[test]
    fn restore_truncates_to_cap() {
        let mut set = TabSet::new(8);
        for i in 0..6 {
            set.open(format!("https://{i}.example")).unwrap();
        }
        let json = set.save_json().unwrap();
        let restored = TabSet::restore_json(&json, 2).unwrap();
        assert_eq!(restored.len(), 2);
        assert_eq!(restored.cap(), 2);
        assert!(restored.active_index() < restored.len());
    }

    #[test]
    fn corrupt_json_is_rejected() {
        assert!(matches!(
            TabSet::restore_json("not json", 4),
            Err(SessionError::Json(_))
        ));
        assert!(matches!(
            TabSet::restore_json("", 4),
            Err(SessionError::Json(_))
        ));
        assert!(matches!(
            TabSet::restore_json(r#"{"version":1,"active":"x","tabs":[]}"#, 4),
            Err(SessionError::Json(_))
        ));

        let empty = r#"{"version":1,"active":0,"tabs":[]}"#;
        assert_eq!(TabSet::restore_json(empty, 4).unwrap_err(), SessionError::Empty);

        let future = r#"{"version":99,"active":0,"tabs":[]}"#;
        assert_eq!(
            TabSet::restore_json(future, 4).unwrap_err(),
            SessionError::UnsupportedVersion(99)
        );
    }

    #[test]
    fn oversized_session_is_rejected() {
        let huge = "x".repeat(MAX_SESSION_BYTES + 1);
        assert_eq!(
            TabSet::restore_json(&huge, 4).unwrap_err(),
            SessionError::TooLarge
        );
    }

    #[test]
    fn restore_clamps_hostile_values() {
        let json = r#"{"version":1,"active":5,"tabs":[
            {"id":1,"title":"x","url":"u","scroll_y":-3.0,"zoom":100.0,"private":false,
             "history":{"current":null,"back":[],"forward":[],"limit":0}}
        ]}"#;
        let set = TabSet::restore_json(json, 4).unwrap();
        assert_eq!(set.len(), 1);
        assert_eq!(set.active_index(), 0);
        assert_eq!(set.active().zoom, MAX_ZOOM);
        assert_eq!(set.active().scroll_y, 0.0);
        assert_eq!(set.active().history.limit(), 1);
    }

    #[test]
    fn restore_repairs_duplicate_ids() {
        let tab = |id| {
            format!(
                r#"{{"id":{id},"title":"t","url":"u","scroll_y":0.0,"zoom":1.0,"private":false,
                    "history":{{"current":null,"back":[],"forward":[],"limit":64}}}}"#
            )
        };
        let json = format!(
            r#"{{"version":1,"active":1,"tabs":[{},{}]}}"#,
            tab(7),
            tab(7)
        );
        let set = TabSet::restore_json(&json, 4).unwrap();
        assert_ne!(set.tabs()[0].id, set.tabs()[1].id);
        assert_eq!(set.active_index(), 1);
    }
}
