//! window: the native window, event loop, and input. Owned by agent/window.
//!
//! This is the platform layer: it owns the tao window and event loop and
//! translates tao events into the small [`BrowserEvent`] vocabulary the rest of
//! the browser consumes. It knows nothing about layout, paint, tabs or chrome.
//!
//! Two kinds of API:
//! - [`run`] / [`run_with`]: open the window and pump events.
//! - [`hit_test`], [`scroll_clamp`]: pure geometry helpers, unit tested.

use tao::dpi::LogicalSize;
use tao::event::{
    ElementState, Event, KeyEvent, MouseButton as TaoMouseButton, MouseScrollDelta, WindowEvent,
};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::keyboard::{Key as TaoKey, KeyCode, ModifiersState};
use tao::window::WindowBuilder;

/// Keyboard modifiers held at the time of an event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    /// Windows key / Super / Command.
    pub logo: bool,
}

impl Modifiers {
    fn from_tao(state: ModifiersState) -> Self {
        Self {
            shift: state.shift_key(),
            ctrl: state.control_key(),
            alt: state.alt_key(),
            logo: state.super_key(),
        }
    }
}

/// A key the browser cares about.
///
/// Printable keys arrive as [`Key::Character`] using the active keyboard
/// layout, with ASCII letters lowercased. Text intended for an input field
/// arrives separately as [`BrowserEvent::Char`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Escape,
    Enter,
    Tab,
    Backspace,
    Delete,
    Space,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    /// F1..=F12. Other function keys are [`Key::Other`].
    Function(u8),
    /// A printable key from the active layout, e.g. `'l'`, `'/'`, `' '`.
    Character(char),
    /// Modifier keys, media keys, F13+ and anything else the browser ignores.
    Other,
}

/// A mouse button, collapsed to what a browser handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Other,
}

/// Everything the platform layer reports to the browser.
///
/// Mouse positions are in physical pixels relative to the top-left of the
/// window's client area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BrowserEvent {
    /// The drawable area changed size.
    Resize { width: u32, height: u32 },
    /// The cursor moved to `(x, y)`.
    MouseMove { x: f64, y: f64 },
    /// A mouse button was pressed at `(x, y)`.
    MouseDown { x: f64, y: f64, button: MouseButton },
    /// A mouse button was released at `(x, y)`.
    MouseUp { x: f64, y: f64, button: MouseButton },
    /// Wheel or touchpad scroll in pixels, positive scrolling down (the scroll
    /// offset grows): `offset = scroll_clamp(offset + dy, content_h, viewport_h)`.
    Wheel(f64),
    /// A key was pressed, including auto-repeat. `modifiers` is the state at
    /// press time. Key releases are not reported.
    Key { code: Key, modifiers: Modifiers },
    /// Text produced by a keypress, with control characters removed.
    Char(char),
    /// The window gained (`true`) or lost (`false`) focus.
    Focus(bool),
    /// The window should be redrawn.
    Redraw,
    /// The user asked to close the window. The loop exits after this.
    Close,
}

/// A rectangle in physical pixels: top-left `(x, y)`, size `w` by `h`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    /// Whether `(px, py)` is inside.
    ///
    /// Edges are half-open (top-left inside, bottom-right outside), matching
    /// how layout boxes tile the page. Empty or negative-size rects contain
    /// nothing.
    pub fn contains(&self, px: f64, py: f64) -> bool {
        self.w > 0.0
            && self.h > 0.0
            && px >= self.x
            && px < self.x + self.w
            && py >= self.y
            && py < self.y + self.h
    }
}

/// Index of the topmost rect containing `point`, if any.
///
/// `rects` is in paint order (back to front), so the last match wins: that is
/// the rect the user visually clicked on.
pub fn hit_test(rects: &[Rect], point: (f64, f64)) -> Option<usize> {
    let (x, y) = point;
    rects.iter().rposition(|r| r.contains(x, y))
}

