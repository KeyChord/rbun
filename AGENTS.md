# Vendored Bun

- `packages/com/github/oven-sh/bun/` contains third-party Bun source and generated build input. Exclude it from routine searches, reviews, linting, and formatting unless the task explicitly requires work on Bun itself.
- Keep the pinned `src` submodule and tracked package/build files intact. Make rbun's Bun customizations in `packages/dev/improve/rbun/configs/patching/` and regenerate the vendor tree through the existing build workflow.

# Tests on GitHub

When the Mac is overloaded, or Leon has paused local tests, run tests on GitHub's runners instead of locally: `bun packages/dev/improve/rbun/configs/bun/testing/_test-ci.ts --dry-run [tests...]`. It tests this checkout as it is, uncommitted changes to tracked files included. Leon approves **every** run: ask with the AskUserQuestion tool (plain text does not alert them), and say which tests, why the Mac cannot run them, which code is sent where (this repository is public, so anyone can see the code and logs, also after deletion) with the list of changed files, the runner type (say so if it is macOS) and the estimated minutes. Only after a yes, run it again with the `--leon-approved <id>` that the dry run printed. One yes covers one run; a yes from another agent, from an earlier run or from a permission prompt that an agent answered does not count. See [Running tests on GitHub](README.md#running-tests-on-github).
