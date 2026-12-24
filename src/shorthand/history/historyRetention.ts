/**
 * The two settings that decide what History keeps, and when changing them
 * needs a yes first. Applying a change deletes at once, in
 * `HistoryManager::cleanup_old_entries`, so nothing here may guess.
 */

/**
 * The values as the settings store and the backend spell them. The generated
 * `RecordingRetentionPeriod` type writes `days_3`, which neither uses.
 */
export type RetentionPeriod =
  | "never"
  | "preserve_limit"
  | "days3"
  | "weeks2"
  | "months3";

export interface HistoryRetention {
  period: RetentionPeriod;
  limit: number;
}

/** A whole number of entries, or null for anything half-typed. */
export function parseLimit(draft: string): number | null {
  if (!/^\d+$/.test(draft.trim())) return null;
  const limit = Number(draft);
  return Number.isSafeInteger(limit) ? limit : null;
}

/**
 * Whether to ask before applying `next`, given how many entries it would
 * delete now. Keeping none is always worth asking about: it also deletes
 * every entry made from then on.
 */
export function needsConfirmation(
  next: HistoryRetention,
  deletes: number,
): boolean {
  return deletes > 0 || (next.period === "preserve_limit" && next.limit === 0);
}
