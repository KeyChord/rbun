#!/usr/bin/env bun
import { testCi } from "./test-ci.ts";

await testCi({
  repository: "KeyChord/rbun",
  workflow: "test-ci.yaml",
  defaultBranch: "trunk",
  command: "bun packages/dev/improve/rbun/configs/bun/testing/_test-ci.ts",
  suites: {
    rust: {
      runner: "macos-15",
      minutes: 8,
      description: "cargo test --workspace, with the published library",
    },
    patches: {
      runner: "ubuntu-latest",
      minutes: 4,
      description: "the fixtures of the codemod that patches Bun",
      whole: true,
    },
  },
  suiteOf: (test) => (/\.rs$|::/.test(test) ? "rust" : undefined),
});
