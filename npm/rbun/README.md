# @keychord/rbun

The prebuilt `libbun_embed.dylib` for [rbun](https://github.com/KeyChord/rbun),
bundling **Bun 1.5.0** (`9749a871ac9f4fec0bc51eea60116890314e5e37`).
Requires Apple Silicon and macOS 13 or newer.

The `rbun` crate downloads this library itself. Use the package where a build should
not download anything, or where npm should pin the library:

```sh
npm install @keychord/rbun@0.6.0
export RBUN_BUN_LIB_DIR="$(node -p 'require("@keychord/rbun").libDir')"
cargo build
```

Alternatively, install the same tarball directly from the GitHub release:

```sh
npm install https://github.com/KeyChord/rbun/releases/download/bun-embed-9749a871ac9f-abi4/keychord-rbun-0.6.0.tgz
```

Add the Rust `rbun` crate separately from a checkout of the repository. See the
[linking instructions](https://github.com/KeyChord/rbun#link-it) for the rpath
your executable needs. Applications must bundle the dylib when distributing
their executable.

JavaScript consumers can resolve the library and inspect its Bun version:

```js
const { libDir, libPath, bunVersion, bunRevision } = require("@keychord/rbun");
```

The package contains the dylib, its SHA-256 checksum, and Bun's license notices.
The binary comes from the matching rbun GitHub release. npm installation
requires no build tools or installation scripts.

The repository's `publish` workflow builds and publishes the package. Its prepack step
downloads the pinned GitHub release, verifies its checksum, architecture and
minimum macOS version, and stages the package contents.
