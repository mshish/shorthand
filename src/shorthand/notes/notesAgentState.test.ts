/**
 * Fork-only. Bun coverage for `notesAgentState.ts`: each note taker shows
 * the fields it needs, says what's missing, and every key it can produce
 * exists.
 */

import { describe, expect, test } from "bun:test";
import type { ListableBackend, NotesAgent, NotesModelList } from "@/bindings";
import en from "../locales/en.json";
import {
  agentFields,
  agentMissingKey,
  BACKEND_LABEL_KEYS,
  DEFAULT_NOTES_AGENT,
  modelRow,
  effortRow,
  NOTES_AGENT_BACKENDS,
  PROVIDER_LABEL_KEYS,
  withDefaults,
} from "./notesAgentState";

const agent = (overrides: Partial<NotesAgent> = {}): NotesAgent => ({
  ...DEFAULT_NOTES_AGENT,
  ...overrides,
});
const strings = en as Record<string, string>;

describe("agentFields", () => {
  test("Claude, Codex and Cursor each get their own model field", () => {
    expect(agentFields(agent(), false)).toEqual(["claude_model"]);
    expect(agentFields(agent({ backend: "codex" }), false)).toEqual([
      "codex_model",
    ]);
    expect(agentFields(agent({ backend: "cursor" }), false)).toEqual([
      "cursor_model",
    ]);
  });

  test("another app asks for its program, arguments and model", () => {
    expect(agentFields(agent({ backend: "acp" }), false)).toEqual([
      "acp_program",
      "acp_args",
      "acp_model",
    ]);
  });

  test("a hosted provider hides the server URL unless Advanced is on or one is set", () => {
    const llm = agent({ backend: "llm" });
    expect(agentFields(llm, false)).toEqual([
      "llm_provider",
      "llm_model",
      "llm_key",
    ]);
    expect(agentFields(llm, true).includes("llm_base_url")).toBe(true);
    expect(
      agentFields(
        { ...llm, llm_base_url: "https://gateway.example" },
        false,
      ).includes("llm_base_url"),
    ).toBe(true);
  });

  test("an OpenAI-compatible server always shows its URL; Ollama takes no key", () => {
    expect(
      agentFields(
        agent({ backend: "llm", llm_provider: "openai-compatible" }),
        false,
      ),
    ).toEqual(["llm_provider", "llm_model", "llm_base_url", "llm_key"]);
    expect(
      agentFields(agent({ backend: "llm", llm_provider: "ollama" }), false),
    ).toEqual(["llm_provider", "llm_model"]);
  });
});

describe("agentMissingKey", () => {
  test("the tools that find their own defaults are never missing anything", () => {
    for (const backend of ["claude", "codex", "cursor"] as const) {
      expect(agentMissingKey(agent({ backend }), "missing")).toBe(null);
    }
  });

  test("another app without a program", () => {
    expect(agentMissingKey(agent({ backend: "acp" }), undefined)).toBe(
      "settings.notes.agent.missing.program",
    );
    expect(
      agentMissingKey(
        agent({ backend: "acp", acp_program: "/bin/a" }),
        undefined,
      ),
    ).toBe(null);
  });

  test("an API key setup reports the first gap: model, then URL, then key", () => {
    const llm = agent({ backend: "llm" });
    expect(agentMissingKey(llm, "missing")).toBe(
      "settings.notes.agent.missing.model",
    );
    expect(
      agentMissingKey(
        { ...llm, llm_provider: "openai-compatible", llm_model: "m" },
        "unavailable",
      ),
    ).toBe("settings.notes.agent.missing.endpoint");
    expect(agentMissingKey({ ...llm, llm_model: "gpt-5" }, "missing")).toBe(
      "settings.notes.agent.missing.key",
    );
    expect(agentMissingKey({ ...llm, llm_model: "gpt-5" }, "configured")).toBe(
      null,
    );
  });

  test("a local server without a key isn't flagged, since many need none", () => {
    expect(
      agentMissingKey(
        agent({ backend: "llm", llm_provider: "ollama", llm_model: "llama3" }),
        "missing",
      ),
    ).toBe(null);
  });
});

test("an older settings file gets the defaults for what it lacks", () => {
  expect(withDefaults(undefined)).toEqual(DEFAULT_NOTES_AGENT);
  expect(withDefaults({ backend: "cursor" })).toEqual(
    agent({ backend: "cursor" }),
  );
});

