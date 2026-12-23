# Bun patch configuration

> [!NOTE]
> This document is largely AI-written, so parts of it may not be fully accurate. It will be replaced with a hand-written version when I get the time.

rbun's changes to Bun live here as a
[JSSG](https://docs.codemod.com/jssg) codemod plus verbatim added files. The
upstream source itself is the Git submodule at
`packages/com/github/oven-sh/bun/src`; generated, patched build input goes to the
ignored `packages/com/github/oven-sh/bun/dist` directory.

```text
packages/com/github/oven-sh/bun/
  src/                    pristine, pinned oven-sh/bun submodule
  dist/                   GENERATED source plus rbun patches and local builds
  _vendor.ts              generation, verification, diff, and update commands (`_vendor` bin)

packages/dev/improve/rbun/configs/patching/
  jssg-node-patch.ts      shared exact-edit helper
  bun.gen.patch           GENERATED review diff: src versus patched dist
  ios/                    patches that let Bun and its WebKit build for iOS
  codemods/bun/
    patch.json            upstream, dist target, edited bundles, added files
    codemod.ts            JSSG transformation
    files/<path>          files copied verbatim into dist/<path>
    @fixtures/<case>/     Rust codemod input/expected fixtures
    @fixtures-cpp/<case>/ C++ codemod input/expected fixtures
```

## Commands

Run these from the rbun repository root after `bun install` (which links the
`_vendor` bin into `node_modules/.bin`). They require `bun`, `git`, and `rsync`.

| Command | Effect |
| --- | --- |
| `git submodule update --init --recursive` | Initialize the pinned pristine Bun checkout. `_vendor` also initializes its direct submodule automatically. |
| `bun run _vendor generate` | Synchronize `src/` into `dist/`, preserve excluded local build state, apply every patch, and rewrite `bun.gen.patch`. |
| `bun run _vendor check` | Generate an independent scratch distribution and verify both `dist/` and `bun.gen.patch` byte-for-byte. |
| `bun run _vendor diff` | Rewrite only the review patch from the current `src/` and `dist/`. |
| `bun run _vendor update <ref>` | Fetch and detach the source submodule at `<ref>`, then generate `dist/` and `bun.gen.patch`. Commit the resulting outer-repository gitlink change. |
| `bun run _vendor test` | Run the codemod fixture suite. |

`generate` omits upstream `bench/` and `test/` from `dist/` because the pristine
submodule already carries them, except for `test/aot/native/`, which Bun's build
reads. It preserves `build/`, `vendor/`, `.cache/` and every `node_modules/` in
`dist/` so regeneration does not discard expensive local build state. The generated source itself is ignored by Git; only the
submodule pin, patch configuration, and review diff are committed.

After generating, run `bun run _build-bun` and `cargo test`.

## Upstream drift

Every replacement is anchored on exact upstream source inside a structurally
selected node and carries an `[rbun patch]` marker for idempotency. When Bun
changes an anchor, the codemod throws `JSSG patch anchor drifted` instead of
silently emitting an incomplete distribution. It also fails if a file that
`patch.json` lists comes out unpatched. Update `codemods/bun/codemod.ts`
and its fixtures, run `bun run _vendor test`, then regenerate.

The `files/` tree contains the `bun_embed_*` C ABI implementation and the
`libbun_embed` link script. Edit those canonical copies here; never edit
generated `dist/` directly.

CI rebuilds and replaces the published library when `bun.gen.patch` changes, so
commit it along with the change that made it.