/// Clamp a scroll offset to the scrollable range.
///
/// The valid range is `0.0..=(content_h - viewport_h)`; when the content is
/// shorter than the viewport the only valid offset is `0.0`. A NaN offset or
/// viewport collapses to `0.0`.
pub fn scroll_clamp(offset: f64, content_h: f64, viewport_h: f64) -> f64 {
    let max = (content_h - viewport_h).max(0.0);
    if offset.is_nan() {
        0.0
    } else {
        offset.clamp(0.0, max)
    }
}

/// Pixels per line for line-based wheel deltas (a Windows wheel notch is
/// typically 3 lines).
pub const LINE_HEIGHT_PX: f64 = 40.0;

/// Wheel delta in pixels, positive = scroll down.
///
/// tao reports positive deltas as "away from the user" (wheel up), so the sign
/// is flipped to match scroll offsets, which grow downwards.
fn wheel_dy(delta: MouseScrollDelta) -> f64 {
    match delta {
        MouseScrollDelta::LineDelta(_, y) => -f64::from(y) * LINE_HEIGHT_PX,
        MouseScrollDelta::PixelDelta(pos) => -pos.y,
        _ => 0.0,
    }
}

/// Open the default Erbium window and run the event loop, ignoring events.
///
/// Kept for `main.rs`; real integrations use [`run_with`].
pub fn run() {
    run_with(|_| {});
}

/// Open the default Erbium window and call `callback` for every
/// [`BrowserEvent`].
///
/// Never returns: when the window is closed [`BrowserEvent::Close`] is
/// delivered and the loop exits the process. Redraws are requested after each
/// batch of events, so the browser paints once per batch.
pub fn run_with<F>(mut callback: F) -> !
where
    F: FnMut(BrowserEvent) + 'static,
{
    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("Erbium")
        .with_inner_size(LogicalSize::new(1280.0, 800.0))
        .build(&event_loop)
        .expect("window");

    // tao does not promise an initial Resized on every platform; report the
    // real size up front so the first paint has a viewport.
    let size = window.inner_size();
    callback(BrowserEvent::Resize {
        width: size.width,
        height: size.height,
    });

    let mut modifiers = Modifiers::default();
    let mut cursor = (0.0, 0.0);

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent { event, .. } => match event {
                WindowEvent::CloseRequested => {
                    callback(BrowserEvent::Close);
                    *control_flow = ControlFlow::Exit;
                }
                WindowEvent::Resized(size) => callback(BrowserEvent::Resize {
                    width: size.width,
                    height: size.height,
                }),
                WindowEvent::ScaleFactorChanged { new_inner_size, .. } => {
                    callback(BrowserEvent::Resize {
                        width: new_inner_size.width,
                        height: new_inner_size.height,
                    })
                }
                WindowEvent::Focused(focused) => callback(BrowserEvent::Focus(focused)),
                WindowEvent::CursorMoved { position, .. } => {
                    cursor = (position.x, position.y);
                    callback(BrowserEvent::MouseMove {
                        x: position.x,
                        y: position.y,
                    });
                }
                WindowEvent::MouseInput { state, button, .. } => {
                    let (x, y) = cursor;
                    let button = mouse_button(button);
                    match state {
                        ElementState::Pressed => callback(BrowserEvent::MouseDown { x, y, button }),
                        ElementState::Released => callback(BrowserEvent::MouseUp { x, y, button }),
                        _ => {}
                    }
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    callback(BrowserEvent::Wheel(wheel_dy(delta)))
                }
                WindowEvent::ModifiersChanged(state) => modifiers = Modifiers::from_tao(state),
                WindowEvent::KeyboardInput {
                    event,
                    is_synthetic,
                    ..
                } => {
                    // Synthetic events are focus-change bookkeeping for keys
                    // that were already down, not user input.
                    if !is_synthetic {
                        dispatch_key(&event, modifiers, &mut callback);
                    }
                }
                WindowEvent::ReceivedImeText(text) => {
                    for c in text.chars().filter(|c| !c.is_control()) {
                        callback(BrowserEvent::Char(c));
                    }
                }
                _ => {}
            },
            // One redraw per batch of events: the browser paints after it has
            // processed them all.
            Event::MainEventsCleared => window.request_redraw(),
            Event::RedrawRequested(_) => callback(BrowserEvent::Redraw),
            _ => {}
        }
    })
}

