# rbun

Embed Bun's JavaScript runtime in Rust, with a public API modeled on rquickjs.
The pinned engine is **Bun 1.5.0** (`9749a871ac9f4fec0bc51eea60116890314e5e37`).

```toml
[dependencies]
rbun = "0.6.0"
```

rbun requires `libbun_embed.dylib` at build time and runtime. Its build script downloads
the prebuilt library (125 MB, from the release `bun-embed-9749a871ac9f-abi4`) into Cargo's
target directory and checks its SHA-256. It supports Apple Silicon and Intel on macOS 13 or
newer.

To build without a network, or with a library of your own, set `RBUN_BUN_LIB_DIR` to the
directory that `libbun_embed.dylib` is in. Nothing is downloaded then. To rule the download
out, turn off the default `download` feature: without the variable, the build then fails.

The final executable also needs an rpath to the library. Add this to your
application's `build.rs`:

```rust
fn main() {
    if let Ok(dir) = std::env::var("DEP_BUN_EMBED_LIB_DIR") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{dir}");
    }
}
```

Call `rbun::run_internal_process_mode()` first in `main`. Each thread gets one
Bun VM shared by its contexts. Applications must distribute the dylib alongside
their executable and point an rpath at the bundled library.

The default `macro` feature enables `#[rbun::class]` and `#[rbun::methods]`.
See the [repository documentation](https://github.com/KeyChord/rbun) for examples,
the async API, source builds, and differences from rquickjs and the Bun CLI.
