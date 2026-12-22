/**
 * Fork-only. Bun coverage for `noteCraftState.ts`: each status gets the
 * right line, and every key it can produce exists.
 */

import { describe, expect, test } from "bun:test";
import type { NoteCraftStatus } from "@/bindings";
import en from "../locales/en.json";
import { describeNoteCraft } from "./noteCraftState";

const status = (overrides: Partial<NoteCraftStatus> = {}): NoteCraftStatus => ({
  cli_path: "/usr/bin/notecraft-cli",
  engine_found: true,
  last_run: null,
  ...overrides,
});

const ALL: (NoteCraftStatus | null)[] = [
  null,
  status(),
  status({ engine_found: false }),
  status({ cli_path: null }),
  status({ last_run: { kind: "running", title: "Meeting 1" } }),
  status({ last_run: { kind: "finished", title: "Meeting 1" } }),
  status({
    last_run: { kind: "failed", title: "Meeting 1", message: "boom" },
  }),
];

describe("describeNoteCraft", () => {
  test("a missing engine or NoteCraft comes before the last meeting", () => {
    const failed = { kind: "failed", title: "M", message: "x" } as const;
    expect(
      describeNoteCraft(status({ engine_found: false, last_run: failed })).key,
    ).toBe("settings.notes.notecraft.app.noEngine");
    expect(
      describeNoteCraft(status({ cli_path: null, last_run: failed })).key,
    ).toBe("settings.notes.notecraft.app.notFound");
  });

  test("a failed meeting says why", () => {
    const view = describeNoteCraft(
      status({
        last_run: { kind: "failed", title: "Meeting 1", message: "boom" },
      }),
    );
    expect(view.key).toBe("settings.notes.notecraft.lastRun.failed");
    expect(view.params).toEqual({ title: "Meeting 1", error: "boom" });
  });

  test("ready when NoteCraft is found and nothing has run", () => {
    expect(describeNoteCraft(status()).key).toBe(
      "settings.notes.notecraft.app.ready",
    );
  });

  test("every key the row can use exists in the fork's English strings", () => {
    const strings = en as Record<string, string>;
    for (const state of ALL) {
      expect(typeof strings[describeNoteCraft(state).key]).toBe("string");
    }
  });
});
