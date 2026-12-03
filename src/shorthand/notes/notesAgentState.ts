/**
 * Fork-only. Which fields the note taker row shows for each choice, and
 * what it says is still missing, as pure functions of the saved setting.
 * The same split as `googleDocsState.ts`, so the rules are testable with
 * `bun test`. The choices and their names follow the Obsidian plugin's.
 */

import type {
  CredentialStatus,
  ListableBackend,
  NotesAgent,
  NotesAgentBackend,
  NotesLlmProvider,
  NotesModelList,
} from "@/bindings";

/** Matches `NotesAgent::default()` in `shorthand::google::agent`. */
export const DEFAULT_NOTES_AGENT: NotesAgent = {
  backend: "claude",
  claude_model: "",
  codex_model: "",
  cursor_model: "",
  claude_efforts: {},
  codex_efforts: {},
  acp_program: "",
  acp_args: "",
  acp_model: "",
  llm_provider: "openai",
  llm_model: "",
  llm_base_url: "",
};

export const NOTES_AGENT_BACKENDS: NotesAgentBackend[] = [
  "claude",
  "codex",
  "cursor",
  "acp",
  "llm",
];

export const NOTES_LLM_PROVIDERS: NotesLlmProvider[] = [
  "openai",
  "anthropic",
  "ollama",
  "openai-compatible",
];

export const BACKEND_LABEL_KEYS: Record<NotesAgentBackend, string> = {
  claude: "settings.notes.agent.option.claude",
  codex: "settings.notes.agent.option.codex",
  cursor: "settings.notes.agent.option.cursor",
  acp: "settings.notes.agent.option.acp",
  llm: "settings.notes.agent.option.llm",
};

export const PROVIDER_LABEL_KEYS: Record<NotesLlmProvider, string> = {
  openai: "settings.notes.agent.provider.openai",
  anthropic: "settings.notes.agent.provider.anthropic",
  ollama: "settings.notes.agent.provider.ollama",
  "openai-compatible": "settings.notes.agent.provider.openaiCompatible",
};

/** The text fields, by the setting each one edits. */
export type AgentTextField =
  | "acp_program"
  | "acp_args"
  | "acp_model"
  | "llm_model"
  | "llm_base_url";

/**
 * The model each CLI note taker keeps, picked from the list its CLI gives.
 * One field per tool, so switching tools doesn't carry a model across.
 */
export const MODEL_FIELDS = {
  claude: "claude_model",
  codex: "codex_model",
  cursor: "cursor_model",
} as const satisfies Record<ListableBackend, keyof NotesAgent>;

export type ModelField = (typeof MODEL_FIELDS)[ListableBackend];

export type AgentField =
  | AgentTextField
  | ModelField
  | "llm_provider"
  | "llm_key";

const has = (value: string) => value.trim().length > 0;

/**
 * The rows under the picker. The endpoint is for proxies and self-hosted
 * servers, so it stays behind Advanced unless the provider needs one or
 * one is already set. Ollama on this computer takes no key.
 */
export function agentFields(
  agent: NotesAgent,
  advanced: boolean,
): AgentField[] {
  switch (agent.backend) {
    case "claude":
    case "codex":
    case "cursor":
      return [MODEL_FIELDS[agent.backend]];
    case "acp":
      return ["acp_program", "acp_args", "acp_model"];
    case "llm": {
      const fields: AgentField[] = ["llm_provider", "llm_model"];
      if (
        agent.llm_provider === "openai-compatible" ||
        advanced ||
        has(agent.llm_base_url)
      ) {
        fields.push("llm_base_url");
      }
      if (agent.llm_provider !== "ollama") fields.push("llm_key");
      return fields;
    }
  }
}

/**
 * The one thing that would stop the next meeting's notes, or null. Mirrors
 * the checks `NotesAgent::capture_args` makes before a meeting starts, plus
 * a missing key for a hosted provider, which core would only find out
 * about on its first request.
 */
export function agentMissingKey(
  agent: NotesAgent,
  keyStatus: CredentialStatus | undefined,
): string | null {
  if (agent.backend === "acp" && !has(agent.acp_program)) {
    return "settings.notes.agent.missing.program";
  }
  if (agent.backend !== "llm") return null;
  if (!has(agent.llm_model)) return "settings.notes.agent.missing.model";
  if (agent.llm_provider === "openai-compatible" && !has(agent.llm_base_url)) {
    return "settings.notes.agent.missing.endpoint";
  }
  const hosted =
    agent.llm_provider === "openai" || agent.llm_provider === "anthropic";
  if (hosted && keyStatus === "missing") {
    return "settings.notes.agent.missing.key";
  }
  return null;
}

