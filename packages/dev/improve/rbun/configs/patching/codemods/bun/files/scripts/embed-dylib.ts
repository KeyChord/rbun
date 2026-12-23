/**
 * Build `libbun_embed.dylib`: Bun as a shared library, for rbun.
 *
 *   bun scripts/embed-dylib.ts [--symbols] [any flag of scripts/build.ts]
 *
 * It asks Bun's build for the link step of the release executable, builds the
 * inputs of that step, and links them as a dylib. The executable itself, which
 * would cost a second link-time optimization, is never made.
 *
 * What differs from the link of the executable:
 *
 *   - `-dynamiclib` with an `@rpath` install name, and none of the flags that
 *     only make sense for an executable.
 *   - `libbun_runtime` is loaded whole, because nothing in Bun refers to the
 *     `bun_embed_*` functions.
 *   - The exports are `bun_embed_*`, JavaScriptCore's C API, and the N-API and
 *     V8 symbols that native addons bind to. `operator new` and `delete` stay
 *     private: a library must not replace the allocator of its host.
 *   - `_mh_execute_header`, by which Bun finds the image that it is in, is the
 *     header of the library.
 *   - Local symbols are left out, a fifth of the file, unless `--symbols` is
 *     given to profile or debug Bun itself.
 */

import { dirname, join, resolve } from "node:path";

const REPO = resolve(import.meta.dirname, "..");
/** `--ios`: for the iPhone and iPad, with JavaScriptCore from source (`BUN_WEBKIT_PATH`) and without its JIT. */
const ios = process.argv.includes("--ios");
const BUILD_DIR = join(REPO, ios ? "build/ios" : "build/release");
const EXECUTABLE = "bun-profile";
const RUST_PLAN = "rust-target/plan.json";
const OUTPUT = "libbun_embed.dylib";

const forwarded = process.argv.slice(2).filter(arg => arg !== "--symbols" && arg !== "--ios");
const keepSymbols = process.argv.includes("--symbols");
const platform = ios ? ["--profile=release-local", "--ios=on", "--lto=off", "--build-dir=build/ios"] : ["--profile=release"];
const build = [process.execPath, "scripts/build.ts", ...platform, "--canary=off", ...forwarded];

function capture(command: string[]): string {
  const result = Bun.spawnSync(command, { cwd: REPO, stdin: "ignore", stdout: "pipe", stderr: "inherit" });
  if (result.exitCode !== 0) {
    throw new Error(`${command.slice(0, 3).join(" ")} … exited with ${result.exitCode}`);
  }
  return result.stdout.toString();
}

function run(command: string[], cwd: string): void {
  const result = Bun.spawnSync(command, { cwd, stdin: "inherit", stdout: "inherit", stderr: "inherit" });
  if (result.exitCode !== 0) process.exit(result.exitCode || 1);
}

/** The words of a command that Bun's build quoted for `sh`. */
function shellWords(command: string): string[] {
  const words = command.match(/(?:'[^']*'|"(?:\\.|[^"\\])*"|\\.|[^\s'"\\])+/g) ?? [];
  return words.map(word =>
    word.replace(/'([^']*)'|"((?:\\.|[^"\\])*)"|\\(.)/g, (_, single, double, escaped) =>
      single ?? double?.replace(/\\(.)/g, "$1") ?? escaped,
    ),
  );
}

// ─── The executable's link step ───

/** The inputs of the executable's link step, as the graph has them now. */
function linkInputs(): string[] {
  const query = capture([...build, "-t", "query", EXECUTABLE]).split("\n");
  const start = query.indexOf(`${EXECUTABLE}:`);
  if (start < 0 || query[start + 1] !== "  input: link") {
    throw new Error(`${EXECUTABLE} is not made by a link step any more:\n${query.slice(0, 20).join("\n")}`);
  }
  const inputs: string[] = [];
  for (const line of query.slice(start + 2)) {
    const input = /^ {4}(?!implicit |order-only |validation )(.+)$/.exec(line)?.[1];
    if (input === undefined) break;
    inputs.push(input);
  }
  return inputs;
}

// Configure first: a run that has to do it prints its progress before the answer.
run([...build, "--configure-only"], REPO);

