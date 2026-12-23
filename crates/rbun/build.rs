//! Links `libbun_embed.dylib`: the one in `RBUN_BUN_LIB_DIR`, or else the one that
//! `_build-bun` made in this checkout.
//!
//! `DEP_BUN_EMBED_LIB_DIR` tells the build script of the final binary where that is,
//! so that it can add an rpath.

use std::env;
use std::path::PathBuf;

/// The GitHub release with the library for this version: the Bun commit and the version of
/// the C ABI. `tests/versions.rs` checks that it is the same everywhere.
const RELEASE: &str = "bun-embed-9749a871ac9f-abi4";
const LIBRARY: &str = "libbun_embed.dylib";

fn main() {
    println!("cargo:rerun-if-env-changed=RBUN_BUN_LIB_DIR");
    println!("cargo:rerun-if-env-changed=DOCS_RS");
    // docs.rs only type-checks, and it does that on Linux.
    if env::var_os("DOCS_RS").is_some() {
        return;
    }
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    // `_build-bun` and `_build-bun --ios` leave the library in these.
    let build = match target_os.as_str() {
        "macos" => "release",
        "ios" => "ios",
        _ => panic!("rbun only supports macOS and iOS, not {target_os}: Bun's embedding library is not built for other systems."),
    };

    let configured = env::var_os("RBUN_BUN_LIB_DIR").filter(|dir| !dir.is_empty()).map(PathBuf::from);
    let checkout = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    let lib_dir = configured
        .clone()
        .unwrap_or_else(|| checkout.join("packages/com/github/oven-sh/bun/dist/build").join(build));
    let library = lib_dir.join(LIBRARY);
    // Before the check, so that the build runs again once the file is there.
    println!("cargo:rerun-if-changed={}", library.display());
    let (Ok(lib_dir), true) = (lib_dir.canonicalize(), library.is_file()) else {
        panic!("{}", how_to_get(&library, configured.is_some()));
    };

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=dylib=bun_embed");
    println!("cargo:lib_dir={}", lib_dir.display());
    // For this package's own tests and examples. It does not reach other packages.
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib_dir.display());
}

fn how_to_get(library: &std::path::Path, configured: bool) -> String {
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let from = if configured { "RBUN_BUN_LIB_DIR points to" } else { "RBUN_BUN_LIB_DIR is not set, so it was looked for in" };
    if env::var("CARGO_CFG_TARGET_OS").unwrap() == "ios" {
        return format!(
            "rbun needs {LIBRARY} for iOS, which is not at {}\n\
             ({from} that directory).\n\n\
             There is no prebuilt one. Build it in a checkout of rbun, which takes a while:\n\n\
             \x20 bun install && bun run _vendor generate && bun run _build-bun --ios\n",
            library.display()
        );
    }
    format!(
        "rbun needs {LIBRARY}, which is not at {}\n\
         ({from} that directory).\n\n\
         Download the prebuilt library:\n\n\
         \x20 dir=\"$HOME/.cache/rbun/{RELEASE}\" && mkdir -p \"$dir\"\n\
         \x20 curl -fL -o \"$dir/{LIBRARY}\" https://github.com/KeyChord/rbun/releases/download/{RELEASE}/libbun_embed-{arch}-apple-darwin.dylib\n\
         \x20 export RBUN_BUN_LIB_DIR=\"$dir\"\n\n\
         or build it in a checkout of rbun, which takes a while:\n\n\
         \x20 bun install && bun run _vendor generate && bun run _build-bun\n",
        library.display()
    )
}
