/**
 * Fork-only. What the Google Docs row says and which buttons it shows, as a
 * pure function of what the backend reported. Kept out of the component so
 * the decisions are testable with `bun test`, the same split as
 * `obsidianPluginState.ts`.
 */

import type {
  GoogleDocsLayout,
  GoogleDocsRollover,
  GoogleDocsStatus,
} from "@/bindings";

export type GoogleDocsAction =
  | "connect_pick"
  | "connect_create"
  | "open_doc"
  | "change_doc"
  | "connect_folder"
  | "set_up_folder"
  | "open_folder"
  | "disconnect"
  | "cancel"
  | "retry";

export type GoogleDocsRowState =
  | { phase: "loading" }
  | { phase: "error"; message: string }
  | { phase: "connecting" }
  | { phase: "ready"; status: GoogleDocsStatus };

export interface GoogleDocsView {
  /** "Meeting doc" or "Meeting folder", by layout. */
  titleKey: string;
  descriptionKey: string;
  params: Record<string, string>;
  actions: GoogleDocsAction[];
  /** A second line about the most recent meeting, when there is one. */
  lastRunKey: string | null;
  lastRunParams: Record<string, string>;
  /** Set when the continue shortcut armed the next meeting. */
  continueKey: string | null;
  continueParams: Record<string, string>;
}

export const GOOGLE_ACTION_LABEL_KEYS: Record<GoogleDocsAction, string> = {
  connect_pick: "settings.notes.google.action.connectPick",
  connect_create: "settings.notes.google.action.connectCreate",
  open_doc: "settings.notes.google.action.openDoc",
  change_doc: "settings.notes.google.action.changeDoc",
  connect_folder: "settings.notes.google.action.connectFolder",
  set_up_folder: "settings.notes.google.action.setUpFolder",
  open_folder: "settings.notes.google.action.openFolder",
  disconnect: "settings.notes.google.action.disconnect",
  cancel: "settings.notes.google.action.cancel",
  retry: "settings.notes.google.action.retry",
};

const STATUS = "settings.notes.google.status";
const LAST_RUN = "settings.notes.google.lastRun";

function lastRun(status: GoogleDocsStatus): {
  lastRunKey: string | null;
  lastRunParams: Record<string, string>;
} {
  const run = status.last_run;
  if (!run) return { lastRunKey: null, lastRunParams: {} };
  switch (run.kind) {
    case "running":
      return {
        lastRunKey: `${LAST_RUN}.running`,
        lastRunParams: { title: run.title },
      };
    case "finished":
      return {
        lastRunKey: `${LAST_RUN}.finished`,
        lastRunParams: { title: run.title },
      };
    case "failed":
      return {
        lastRunKey: `${LAST_RUN}.failed`,
        lastRunParams: { title: run.title, error: run.message },
      };
  }
}

const CONTINUE = "settings.notes.google.continueArmed";

function continueLine(status: GoogleDocsStatus): {
  continueKey: string | null;
  continueParams: Record<string, string>;
} {
  if (!status.continue_armed) return { continueKey: null, continueParams: {} };
  const name = status.last_document_name;
  return name
    ? { continueKey: `${CONTINUE}Named`, continueParams: { name } }
    : { continueKey: CONTINUE, continueParams: {} };
}

const FOLDER = "settings.notes.google.folder";

/** The connected-folder copy for each way meetings fill the folder. */
const FOLDER_CONNECTED: Record<
  "doc_per_meeting" | "daily" | "weekly",
  { plain: string; named: string }
> = {
  doc_per_meeting: {
    plain: `${FOLDER}.connected`,
    named: `${FOLDER}.connectedNamed`,
  },
  daily: {
    plain: `${FOLDER}.connectedDaily`,
    named: `${FOLDER}.connectedDailyNamed`,
  },
  weekly: {
    plain: `${FOLDER}.connectedWeekly`,
    named: `${FOLDER}.connectedWeeklyNamed`,
  },
};

/**
 * A doc per meeting, or a daily or weekly doc: the row is about the folder
 * those docs go in, not one doc.
 */
function describeFolder(
  status: GoogleDocsStatus,
  fill: keyof typeof FOLDER_CONNECTED,
): GoogleDocsView {
  const titleKey = `${FOLDER}.rowTitle`;
  if (!status.folder_url) {
    return {
      titleKey,
      descriptionKey: status.signed_in
        ? `${FOLDER}.signedInNoFolder`
        : `${FOLDER}.notConnected`,
      params: {},
      actions: [status.signed_in ? "set_up_folder" : "connect_folder"],
      ...lastRun(status),
      ...continueLine(status),
    };
  }
  const actions: GoogleDocsAction[] = ["open_folder", "disconnect"];
  if (!status.engine_found) {
    return {
      titleKey,
      descriptionKey: `${STATUS}.connectedNoEngine`,
      params: {},
      actions,
      ...lastRun(status),
      ...continueLine(status),
    };
  }
  const name = status.folder_name;
  return {
    titleKey,
    descriptionKey: name
      ? FOLDER_CONNECTED[fill].named
      : FOLDER_CONNECTED[fill].plain,
    params: name ? { name } : {},
    actions,
    ...lastRun(status),
    ...continueLine(status),
  };
}

export function describeGoogleDocs(
  state: GoogleDocsRowState,
  layout: GoogleDocsLayout = "tab_per_meeting",
  rollover: GoogleDocsRollover = "never",
): GoogleDocsView {
  // Daily and weekly docs are made in the meeting notes folder, as a doc per
  // meeting is, so the row is about that folder.
  const fill =
    layout === "doc_per_meeting"
      ? "doc_per_meeting"
      : rollover === "never"
        ? null
        : rollover;
  const titleKey = fill
    ? `${FOLDER}.rowTitle`
    : "settings.notes.google.rowTitle";
  const none = {
    titleKey,
    lastRunKey: null,
    lastRunParams: {},
    continueKey: null,
    continueParams: {},
  };
  if (state.phase === "loading") {
    return {
      descriptionKey: `${STATUS}.checking`,
      params: {},
      actions: [],
      ...none,
    };
  }
  if (state.phase === "connecting") {
    return {
      descriptionKey: `${STATUS}.connecting`,
      params: {},
      actions: ["cancel"],
      ...none,
    };
  }
  if (state.phase === "error") {
    return {
      descriptionKey: `${STATUS}.failed`,
      params: { error: state.message },
      actions: ["retry"],
      ...none,
    };
  }

  const { status } = state;
  if (!status.sign_in_available) {
    return {
      descriptionKey: `${STATUS}.unavailable`,
      params: {},
      actions: [],
      ...none,
    };
  }
  if (fill) return describeFolder(status, fill);
  if (!status.connected) {
    return {
      descriptionKey: `${STATUS}.notConnected`,
      params: {},
      actions: ["connect_pick", "connect_create"],
      titleKey,
      ...lastRun(status),
      ...continueLine(status),
    };
  }
  const name = status.document_name;
  if (!status.engine_found) {
    return {
      descriptionKey: `${STATUS}.connectedNoEngine`,
      params: {},
      actions: ["open_doc", "change_doc", "disconnect"],
      titleKey,
      ...lastRun(status),
      ...continueLine(status),
    };
  }
  return {
    descriptionKey: name ? `${STATUS}.connectedNamed` : `${STATUS}.connected`,
    params: name ? { name } : {},
    actions: ["open_doc", "change_doc", "disconnect"],
    titleKey,
    ...lastRun(status),
    ...continueLine(status),
  };
}
