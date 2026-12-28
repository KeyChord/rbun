//! Links `libbun_embed.dylib`. It is the first of these that there is:
//!
//! 1. the one in `RBUN_BUN_LIB_DIR`, which has to be there if that is set,
//! 2. in a checkout of rbun, the one that `_build-bun` made,
//! 3. with the `download` feature, the prebuilt one for this version, downloaded into `OUT_DIR`.
//!
//! `DEP_BUN_EMBED_LIB_DIR` tells the build script of the final binary where that is,
//! so that it can add an rpath.

use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, SystemTime};

/// The GitHub release with the library for this version: the Bun commit and the version of
/// the C ABI. `tests/versions.rs` checks that it is the same everywhere.
const RELEASE: &str = "bun-embed-9749a871ac9f-abi4";
const LIBRARY: &str = "libbun_embed.dylib";

/// The SHA-256 of the library in [`RELEASE`]. `publish.yaml` checks both before it publishes.
fn checksum(arch: &str) -> Option<&'static str> {
    Some(match arch {
        "aarch64" => "cab57875a06428cef01e73aff4381de9e0b99e6edb2451b6f4cd01fa77ee1cbb",
        "x86_64" => "912199078b34d9e6ab19955cd436c6a6546bfa084cf221339b70bb0930269ef2",
        _ => return None,
    })
}

fn main() {
    println!("cargo:rerun-if-env-changed=RBUN_BUN_LIB_DIR");
    println!("cargo:rerun-if-env-changed=DOCS_RS");
    // docs.rs only type-checks, and it does that on Linux and without a network.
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

    let lib_dir = match env::var_os("RBUN_BUN_LIB_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => configured(PathBuf::from(dir)),
        None => built(build).unwrap_or_else(|| {
            if target_os == "ios" {
                panic!(
                    "rbun has no prebuilt {LIBRARY} for iOS. Build it in a checkout of rbun, which takes a while:\n\n\
                     \x20 bun install && bun run _vendor generate && bun run _build-bun --ios\n\n\
                     and set RBUN_BUN_LIB_DIR to the directory that it is in.\n"
                );
            }
            if !cfg!(feature = "download") {
                panic!(
                    "rbun needs {LIBRARY}, and its `download` feature is off.\n\
                     Set RBUN_BUN_LIB_DIR to the directory that the library is in, or turn the feature on.\n\
                     The prebuilt library for this version is in this release:\n\n\
                     \x20 https://github.com/KeyChord/rbun/releases/tag/{RELEASE}\n"
                );
            }
            prebuilt()
        }),
    };

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=dylib=bun_embed");
    println!("cargo:lib_dir={}", lib_dir.display());
    // For this package's own tests and examples. It does not reach other packages.
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib_dir.display());
}

/// Whether the library is in `dir`. The build script runs again when that changes.
fn has_library(dir: &Path) -> bool {
    let library = dir.join(LIBRARY);
    println!("cargo:rerun-if-changed={}", library.display());
    library.is_file()
}

/// Somebody chose this directory, so another library is no substitute for one that is missing there.
fn configured(dir: PathBuf) -> PathBuf {
    if !has_library(&dir) {
        panic!(
            "RBUN_BUN_LIB_DIR is {}, but there is no {LIBRARY} in it.\n\
             Unset it, and rbun downloads the prebuilt library itself.\n",
            dir.display()
        );
    }
    dir.canonicalize().unwrap()
}

/// The library that was built in this checkout. The published crate is not in one.
fn built(build: &str) -> Option<PathBuf> {
    let bun = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../../packages/com/github/oven-sh/bun");
    // Cargo runs a build script every time if a file it names is missing. That is only worth
    // it where the file can appear.
    if !bun.is_dir() {
        return None;
    }
    let dir = bun.join("dist/build").join(build);
    has_library(&dir).then(|| dir.canonicalize().unwrap())
}

/// Downloads the library of [`RELEASE`], unless an earlier run of this script did.
fn prebuilt() -> PathBuf {
    let dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let expected = checksum(&arch).unwrap_or_else(|| panic!("rbun has no prebuilt {LIBRARY} for {arch}."));
    let library = dir.join(LIBRARY);

    if !has_library(&dir) || sha256(&library) != expected {
        let url = format!("https://github.com/KeyChord/rbun/releases/download/{RELEASE}/libbun_embed-{arch}-apple-darwin.dylib");
        let partial = dir.join("libbun_embed.partial");
        download(&url, &partial);
        let actual = sha256(&partial);
        assert!(
            actual == expected,
            "{url} is not the library that this version of rbun was published with:\n\
             its SHA-256 is {actual}, not {expected}.\n"
        );
        // Cargo runs the script again when the library is newer than the script's last start.
        File::options()
            .write(true)
            .open(&partial)
            .and_then(|file| file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(86_400)))
            .unwrap();
        fs::rename(&partial, &library).unwrap();
    }
    dir
}

/// Tries three times. Not with curl's `--retry`: with it, the curl of macOS exits with 0 when it can't connect.
fn download(url: &str, to: &Path) {
    let mut problem = String::new();
    for attempt in 0..3 {
        thread::sleep(Duration::from_secs(attempt * 2));
        let result = run(Command::new("curl")
            .args(["--fail", "--location", "--silent", "--show-error", "--proto", "=https"])
            .args(["--connect-timeout", "30", "--speed-limit", "1000", "--speed-time", "60"])
            .arg("--output")
            .arg(to)
            .arg(url));
        match result {
            Ok(_) => return,
            Err(error) => problem = error,
        }
    }
    panic!(
        "rbun could not download {LIBRARY}, which it links.\n{problem}\n\n\
         To build without a network, download this file yourself, name it {LIBRARY},\n\
         and set RBUN_BUN_LIB_DIR to the directory that it is in:\n\n\
         \x20 {url}\n"
    );
}

fn sha256(file: &Path) -> String {
    let output = run(Command::new("shasum").args(["-a", "256"]).arg(file)).unwrap_or_else(|problem| panic!("{problem}"));
    // A backslash comes first if the path has one in it.
    output.trim_start_matches('\\').chars().take(64).collect()
}

/// What the command prints, or what went wrong.
fn run(command: &mut Command) -> Result<String, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    match command.output() {
        Ok(output) if output.status.success() => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        Ok(output) => Err(format!("{program} failed ({}): {}", output.status, String::from_utf8_lossy(&output.stderr).trim())),
        Err(error) => Err(format!("{program} did not start: {error}")),
    }
}
