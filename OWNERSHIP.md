# Module ownership (wave 1)

This is a fully Rust browser. No Chromium, no WebView2, no webview at all. Every pixel and every byte is ours.

| Module | Owner | Job |
| --- | --- | --- |
| `src/net.rs` | agent/net | HTTP(S) fetching in Rust, timeouts, size caps |
| `src/dom.rs` | agent/dom | HTML parse -> arena DOM with query helpers |
| `src/css.rs` | agent/css | CSS parse, selector matching, cascade |
| `src/layout.rs` | agent/layout | box tree, block/inline layout, line wrapping |
| `src/paint.rs` | agent/paint | RGBA canvas, glyph rasterization, softbuffer window present |
| `src/window.rs` | agent/window | native window, input events, scrolling, hit testing |
| `src/chrome.rs` | agent/chrome | native Rust browser chrome: address bar, buttons, menu (no HTML) |
| `src/tabs.rs` | agent/tabs | tab model, per-tab state, session |
| `src/js.rs` | agent/js | JS runtime experiment (boa), bridge |
| `src/main.rs` | main agent | wiring only, never edited by module agents |

## Rules

- Edit only your own module file (plus your tests inside it). Cargo.toml dependency additions are allowed; the main agent merges them as a union.
- Modules are independent. Define a small, documented public API; integration across modules is the main agent's job. Do not edit another module to "fix" its interface.
- Pure Rust only: std and Rust crates. No Chromium, no WebView2, no HTML-rendering webview of any kind.
- Every module ships unit tests: `cargo test` must pass.
- Commit on your own branch `agent/<module>`. Do not merge, do not push.