fn mouse_button(button: TaoMouseButton) -> MouseButton {
    match button {
        TaoMouseButton::Left => MouseButton::Left,
        TaoMouseButton::Right => MouseButton::Right,
        TaoMouseButton::Middle => MouseButton::Middle,
        _ => MouseButton::Other,
    }
}

fn dispatch_key<F: FnMut(BrowserEvent)>(event: &KeyEvent, modifiers: Modifiers, callback: &mut F) {
    if event.state != ElementState::Pressed {
        return;
    }
    let code = map_key(event.physical_key, &event.logical_key);
    callback(BrowserEvent::Key { code, modifiers });
    for c in text_chars(event.text) {
        callback(BrowserEvent::Char(c));
    }
}

/// Text from a keypress that should reach an input field: control characters
/// (`\r` for Enter, `\t` for Tab) are dropped, they are reported as [`Key`]s.
fn text_chars(text: Option<&str>) -> impl Iterator<Item = char> + '_ {
    text.into_iter()
        .flat_map(str::chars)
        .filter(|c| !c.is_control())
}

/// Map a tao key press to the browser's [`Key`].
///
/// Named keys come from the physical key (layout independent); everything else
/// falls back to the logical key so shortcuts follow the active layout.
fn map_key(physical: KeyCode, logical: &TaoKey<'_>) -> Key {
    use KeyCode as K;
    match physical {
        K::Escape => Key::Escape,
        K::Enter => Key::Enter,
        K::Tab => Key::Tab,
        K::Backspace => Key::Backspace,
        K::Delete => Key::Delete,
        K::Space => Key::Space,
        K::Home => Key::Home,
        K::End => Key::End,
        K::PageUp => Key::PageUp,
        K::PageDown => Key::PageDown,
        K::ArrowUp => Key::ArrowUp,
        K::ArrowDown => Key::ArrowDown,
        K::ArrowLeft => Key::ArrowLeft,
        K::ArrowRight => Key::ArrowRight,
        K::F1 => Key::Function(1),
        K::F2 => Key::Function(2),
        K::F3 => Key::Function(3),
        K::F4 => Key::Function(4),
        K::F5 => Key::Function(5),
        K::F6 => Key::Function(6),
        K::F7 => Key::Function(7),
        K::F8 => Key::Function(8),
        K::F9 => Key::Function(9),
        K::F10 => Key::Function(10),
        K::F11 => Key::Function(11),
        K::F12 => Key::Function(12),
        _ => match logical {
            TaoKey::Character(s) => s
                .chars()
                .next()
                .map_or(Key::Other, |c| Key::Character(c.to_ascii_lowercase())),
            _ => Key::Other,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_finds_the_rect_under_the_point() {
        let rects = [Rect::new(0.0, 0.0, 100.0, 40.0), Rect::new(0.0, 40.0, 100.0, 60.0)];
        assert_eq!(hit_test(&rects, (10.0, 10.0)), Some(0));
        assert_eq!(hit_test(&rects, (10.0, 50.0)), Some(1));
        assert_eq!(hit_test(&rects, (150.0, 10.0)), None);
    }

    #[test]
    fn hit_test_returns_the_topmost_rect() {
        let back = Rect::new(0.0, 0.0, 100.0, 100.0);
        let front = Rect::new(50.0, 50.0, 100.0, 100.0);
        let rects = [back, front];
        assert_eq!(hit_test(&rects, (60.0, 60.0)), Some(1));
        assert_eq!(hit_test(&rects, (10.0, 10.0)), Some(0));
        assert_eq!(hit_test(&rects, (200.0, 200.0)), None);
    }

    #[test]
    fn hit_test_edges_are_half_open() {
        let rect = Rect::new(10.0, 10.0, 20.0, 20.0);
        assert_eq!(hit_test(&[rect], (10.0, 10.0)), Some(0));
        assert_eq!(hit_test(&[rect], (29.9, 29.9)), Some(0));
        assert_eq!(hit_test(&[rect], (30.0, 10.0)), None);
        assert_eq!(hit_test(&[rect], (10.0, 30.0)), None);
        assert_eq!(hit_test(&[rect], (9.9, 10.0)), None);
    }

    #[test]
    fn hit_test_ignores_empty_rects_and_nan_points() {
        assert_eq!(hit_test(&[], (0.0, 0.0)), None);
        let empty = Rect::new(0.0, 0.0, 0.0, 50.0);
        assert_eq!(hit_test(&[empty], (0.0, 10.0)), None);
        let rect = Rect::new(0.0, 0.0, 10.0, 10.0);
        assert_eq!(hit_test(&[rect], (f64::NAN, 5.0)), None);
    }

    #[test]
    fn scroll_clamp_keeps_offset_in_range() {
        assert_eq!(scroll_clamp(0.0, 1000.0, 500.0), 0.0);
        assert_eq!(scroll_clamp(250.0, 1000.0, 500.0), 250.0);
        assert_eq!(scroll_clamp(500.0, 1000.0, 500.0), 500.0);
        assert_eq!(scroll_clamp(900.0, 1000.0, 500.0), 500.0);
        assert_eq!(scroll_clamp(-30.0, 1000.0, 500.0), 0.0);
    }

    #[test]
    fn scroll_clamp_handles_short_or_odd_content() {
        assert_eq!(scroll_clamp(100.0, 400.0, 500.0), 0.0);
        assert_eq!(scroll_clamp(100.0, 0.0, 500.0), 0.0);
        assert_eq!(scroll_clamp(10.0, f64::NAN, 500.0), 0.0);
        assert_eq!(scroll_clamp(10.0, 1000.0, f64::NAN), 0.0);
        assert_eq!(scroll_clamp(f64::NAN, 1000.0, 500.0), 0.0);
    }

    #[test]
    fn wheel_dy_is_pixels_and_positive_down() {
        assert_eq!(wheel_dy(MouseScrollDelta::LineDelta(0.0, 1.0)), -LINE_HEIGHT_PX);
        assert_eq!(wheel_dy(MouseScrollDelta::LineDelta(0.0, -1.0)), LINE_HEIGHT_PX);
        let pixel = MouseScrollDelta::PixelDelta(tao::dpi::PhysicalPosition::new(0.0, -12.0));
        assert_eq!(wheel_dy(pixel), 12.0);
    }

    #[test]
    fn map_key_named_keys() {
        assert_eq!(map_key(KeyCode::ArrowLeft, &TaoKey::ArrowLeft), Key::ArrowLeft);
        assert_eq!(map_key(KeyCode::Escape, &TaoKey::Escape), Key::Escape);
        assert_eq!(map_key(KeyCode::PageDown, &TaoKey::PageDown), Key::PageDown);
        assert_eq!(map_key(KeyCode::F5, &TaoKey::F5), Key::Function(5));
    }

    #[test]
    fn map_key_falls_back_to_the_logical_character() {
        assert_eq!(map_key(KeyCode::KeyL, &TaoKey::Character("l")), Key::Character('l'));
        assert_eq!(map_key(KeyCode::KeyL, &TaoKey::Character("L")), Key::Character('l'));
        assert_eq!(map_key(KeyCode::Slash, &TaoKey::Character("/")), Key::Character('/'));
    }

    #[test]
    fn map_key_unknown_is_other() {
        assert_eq!(map_key(KeyCode::ShiftLeft, &TaoKey::Shift), Key::Other);
    }

    #[test]
    fn modifiers_are_mapped_from_tao() {
        let m = Modifiers::from_tao(ModifiersState::SHIFT | ModifiersState::CONTROL);
        assert_eq!(
            m,
            Modifiers {
                shift: true,
                ctrl: true,
                alt: false,
                logo: false,
            }
        );
    }

    #[test]
    fn text_chars_drops_control_characters() {
        assert_eq!(text_chars(Some("a")).collect::<Vec<_>>(), vec!['a']);
        assert!(text_chars(Some("\r")).next().is_none());
        assert!(text_chars(Some("\t")).next().is_none());
        assert!(text_chars(None).next().is_none());
        assert_eq!(text_chars(Some("é ")).collect::<Vec<_>>(), vec!['é', ' ']);
    }
}
