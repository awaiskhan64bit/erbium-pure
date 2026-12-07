//! erbium: a fully Rust browser. No Chromium, no webview, no engine we did not write.
mod chrome;
mod css;
mod dom;
mod js;
mod layout;
mod net;
mod paint;
mod tabs;
mod window;

fn main() {
    window::run();
}
