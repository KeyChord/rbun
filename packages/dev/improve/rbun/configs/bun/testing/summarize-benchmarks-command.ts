import { defineCommand } from "citty";
import { summarizeBenchmarks } from "./summarize-benchmarks.ts";

export const summarizeBenchmarksCommand = defineCommand({
  meta: {
    name: "_summarize-benchmarks",
    description: "Print a Markdown table of what `cargo bench` measured, over several rounds and versions of rbun.",
  },
  args: {
    directory: {
      type: "positional",
      description: "Directory with one CRITERION_HOME per run, named <version>-<round>; `current` is a version",
      required: true,
    },
  },
  async run({ args }) {
    console.log(await summarizeBenchmarks(args.directory));
  },
});
