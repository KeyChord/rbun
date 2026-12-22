/**
 * Build the vendored Bun and link libbun_embed.dylib.
 *
 * Requirements (macOS): brew install llvm@23 automake ccache cmake coreutils
 * gnu-sed go icu4c libiconv libtool pkg-config ruby xz, rustup (the pinned
 * nightly in packages/com/github/oven-sh/bun/dist/rust-toolchain.toml is
 * installed on demand), and a release `bun` on PATH. Without `xz` the build
 * fails to download the macOS SDK.
 */

import path from "node:path";

const ROOT = path.resolve(import.meta.dirname, "../../../../../../..");
const BUN_DIR = path.join(ROOT, "packages/com/github/oven-sh/bun");
const SOURCE_DIR = path.join(BUN_DIR, "src");
const DIST_DIR = path.join(BUN_DIR, "dist");
const VENDOR_BIN = path.join(BUN_DIR, "_vendor.ts");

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
 * `buildArgs` go to Bun's `scripts/build.ts` (`-j4`, `--osx-deployment-target=13.0`),
 * except `--symbols`, which keeps the dylib's local symbols for a profiler or debugger.
 */
export async function buildBun(buildArgs: string[] = []): Promise<void> {
  const env = buildEnv();

  run(VENDOR_BIN, ["generate"]);

  // Quick when nothing is missing.
  run("bun", ["install", "--frozen-lockfile"], { cwd: DIST_DIR, env });

  // What CI publishes is compiled as Bun ships it, one codegen unit per crate.
  // Elsewhere, 16 build much faster and leave more for the next link to reuse.
  const setsUnits = buildArgs.some((arg) => arg.startsWith("--rust-codegen-units"));
  const units = process.env.CI || setsUnits ? [] : ["--rust-codegen-units=16"];
  run("bun", ["scripts/embed-dylib.ts", ...units, ...buildArgs], { cwd: DIST_DIR, env });

  console.log(`built ${path.join(DIST_DIR, "build/release/libbun_embed.dylib")}`);
}
