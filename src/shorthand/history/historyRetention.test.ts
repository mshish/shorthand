import { describe, expect, test } from "bun:test";
import { needsConfirmation, parseLimit } from "./historyRetention";

describe("parseLimit", () => {
  test("reads whole numbers", () => {
    expect(parseLimit("0")).toBe(0);
    expect(parseLimit("50")).toBe(50);
    expect(parseLimit(" 007 ")).toBe(7);
  });
  test("an empty or half-typed field is not zero", () => {
    for (const draft of ["", " ", "-", "-5", "1e3", "2.5", "abc"]) {
      expect(parseLimit(draft)).toBe(null);
    }
  });
});

describe("needsConfirmation", () => {
  test("asks when entries would be deleted now", () => {
    expect(needsConfirmation({ period: "days3", limit: 5 }, 1)).toBe(true);
    expect(needsConfirmation({ period: "preserve_limit", limit: 5 }, 9)).toBe(
      true,
    );
  });
  test("applies straight away when nothing would be", () => {
    expect(needsConfirmation({ period: "never", limit: 0 }, 0)).toBe(false);
    expect(needsConfirmation({ period: "preserve_limit", limit: 50 }, 0)).toBe(
      false,
    );
  });
  test("always asks about keeping none, even with an empty history", () => {
    expect(needsConfirmation({ period: "preserve_limit", limit: 0 }, 0)).toBe(
      true,
    );
  });
});
