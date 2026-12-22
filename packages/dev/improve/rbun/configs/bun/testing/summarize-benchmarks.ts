/** Times of one iteration in nanoseconds, by engine: `rquickjs`, or a version of rbun. */
type Samples = Map<string, number[]>;

const CURRENT = "current";
const RQUICKJS = "rquickjs";

/** The median and the 95th percentile of each benchmark, over the samples of all rounds. */
export async function summarizeBenchmarks(directory: string): Promise<string> {
  const benchmarks = new Map<string, Samples>();
  for (const path of new Bun.Glob("*/**/new/sample.json").scanSync(directory)) {
    const version = path.split("/")[0]!.replace(/-\d+$/, "");
    const { group_id, function_id, value_str } = await Bun.file(
      `${directory}/${path.replace(/sample\.json$/, "benchmark.json")}`,
    ).json();
    const { iters, times }: { iters: number[]; times: number[] } = await Bun.file(`${directory}/${path}`).json();
    const name = value_str ? `${group_id}/${value_str}` : group_id;
    const engine = function_id === RQUICKJS ? RQUICKJS : version;
    const samples = getOrInsert(benchmarks, name, () => new Map());
    getOrInsert(samples, engine, () => []).push(...times.map((time, i) => time / iters[i]!));
  }
  if (benchmarks.size === 0) throw new Error(`no results of criterion in ${directory}`);

  const engines = new Set([...benchmarks.values()].flatMap((samples) => [...samples.keys()]));
  const others = [...engines].filter((engine) => engine !== CURRENT).sort((a, b) => a.localeCompare(b));
  const rows = [...benchmarks].sort(([a], [b]) => a.localeCompare(b)).map(([name, samples]) => [
    `\`${name}\``,
    ...[...others, CURRENT].map((engine) => describe(samples.get(engine))),
    ...others.map((other) => ratio(samples.get(CURRENT), samples.get(other))),
  ]);
  const header = [
    "Benchmark",
    ...[...others, CURRENT].map((engine) => `${engine} (median / p95)`),
    ...others.map((other) => `${CURRENT} / ${other}`),
  ];
  return [header, header.map((_, i) => (i === 0 ? "---" : "---:")), ...rows].map((cells) => `| ${cells.join(" | ")} |`).join("\n");
}

function getOrInsert<K, V>(map: Map<K, V>, key: K, create: () => V): V {
  const existing = map.get(key);
  if (existing !== undefined) return existing;
  const value = create();
  map.set(key, value);
  return value;
}

function quantile(values: number[], fraction: number): number {
  const sorted = values.toSorted((a, b) => a - b);
  const position = (sorted.length - 1) * fraction;
  const low = sorted[Math.floor(position)]!;
  return low + (sorted[Math.ceil(position)]! - low) * (position % 1);
}

function describe(times: number[] | undefined): string {
  return times ? `${duration(quantile(times, 0.5))} / ${duration(quantile(times, 0.95))}` : "—";
}

function ratio(times: number[] | undefined, others: number[] | undefined): string {
  return times && others ? `${(quantile(times, 0.5) / quantile(others, 0.5)).toFixed(2)}×` : "—";
}

function duration(nanoseconds: number): string {
  const [value, unit] = nanoseconds < 1e3 ? [nanoseconds, "ns"] : nanoseconds < 1e6 ? [nanoseconds / 1e3, "µs"] : [nanoseconds / 1e6, "ms"];
  return `${value < 100 ? value.toPrecision(3) : value.toFixed(0)} ${unit}`;
}
