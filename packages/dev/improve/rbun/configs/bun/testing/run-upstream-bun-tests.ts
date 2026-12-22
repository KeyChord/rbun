/**
 * Initialize, classify, and differentially run Bun's upstream runtime tests
 * directly from rbun's pinned Bun source submodule.
 *
 * `RBUN_UPSTREAM_BUN_DIR` may point at another full/sparse checkout of the
 * same commit.
 */

import { existsSync } from "node:fs";
import { join, resolve } from "node:path";

const SCRIPT = "_run-upstream-bun-tests";
const repo = resolve(import.meta.dirname, "../../../../../../..");
const source = join(repo, "packages/com/github/oven-sh/bun/src");
const config = await Bun.file(join(repo, "compat/upstream-suites.json")).json();
const checkout = resolve(process.env.RBUN_UPSTREAM_BUN_DIR ?? source);
const testRoot = join(checkout, "test");
// The release that the submodule is pinned to; `runSuite` checks that it is.
const reference = resolve(process.env.RBUN_REFERENCE_BUN ?? process.execPath);
const candidate = resolve(process.env.RBUN_TEST_HOST ?? join(repo, "target/debug/rbun-test-host"));

type Classification = "in-process" | "runtime-subprocess" | "cli" | "mixed";
type Observation = {
  status: number;
  stdout: string;
  stderr: string;
  timedOut: boolean;
};
type Summary = {
  pass: number;
  fail: number;
  skip: number;
  todo: number;
  expectations: number;
  files: number;
  unhandledErrors: number;
};

function runCommand(command: string[], cwd = repo, quiet = false): string {
  const result = Bun.spawnSync(command, { cwd, stdout: "pipe", stderr: "pipe" });
  const stdout = result.stdout.toString();
  const stderr = result.stderr.toString();
  if (!quiet) {
    process.stdout.write(stdout);
    process.stderr.write(stderr);
  }
  if (result.exitCode !== 0) {
    throw new Error(`${command.join(" ")} exited ${result.exitCode}`);
  }
  return stdout;
}

function ensureSourceSubmodule(): void {
  if (!existsSync(join(source, ".git"))) {
    runCommand(["git", "submodule", "update", "--init", "--depth=1", "--", "packages/com/github/oven-sh/bun/src"]);
  }
  if (!existsSync(join(source, ".git"))) {
    throw new Error(`Bun source submodule is not initialized: ${source}`);
  }
}

function checkoutRevision(directory: string): string {
  return runCommand(["git", "-C", directory, "rev-parse", "HEAD"], repo, true).trim();
}

function pinnedRevision(): string {
  ensureSourceSubmodule();
  return checkoutRevision(source);
}

function requireCheckout(): string {
  const revision = pinnedRevision();
  if (!existsSync(testRoot)) {
    throw new Error(`upstream tests are missing; run: bun ${SCRIPT} sync`);
  }
  const actual = checkoutRevision(checkout);
  if (actual !== revision) {
    throw new Error(`upstream checkout is ${actual}, expected ${revision}; run sync`);
  }
  return revision;
}

function isTestFile(path: string): boolean {
  return /(?:\.test|\.spec)\.(?:[cm]?[jt]sx?)$/.test(path);
}

function discoverFiles(): string[] {
  const files: string[] = [];
  for (const root of config.sourceRoots as string[]) {
    const glob = new Bun.Glob("**/*");
    for (const path of glob.scanSync({ cwd: join(testRoot, root), onlyFiles: true })) {
      const absolute = join(testRoot, root, path);
      if (isTestFile(absolute)) files.push(`${root}/${path}`);
    }
  }
  return files.sort();
}