let inputs = linkInputs();
// Until Bun's build has planned the Rust crates, the plan stands in for them.
if (inputs.includes(RUST_PLAN)) {
  run([...build, `--target=${RUST_PLAN}`], REPO);
  run([...build, "--configure-only"], REPO);
  inputs = linkInputs();
}
const input = (pattern: RegExp) => {
  const found = inputs.find(path => pattern.test(path));
  if (found === undefined) throw new Error(`no input of the link step matches ${pattern}`);
  return found;
};
const runtimeLib = input(/\/libbun_runtime-[a-f0-9]+\.rlib$/);
// JavaScriptCore from source is linked as objects.
const jscCode = ios
  ? inputs.filter(path => /\/JavaScriptCore\//.test(path) && path.endsWith(".o")).map(path => resolve(BUILD_DIR, path))
  : [resolve(BUILD_DIR, input(/\/libJavaScriptCore\.a$/))];

const [cxx, ...linkWords] = shellWords(capture([...build, "-t", "commands", EXECUTABLE]));
const linkFlags: string[] = [];
for (let i = 0; i < linkWords.length; i++) {
  const word = linkWords[i]!;
  // The output is last. What follows it works on the executable.
  if (word === "-o") break;
  if (word.startsWith("@")) continue;
  if (word === "-exported_symbols_list") {
    i++;
    continue;
  }
  if (/^-Wl,-(?:stack_size|order_file|map|object_path_lto|exported_symbol),/.test(word)) continue;
  linkFlags.push(word);
}

// ─── Its inputs ───

// What is outside the build directory was downloaded when it was configured.
const targets = inputs.filter(path => !path.startsWith("../") && !path.startsWith("/"));
run([...build, ...targets.map(path => `--target=${path}`)], REPO);

// ─── Exports ───

// The matching LLVM tool, because the archive holds LTO bitcode.
const nm = Bun.spawnSync([join(dirname(cxx!), "llvm-nm"), "-gU", ...jscCode], {
  stdin: "ignore",
  stdout: "pipe",
  stderr: "pipe",
  maxBuffer: 1 << 28,
});
if (nm.exitCode !== 0) throw new Error(`llvm-nm failed: ${nm.stderr.toString()}`);
// Bitcode symbols have no address, so llvm-nm prints dashes.
const jscApi = [...new Set(nm.stdout.toString().match(/(?<= T )_JS[A-Z][A-Za-z0-9]*$/gm))].sort();
if (jscApi.length === 0) throw new Error("found no JavaScriptCore C API in JavaScriptCore");

const addonApi = (await Bun.file(join(REPO, "src/symbols.txt")).text())
  .split("\n")
  .map(line => line.trim())
  .filter(line => line !== "" && !line.startsWith("#") && line !== "__mh_execute_header");

// By name rather than `_bun_embed_*`, so that the link fails if one is missing.
const embedApi: string[] = [];
for (const [path, declaration] of [
  ["src/runtime/embed.rs", /^#\[unsafe\(no_mangle\)\]\n[^{]*?\bfn (bun_embed_\w+)/gm],
  ["src/jsc/bindings/RbunEmbed.cpp", /^RBUN_EXPORT .*?\b(bun_embed_\w+)\(/gm],
] as const) {
  const names = Array.from((await Bun.file(join(REPO, path)).text()).matchAll(declaration), match => `_${match[1]}`);
  if (names.length === 0) throw new Error(`found no functions to export in ${path}`);
  embedApi.push(...names);
}

const exportsFile = join(BUILD_DIR, "embed-exports.txt");
await Bun.write(exportsFile, [...embedApi, ...jscApi, ...addonApi].join("\n") + "\n");

// ─── Link ───

const inputsFile = `${OUTPUT}.rsp`;
await Bun.write(
  join(BUILD_DIR, inputsFile),
  inputs.filter(path => path !== runtimeLib).map(path => `"${path}"\n`).join(""),
);

const started = performance.now();
console.log(`[embed-dylib] linking ${OUTPUT} from ${inputs.length} inputs`);
run(
  [
    cxx!,
    `@${inputsFile}`,
    `-Wl,-force_load,${runtimeLib}`,
    ...linkFlags,
    ...(keepSymbols ? [] : ["-Wl,-x", "-Wl,-S"]),
    "-dynamiclib",
    "-Wl,-alias,__mh_dylib_header,__mh_execute_header",
    "-install_name",
    `@rpath/${OUTPUT}`,
    "-exported_symbols_list",
    exportsFile,
    // Bun itself uses little of the C API, and an archive only gives what is asked for.
    ...jscApi.map(symbol => `-Wl,-u,${symbol}`),
    "-o",
    OUTPUT,
  ],
  BUILD_DIR,
);
const size = (Bun.file(join(BUILD_DIR, OUTPUT)).size / 1e6).toFixed(1);
console.log(`[embed-dylib] ${OUTPUT}: ${size} MB in ${((performance.now() - started) / 1000).toFixed(0)}s`);