/** Fills in anything an older settings file didn't have. */
export function withDefaults(
  agent: Partial<NotesAgent> | undefined,
): NotesAgent {
  return { ...DEFAULT_NOTES_AGENT, ...(agent ?? {}) };
}

/** A translation key and the values it interpolates. */
export type Copy = { key: string; values?: Record<string, string> };

/** A model's own name is shown as the tool gives it, not translated. */
export type ModelOption = {
  value: string;
  label: Copy | { text: string };
  disabled: boolean;
};

/**
 * What the model row shows. Mirrors the Obsidian plugin's `decideModelRow`:
 * "Default" first, the tool's own list after it, and a saved model the list
 * no longer has kept, shown as unavailable, rather than silently dropped or
 * silently sent. Signed out disables the row, because a signed-out CLI still
 * answers with a shorter list that isn't the user's.
 */
export type ModelRow = {
  options: ModelOption[];
  selected: string;
  /** Null when there's nothing to say. */
  description: Copy | null;
  disabled: boolean;
  /** Whether "Check again" is worth offering: something the user can fix. */
  canRetry: boolean;
  /** Whether to link the setup guide: the tool is missing or signed out. */
  needsSetup: boolean;
};

const M = "settings.notes.agent.models";

/**
 * The model row for a tool, from its listing (`undefined` while it loads)
 * and the model saved for it.
 */
export function modelRow(
  backend: ListableBackend,
  listing: NotesModelList | undefined,
  saved: string,
): ModelRow {
  const defaultOption: ModelOption = {
    value: "",
    label: { key: "settings.notes.agent.model.placeholder" },
    disabled: false,
  };
  // Until the list arrives the saved model is shown as itself: nothing yet
  // says it's gone.
  const savedOption = (unavailable: boolean): ModelOption[] =>
    saved
      ? [
          {
            value: saved,
            label: unavailable
              ? { key: `${M}.unavailableOption`, values: { model: saved } }
              : { text: saved },
            disabled: true,
          },
        ]
      : [];
  const blocked = (
    description: Copy,
    canRetry: boolean,
    needsSetup = false,
  ): ModelRow => ({
    options: [defaultOption, ...savedOption(false)],
    selected: saved,
    description,
    disabled: true,
    canRetry,
    needsSetup,
  });

  if (listing === undefined) return blocked({ key: `${M}.loading` }, false);
  if (listing.kind === "no_engine")
    return blocked({ key: `${M}.noEngine` }, false);
  if (listing.kind === "failed") {
    // Not found has its own fix (install it); spawn failures, timeouts and
    // unreadable answers all come down to "try again".
    const notFound = listing.reason === "executable-not-found";
    const which = notFound ? "notFound" : "failed";
    return blocked({ key: `${M}.${which}.${backend}` }, true, notFound);
  }
  if (!listing.signed_in) {
    return blocked({ key: `${M}.signedOut.${backend}` }, true, true);
  }

  const known = saved === "" || listing.models.some((m) => m.id === saved);
  return {
    options: [
      defaultOption,
      ...listing.models.map((model) => ({
        value: model.id,
        label: { text: model.display_name },
        disabled: false,
      })),
      ...(known ? [] : savedOption(true)),
    ],
    selected: saved,
    description: known
      ? null
      : { key: `${M}.unavailable`, values: { model: saved } },
    disabled: false,
    canRetry: false,
    needsSetup: false,
  };
}

/** Only an explicitly picked, signed-in model has a known effort list. */
export function effortRow(
  listing: NotesModelList | undefined,
  modelId: string,
  saved: string,
): Omit<ModelRow, "canRetry" | "needsSetup"> {
  const options: ModelOption[] = [
    {
      value: "",
      label: { key: "settings.notes.agent.model.placeholder" },
      disabled: false,
    },
  ];
  const E = "settings.notes.agent.effort";
  const ready = listing?.kind === "listed" && listing.signed_in;
  const model =
    ready && modelId
      ? listing.models.find(({ id }) => id === modelId)
      : undefined;
  const efforts = model?.efforts ?? [];
  options.push(
    ...efforts.map((effort) => ({
      value: effort,
      label: { text: effort.charAt(0).toUpperCase() + effort.slice(1) },
      disabled: false,
    })),
  );

  const unavailable = saved !== "" && !efforts.includes(saved);
  if (unavailable) {
    options.push({
      value: saved,
      label: model
        ? { key: `${M}.unavailableOption`, values: { model: saved } }
        : { text: saved },
      disabled: true,
    });
  }
  let description: Copy | null = null;
  if (ready && !model) description = { key: `${E}.pickModel` };
  else if (model && unavailable) description = { key: `${E}.unavailable` };
  else if (model && efforts.length === 0)
    description = { key: `${E}.unsupported` };
  return {
    options,
    selected: saved,
    description,
    disabled: !model || (efforts.length === 0 && !unavailable),
  };
}
