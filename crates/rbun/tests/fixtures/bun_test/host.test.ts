import { expect, test } from "bun:test";

/** A Rust future that another thread wakes; see `tests/lifecycle.rs`. */
declare const later: (text: string) => Promise<string>;

test("waits for a Rust future", async () => {
  expect(await later("first")).toBe("first");
});

test("waits for several", async () => {
  expect(await Promise.all([later("a"), later("b")])).toEqual(["a", "b"]);
});
