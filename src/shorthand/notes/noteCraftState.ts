import type { NoteCraftStatus } from "@/bindings";

const APP = "settings.notes.notecraft.app";
const LAST_RUN = "settings.notes.notecraft.lastRun";

export interface NoteCraftView {
  key: string;
  params: Record<string, string>;
}

/**
 * What the NoteCraft row says. Something that would stop the next meeting
 * comes first, then how the last meeting went, then what happens.
 */
export function describeNoteCraft(
  status: NoteCraftStatus | null,
): NoteCraftView {
  if (!status) return { key: `${APP}.checking`, params: {} };
  if (!status.engine_found) return { key: `${APP}.noEngine`, params: {} };
  if (!status.cli_path) return { key: `${APP}.notFound`, params: {} };
  const run = status.last_run;
  if (run) {
    switch (run.kind) {
      case "running":
        return { key: `${LAST_RUN}.running`, params: { title: run.title } };
      case "finished":
        return { key: `${LAST_RUN}.finished`, params: { title: run.title } };
      case "failed":
        return {
          key: `${LAST_RUN}.failed`,
          params: { title: run.title, error: run.message },
        };
    }
  }
  return { key: `${APP}.ready`, params: {} };
}