async function classify(file: string): Promise<Classification> {
  const sourceText = await Bun.file(join(testRoot, file)).text();
  const callsBunExe = /\bbunExe\s*\(/.test(sourceText) || /\bbunRun\s*\(/.test(sourceText);
  if (!callsBunExe) return "in-process";

  const commands = (config.cliSubcommands as string[]).map(escapeRegex).join("|");
  const invokesCli = new RegExp(
    `bunExe\\s*\\(\\s*\\)\\s*,\\s*["'](?:${commands})["']|bunRun\\s*\\(`,
  ).test(sourceText);
  const invokesRuntime = /bunExe\s*\(\s*\)\s*,\s*["'](?:-e|--eval|--smol|--preload|[^"']+\.[cm]?[jt]sx?)["']/.test(
    sourceText,
  );
  if (invokesCli && invokesRuntime) return "mixed";
  if (invokesCli) return "cli";
  return "runtime-subprocess";
}

function escapeRegex(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

async function selectSuite(name: string): Promise<string[]> {
  const suite = config.suites[name];
  if (!suite) throw new Error(`unknown suite ${JSON.stringify(name)}`);
  if (suite.files) return [...suite.files];
  const selected: string[] = [];
  for (const file of discoverFiles()) {
    if ((await classify(file)) === suite.classification) selected.push(file);
  }
  return selected;
}

async function observe(command: string[], timeoutMs: number): Promise<Observation> {
  const proc = Bun.spawn(command, {
    cwd: testRoot,
    env: { ...process.env, NO_COLOR: "1", FORCE_COLOR: "0", RBUN_TEST_RESULT_JSON: "1" },
    stdout: "pipe",
    stderr: "pipe",
  });
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    proc.kill("SIGKILL");
  }, timeoutMs);
  const [status, stdout, stderr] = await Promise.all([
    proc.exited,
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
  ]);
  clearTimeout(timer);
  return { status, stdout, stderr, timedOut };
}

function lastNumber(text: string, pattern: RegExp, fallback = 0): number {
  let value = fallback;
  for (const match of text.matchAll(pattern)) value = Number(match[1]);
  return value;
}

function referenceSummary(observation: Observation): Summary | null {
  const text = observation.stdout + "\n" + observation.stderr;
  if (!/Ran \d+ tests? across \d+ files?/.test(text)) return null;
  return {
    pass: lastNumber(text, /^\s*(\d+) pass\s*$/gm),
    fail: lastNumber(text, /^\s*(\d+) fail\s*$/gm),
    skip: lastNumber(text, /^\s*(\d+) skip\s*$/gm),
    todo: lastNumber(text, /^\s*(\d+) todo\s*$/gm),
    expectations: lastNumber(text, /(\d+) expect\(\) calls/g),
    files: lastNumber(text, /Ran \d+ tests? across (\d+) files?/g, 1),
    unhandledErrors: 0,
  };
}

function candidateSummary(observation: Observation): Summary | null {
  const marker = [...observation.stderr.matchAll(/^RBUN_TEST_RESULT (.+)$/gm)].at(-1);
  return marker ? JSON.parse(marker[1]) : null;
}

function sameSummary(a: Summary, b: Summary): boolean {
  return (Object.keys(a) as (keyof Summary)[]).every(key => a[key] === b[key]);
}

/**
 * What is wrong with the run of a file of which some tests need Bun's own CLI, or
 * the `bunfig.toml` that only the CLI reads (`needsBunCli` in the
 * configuration): those have to fail, and no others.
 */
function cliDeviation(names: string[], observation: Observation, expected: Summary, actual: Summary): string | null {
  const failed = [...observation.stderr.matchAll(/^\(fail\) (.+?)(?: \[[\d.]+m?s\])?$/gm)].map(match => match[1]);
  const matches = (test: string, name: string) => test === name || (name.endsWith("*") && test.startsWith(name.slice(0, -1)));
  const unexpected = failed.filter(test => !names.some(name => matches(test, name)));
  if (unexpected.length) return `failed, but needs no CLI: ${unexpected.join("; ")}`;
  const stale = names.filter(name => !failed.some(test => matches(test, name)));
  if (stale.length) return `listed in needsBunCli, but did not fail: ${stale.join("; ")}`;
  if (failed.length !== actual.fail) return `${actual.fail} tests failed, but ${failed.length} were reported`;
  const rest: (keyof Summary)[] = ["skip", "todo", "files", "unhandledErrors"];
  const same = expected.pass === actual.pass + actual.fail && rest.every(key => expected[key] === actual[key]);
  return same ? null : "the other tests are not the same ones";
}

export function suiteDescriptions(): Record<string, string> {
  const suites = config.suites as Record<string, { description: string }>;
  return Object.fromEntries(Object.entries(suites).map(([name, suite]) => [name, suite.description]));
}

export function syncCheckout(): void {
  const revision = pinnedRevision();
  if (checkout === source) {
    console.log(`Bun source submodule is initialized at ${revision}`);
    return;
  }
  if (!existsSync(join(checkout, ".git"))) {
    runCommand(["git", "init", checkout]);
    runCommand(["git", "-C", checkout, "remote", "add", "origin", "https://github.com/oven-sh/bun.git"]);
    runCommand(["git", "-C", checkout, "sparse-checkout", "init", "--cone"]);
    runCommand(["git", "-C", checkout, "sparse-checkout", "set", "test"]);
  }
  runCommand(["git", "-C", checkout, "fetch", "--depth=1", "origin", revision]);
  runCommand(["git", "-C", checkout, "checkout", "--detach", "FETCH_HEAD"]);
  const actual = checkoutRevision(checkout);
  if (actual !== revision) throw new Error(`upstream checkout is ${actual}, expected ${revision}`);
}

export async function printClassifications(): Promise<void> {
  const revision = requireCheckout();
  const files = discoverFiles();
  const counts = new Map<Classification, number>();
  for (const file of files) {
    const kind = await classify(file);
    counts.set(kind, (counts.get(kind) ?? 0) + 1);
  }
  console.log(`revision ${revision}`);
  console.log(`test files ${files.length}`);
  for (const kind of ["in-process", "runtime-subprocess", "mixed", "cli"] as const) {
    console.log(`${kind.padEnd(20)} ${counts.get(kind) ?? 0}`);
  }
}

export async function runSuite(name: string, filter?: string): Promise<void> {
  const revision = requireCheckout();
  if (!existsSync(reference)) throw new Error(`reference Bun missing: ${reference}`);
  runCommand(["cargo", "build", "--bin", "rbun-test-host"]);
  const revisionOutput = runCommand([reference, "--revision"], repo, true);
  if (!revisionOutput.includes(revision.slice(0, 9))) {
    throw new Error(
      `${reference} is Bun ${revisionOutput.trim()}, not the release of the pinned commit ${revision}: ` +
        "install that, or set RBUN_REFERENCE_BUN to it",
    );
  }

  let files = await selectSuite(name);
  if (filter) files = files.filter(file => file.includes(filter));
  if (files.length === 0) throw new Error(`suite ${name} selected no files`);
  console.log(`suite ${name}: ${files.length} file(s), revision ${revision.slice(0, 9)}`);

  const timeoutMs = Number(process.env.RBUN_UPSTREAM_TIMEOUT_MS ?? 120_000);
  const failures: string[] = [];
  for (const file of files) {
    const referenceObservation = await observe([reference, "test", file], timeoutMs);
    const candidateObservation = await observe([candidate, "--rbun-test-file", file], timeoutMs);
    const expected = referenceSummary(referenceObservation);
    const actual = candidateSummary(candidateObservation);
    const needsCli = (config.needsBunCli as Record<string, string[]>)[file] ?? [];
    let deviation: string | null = null;
    if (
      !referenceObservation.timedOut &&
      !candidateObservation.timedOut &&
      referenceObservation.status === 0 &&
      expected !== null &&
      actual !== null
    ) {
      if (needsCli.length) {
        deviation = cliDeviation(needsCli, candidateObservation, expected, actual);
      } else if (candidateObservation.status !== 0 || !sameSummary(expected, actual)) {
        deviation = "the results differ";
      }
      if (deviation === null) {
        const without = needsCli.length ? `, without ${actual.fail} that need the Bun CLI` : "";
        console.log(`PASS ${file} (${actual.pass} tests, ${actual.expectations} expects${without})`);
        continue;
      }
    }
    failures.push(
      [
        deviation ? `${file}: ${deviation}` : file,
        `reference: status=${referenceObservation.status} timeout=${referenceObservation.timedOut} summary=${JSON.stringify(expected)}`,
        `candidate: status=${candidateObservation.status} timeout=${candidateObservation.timedOut} summary=${JSON.stringify(actual)}`,
        // A failure of the reference says nothing about rbun, but its output says why.
        ...(referenceObservation.status === 0 ? [] : [`reference stderr:\n${referenceObservation.stderr.slice(-4000)}`]),
        `candidate stderr:\n${candidateObservation.stderr.slice(-4000)}`,
      ].join("\n"),
    );
  }
  if (failures.length) {
    throw new Error(`${failures.length} upstream compatibility failure(s)\n\n${failures.join("\n\n")}`);
  }
}
