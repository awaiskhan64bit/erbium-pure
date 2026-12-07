# Erbium

A fully Rust browser. No Chromium, no webview: we parse HTML, resolve CSS, lay out, and paint every pixel ourselves, in Rust.



## Build

```
cargo run
cargo test
```

Requires Rust with the GNU toolchain (see `.cargo/config.toml` in the old repo for the rust-lld setup if no MSVC linker is installed).
