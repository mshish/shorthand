import { useCallback, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { commands, type RecordingRetentionPeriod } from "@/bindings";
import { useSettings } from "@/hooks/useSettings";
import { notify } from "@/stores/noticeStore";
import {
  needsConfirmation,
  type HistoryRetention,
  type RetentionPeriod,
} from "./historyRetention";

export interface PendingRetention extends HistoryRetention {
  /** How many entries applying it would delete now. */
  deletes: number;
}

/**
 * What History keeps, and a `request` that asks before a change deletes
 * anything: it counts first, applies the change if nothing would go, and
 * otherwise leaves it in `pending` until `confirm` or `cancel`.
 *
 * Belongs to the page rather than to the rows. Leaving the number field saves
 * it, and one way to leave it is to click the other tab, which unmounts the
 * rows before the count comes back.
 */
export function useHistoryRetention() {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();
  const [pending, setPending] = useState<PendingRetention | null>(null);
  const [applied, setApplied] = useState(0);
  const latestRequest = useRef(0);

  const period = (getSetting("recording_retention_period") ??
    "preserve_limit") as RetentionPeriod;
  const limit = getSetting("history_limit") ?? 5;

  const apply = async (next: HistoryRetention) => {
    if (next.limit !== limit) {
      await updateSetting("history_limit", next.limit);
    }
    if (next.period !== period) {
      await updateSetting(
        "recording_retention_period",
        next.period as RecordingRetentionPeriod,
      );
    }
    setApplied((count) => count + 1);
  };

  const request = async (change: Partial<HistoryRetention>) => {
    const next = { period, limit, ...change };
    if (next.period === period && next.limit === limit) return;

    const id = ++latestRequest.current;
    const result = await commands.countHistoryEntriesToDelete(
      next.period,
      next.limit,
    );
    if (id !== latestRequest.current) return;

    if (result.status === "error") {
      console.error("Failed to count history entries:", result.error);
      notify({ title: t("settings.history.keep.checkFailed") });
    } else if (needsConfirmation(next, result.data)) {
      setPending({ ...next, deletes: result.data });
    } else {
      await apply(next);
    }
  };

  const confirm = () => {
    if (pending) void apply(pending);
    setPending(null);
  };

  // Stable, because the dialog re-subscribes its key handler when it changes.
  const cancel = useCallback(() => setPending(null), []);

  return {
    period,
    limit,
    busy:
      isUpdating("history_limit") || isUpdating("recording_retention_period"),
    pending,
    /** Goes up once a change has been applied and its deletions are done. */
    applied,
    request: (change: Partial<HistoryRetention>) => void request(change),
    confirm,
    cancel,
  };
}