describe("modelRow", () => {
  const listed = (signed_in: boolean): NotesModelList => ({
    kind: "listed",
    signed_in,
    models: [
      { id: "sonnet", display_name: "Sonnet 5.5", efforts: ["low", "high"] },
      { id: "opus", display_name: "Opus 5.5", efforts: ["high"] },
    ],
  });

  test("a signed-in list offers Default, then the tool's models", () => {
    const row = modelRow("claude", listed(true), "opus");
    expect(row.options.map((o) => o.value)).toEqual(["", "sonnet", "opus"]);
    expect(row.options[1].label).toEqual({ text: "Sonnet 5.5" });
    expect(row.selected).toBe("opus");
    expect(row.description).toBe(null);
    expect(row.disabled).toBe(false);
    expect(row.canRetry).toBe(false);
    expect(row.needsSetup).toBe(false);
  });

  test("a saved model the list no longer has stays, flagged, not swapped", () => {
    const row = modelRow("codex", listed(true), "gpt-old");
    expect(row.options[row.options.length - 1]).toEqual({
      value: "gpt-old",
      label: {
        key: "settings.notes.agent.models.unavailableOption",
        values: { model: "gpt-old" },
      },
      disabled: true,
    });
    expect(row.selected).toBe("gpt-old");
    expect(row.description?.key).toBe(
      "settings.notes.agent.models.unavailable",
    );
  });

  test("signed out disables the row and says how to sign in to that tool", () => {
    const row = modelRow("cursor", listed(false), "");
    expect(row.disabled).toBe(true);
    expect(row.canRetry).toBe(true);
    expect(row.needsSetup).toBe(true);
    expect(row.description?.key).toBe(
      "settings.notes.agent.models.signedOut.cursor",
    );
  });

  test("a missing CLI gets its own message; other failures say try again", () => {
    const notFound = modelRow(
      "codex",
      { kind: "failed", reason: "executable-not-found" },
      "",
    );
    expect(notFound.description?.key).toBe(
      "settings.notes.agent.models.notFound.codex",
    );
    expect(notFound.needsSetup).toBe(true);
    for (const reason of ["spawn-failed", "timeout", "protocol"]) {
      const row = modelRow("claude", { kind: "failed", reason }, "");
      expect(row.description?.key).toBe(
        "settings.notes.agent.models.failed.claude",
      );
      expect(row.canRetry).toBe(true);
      expect(row.needsSetup).toBe(false);
    }
  });

  test("while loading, a saved model shows as itself, not as unavailable", () => {
    const row = modelRow("claude", undefined, "opus");
    expect(row.disabled).toBe(true);
    expect(row.canRetry).toBe(false);
    expect(row.needsSetup).toBe(false);
    expect(row.description?.key).toBe("settings.notes.agent.models.loading");
    expect(row.options[row.options.length - 1]?.label).toEqual({
      text: "opus",
    });
  });
});

test("effort lists only the selected model's options and retains unavailable settings", () => {
  const listing: NotesModelList = {
    kind: "listed",
    signed_in: true,
    models: [
      { id: "opus", display_name: "Opus", efforts: ["high", "max"] },
      { id: "haiku", display_name: "Haiku", efforts: [] },
    ],
  };
  const opus = effortRow(listing, "opus", "low");
  expect(opus.options.map(({ value }) => value)).toEqual([
    "",
    "high",
    "max",
    "low",
  ]);
  expect(opus.options[opus.options.length - 1]?.disabled).toBe(true);
  expect(opus.selected).toBe("low");
  expect(opus.disabled).toBe(false);
  expect(effortRow(listing, "haiku", "").disabled).toBe(true);
  expect(effortRow(listing, "", "").disabled).toBe(true);
});

test("every key the row can show exists in en.json", () => {
  const listable: ListableBackend[] = ["claude", "codex", "cursor"];
  const keys = [
    ...Object.values(BACKEND_LABEL_KEYS),
    ...Object.values(PROVIDER_LABEL_KEYS),
    ...NOTES_AGENT_BACKENDS.map((b) => `settings.notes.agent.description.${b}`),
    ...["program", "model", "endpoint", "key"].map(
      (m) => `settings.notes.agent.missing.${m}`,
    ),
    ...["model", "program", "args", "llmModel", "endpoint"].flatMap((f) => [
      `settings.notes.agent.${f}.title`,
      `settings.notes.agent.${f}.description`,
      `settings.notes.agent.${f}.placeholder`,
    ]),
    "settings.notes.agent.endpoint.descriptionRequired",
    "settings.notes.agent.key.title",
    "settings.notes.agent.key.description",
    "settings.notes.agent.key.descriptionOptional",
    "settings.notes.agent.title",
    "settings.notes.agent.saveFailed",
    ...[
      "loading",
      "noEngine",
      "checkAgain",
      "unavailable",
      "unavailableOption",
    ].map((k) => `settings.notes.agent.models.${k}`),
    ...listable.flatMap((b) =>
      ["signedOut", "notFound", "failed"].map(
        (k) => `settings.notes.agent.models.${k}.${b}`,
      ),
    ),
  ];
  for (const key of keys) expect(typeof strings[key]).toBe("string");
});
