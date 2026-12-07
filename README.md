# Erbium

A fully Rust browser. No Chromium, no webview: we parse HTML, resolve CSS, lay out, and paint every pixel ourselves, in Rust.

The old Chromium-shell experiment lives in `C:\Users\awais\projects\erbium`; this is the clean-slate engine.

## Build

```
cargo run
cargo test
```

Requires Rust with the GNU toolchain (see `.cargo/config.toml` in the old repo for the rust-lld setup if no MSVC linker is installed).
