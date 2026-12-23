//! The Bun commit is pinned by the submodule, and written down in the places that people
//! and scripts get it from.

mod common;

use common::{bun_source_git, repo_root, test_with};

#[test]
fn the_pinned_bun_is_the_same_everywhere() {
    let root = repo_root();
    let revision = bun_source_git(&["rev-parse", "HEAD"]).trim().to_string();
    let package: serde_json::Value = serde_json::from_str(&bun_source_git(&["show", "HEAD:package.json"])).unwrap();
    let version = package["version"].as_str().unwrap().to_string();
    let crate_version = env!("CARGO_PKG_VERSION");

    let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
    // A library with another ABI has its own release, so that versions that need the
    // earlier one can still get it.
    let release = format!("bun-embed-{}-abi{}", &revision[..12], rbun::ffi::ABI_VERSION);
    for path in ["crates/rbun/build.rs", "README.md", "crates/rbun/README.md", "npm/rbun/README.md"] {
        assert!(read(path).contains(&release), "{path} does not name the release {release}");
    }
    for readme in ["README.md", "crates/rbun/README.md", "npm/rbun/README.md"] {
        let text = read(readme);
        assert!(text.contains(&format!("Bun {version}")), "{readme} is not about Bun {version}");
        assert!(text.contains(&format!("(`{revision}`)")) || text.contains(&format!("`{}`)", &revision[..12])), "{readme} does not mention {revision}");
    }
    let npm: serde_json::Value = serde_json::from_str(&read("npm/rbun/package.json")).unwrap();
    assert_eq!(npm["rbun"]["bunRevision"], revision.as_str());
    assert_eq!(npm["rbun"]["releaseTag"], release.as_str());
    assert_eq!(npm["rbun"]["bunVersion"], version.as_str());
    assert_eq!(npm["version"], crate_version);
    assert!(npm["description"].as_str().unwrap().contains(&version));

    let (running, running_revision) = test_with(|ctx| ctx.eval::<(String, String), _>("[Bun.version, Bun.revision]").unwrap());
    assert_eq!((running, running_revision), (version, revision), "libbun_embed.dylib is another version of Bun");
}
