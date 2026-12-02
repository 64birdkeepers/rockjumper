# embed

A Rust program with the rockjumper engine in it. A script calls a Rust function, Rust calls a
module's export, an error is reported with its stack, and an async function awaits work a Rust
thread does.

```sh
cargo run -p embed
```

In a program of your own:

```toml
[dependencies]
rockjumper = { git = "https://github.com/64birdkeepers/rockjumper", rev = "<commit>" }
```

A signed macOS app with the hardened runtime needs the `com.apple.security.cs.allow-jit`
entitlement, or the engine only interprets.
