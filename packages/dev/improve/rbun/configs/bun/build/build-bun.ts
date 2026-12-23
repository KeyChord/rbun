/**
 * Build the vendored Bun and link libbun_embed.dylib.
 *
 * Requirements (macOS): brew install llvm@23 automake ccache cmake coreutils
 * gnu-sed go icu4c libiconv libtool pkg-config ruby xz, rustup (the pinned
 * nightly in packages/com/github/oven-sh/bun/dist/rust-toolchain.toml is
 * installed on demand), and a release `bun` on PATH. Without `xz` the build
 * fails to download the macOS SDK.
 */

import fs from "node:fs";
import path from "node:path";

const ROOT = path.resolve(import.meta.dirname, "../../../../../../..");
const BUN_DIR = path.join(ROOT, "packages/com/github/oven-sh/bun");
const SOURCE_DIR = path.join(BUN_DIR, "src");
const DIST_DIR = path.join(BUN_DIR, "dist");
const VENDOR_BIN = path.join(BUN_DIR, "_vendor.ts");
const WEBKIT_DIR = path.join(DIST_DIR, "vendor/WebKit");
const WEBKIT_PATCH = path.join(ROOT, "packages/dev/improve/rbun/configs/patching/ios/webkit.patch");

function fail(message: string): never {
  console.error(`error: ${message}`);
  process.exit(1);
}

function run(
  cmd: string,
  args: string[],
  options: { cwd?: string; env?: Record<string, string | undefined>; quiet?: boolean } = {},
): void {
  if (!options.quiet) {
    console.log(`$ ${cmd} ${args.join(" ")}`);
  }
  const result = Bun.spawnSync([cmd, ...args], {
    cwd: options.cwd ?? ROOT,
    env: { ...process.env, ...options.env },
    stderr: "inherit",
    stdout: "inherit",
  });
  if (result.exitCode !== 0) {
    fail(`${cmd} ${args.join(" ")} exited with ${result.exitCode}`);
  }
}

function gitSha(): string {
  const result = Bun.spawnSync(["git", "-C", SOURCE_DIR, "rev-parse", "HEAD"], {
    stderr: "inherit",
    stdout: "pipe",
  });
  if (result.exitCode !== 0) {
    fail(`git rev-parse HEAD in ${SOURCE_DIR} exited with ${result.exitCode}`);
  }
  return result.stdout.toString().trim();
}

function buildEnv(): Record<string, string | undefined> {
  const env: Record<string, string | undefined> = {};
  // Bun bakes the enclosing repo's HEAD into the binary; report the source
  // submodule commit rather than rbun's outer repository commit.
  const sha = process.env.GIT_SHA ?? gitSha();
  env.GIT_SHA = sha;
  // Upstream prefers these CI variables over GIT_SHA. Scope the overrides to
  // Bun's build processes so GitHub still publishes against rbun's commit.
  env.GITHUB_SHA = sha;
  env.BUILDKITE_COMMIT = sha;
  return env;
}

/**
 * The parts of WebKit that make up JavaScriptCore, at the commit that Bun is pinned to
 * and with `webkit.patch`. Only an iOS build needs them: no WebKit is published without
 * its JIT, or for iOS. Its own build runs a few Python scripts.
 */
function prepareWebKit(): void {
  const pins = fs.readFileSync(path.join(DIST_DIR, "scripts/build/deps/webkit.ts"), "utf8");
  const commit = /WEBKIT_VERSION = "autobuild-([0-9a-f]{40})"/.exec(pins)?.[1];
  if (commit === undefined) {
    fail("Bun names its WebKit in another way now: see scripts/build/deps/webkit.ts");
  }
  const git = (...args: string[]) => run("git", ["-C", WEBKIT_DIR, ...args]);
  // Outside the sources that the patch and the commit determine.
  const stamp = path.join(WEBKIT_DIR, ".git/rbun-stamp");
  const wanted = `${commit} ${Bun.hash(fs.readFileSync(WEBKIT_PATCH)).toString(16)}`;
  if (fs.existsSync(stamp) && fs.readFileSync(stamp, "utf8") === wanted) {
    return;
  }
  if (!fs.existsSync(path.join(WEBKIT_DIR, ".git"))) {
    fs.mkdirSync(WEBKIT_DIR, { recursive: true });
    git("init", "--quiet");
    git("remote", "add", "origin", "https://github.com/oven-sh/WebKit");
    const parts = ["/*.*", "/Source/CMakeLists.txt", "/Source/cmake", "/Source/WTF", "/Source/bmalloc"];
    git("sparse-checkout", "set", "--no-cone", ...parts, "/Source/JavaScriptCore", "/Tools/*.cmake");
  }
  git("fetch", "--quiet", "--depth=1", "--filter=blob:none", "origin", commit);
  git("-c", "advice.detachedHead=false", "checkout", "--quiet", "--force", commit);
  git("apply", WEBKIT_PATCH);
  fs.writeFileSync(stamp, wanted);
}

/**
 * `buildArgs` go to Bun's `scripts/build.ts` (`-j4`, `--osx-deployment-target=13.0`),
 * except `--symbols`, which keeps the dylib's local symbols for a profiler or debugger,
 * and `--ios`, which builds for the iPhone and iPad, into `dist/build/ios`.
 */
export async function buildBun(buildArgs: string[] = []): Promise<void> {
  const env = buildEnv();

  run(VENDOR_BIN, ["generate"]);

  const ios = buildArgs.includes("--ios");
  if (ios) {
    prepareWebKit();
  }

  // Quick when nothing is missing.
  run("bun", ["install", "--frozen-lockfile"], { cwd: DIST_DIR, env });

  // What CI publishes is compiled as Bun ships it, one codegen unit per crate.
  // Elsewhere, 16 build much faster and leave more for the next link to reuse.
  const setsUnits = buildArgs.some((arg) => arg.startsWith("--rust-codegen-units"));
  const units = process.env.CI || setsUnits ? [] : ["--rust-codegen-units=16"];
  run("bun", ["scripts/embed-dylib.ts", ...units, ...buildArgs], { cwd: DIST_DIR, env });

  console.log(`built ${path.join(DIST_DIR, "build", ios ? "ios" : "release", "libbun_embed.dylib")}`);
}
