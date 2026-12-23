import React, { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  commands,
  type GoogleDocsLayout,
  type GoogleDocsRollover,
} from "@/bindings";
import { Button } from "@/components/ui/Button";
import { InfoTooltip } from "@/components/ui/InfoTooltip";
import { SettingContainer } from "@/components/ui/SettingContainer";
import { useSettings } from "@/hooks/useSettings";
import {
  describeGoogleDocs,
  GOOGLE_ACTION_LABEL_KEYS,
  googleDocsInfoKey,
  rowState,
  type GoogleDocsAction,
  type GoogleDocsRowState,
} from "./googleDocsState";

/** Matches `shorthand::google::STATUS_EVENT`. */
const STATUS_EVENT = "google-docs-status-changed";

interface GoogleDocsRowProps {
  grouped?: boolean;
}

/**
 * Fork-only row: is Google connected, which doc (or, with a doc per
 * meeting, which folder) meetings go into, and how the last meeting went. Re-reads on mount, on window focus, and whenever
 * the backend says something changed (a sign-in finishing, a meeting
 * starting or ending). The copy lives in `googleDocsState.ts`.
 */
export const GoogleDocsRow: React.FC<GoogleDocsRowProps> = ({
  grouped = false,
}) => {
  const { t } = useTranslation();
  const { getSetting } = useSettings();
  const layout = (getSetting("google_docs_layout") ??
    "tab_per_meeting") as GoogleDocsLayout;
  const rollover = (getSetting("google_docs_rollover") ??
    "never") as GoogleDocsRollover;
  const [state, setState] = useState<GoogleDocsRowState>({ phase: "loading" });
  const [actionError, setActionError] = useState<string | null>(null);
  /** Set by Cancel, so the sign-in it stops doesn't read as a failure. */
  const cancelled = useRef(false);
  /** This row is waiting on its own connect, which says how it ended. */
  const connecting = useRef(false);

  const refresh = useCallback(async () => {
    try {
      const status = await commands.getGoogleDocsStatus();
      if (!connecting.current) setState(rowState(status));
    } catch (error) {
      setState({ phase: "error", message: String(error) });
    }
  }, []);

  useEffect(() => {
    const unlistenFocus = getCurrentWindow().onFocusChanged(
      ({ payload: focused }) => {
        if (focused) refresh();
      },
    );
    const unlistenStatus = listen(STATUS_EVENT, () => refresh());
    return () => {
      unlistenFocus.then((fn) => fn());
      unlistenStatus.then((fn) => fn());
    };
  }, [refresh]);

  // On mount, and again on a change of layout or rollover, since each reads
  // another part of the status (doc or folder).
  useEffect(() => {
    refresh();
  }, [layout, rollover, refresh]);

  const act = async (action: GoogleDocsAction) => {
    setActionError(null);
    try {
      switch (action) {
        case "retry":
          await refresh();
          return;
        case "cancel":
          cancelled.current = true;
          await commands.cancelGoogleSignIn();
          return;
        case "connect_pick":
        case "change_doc":
        case "connect_create": {
          cancelled.current = false;
          connecting.current = true;
          setState({ phase: "connecting" });
          const result = await commands.connectGoogleDocs(
            action === "connect_create",
          );
          connecting.current = false;
          if (result.status === "error") {
            if (!cancelled.current) setActionError(String(result.error));
            setState({ phase: "loading" });
            await refresh();
            return;
          }
          setState({ phase: "ready", status: result.data });
          return;
        }
        case "connect_folder":
        case "set_up_folder": {
          cancelled.current = false;
          connecting.current = true;
          setState({ phase: "connecting" });
          const result = await commands.connectGoogleFolder();
          connecting.current = false;
          if (result.status === "error") {
            if (!cancelled.current) setActionError(String(result.error));
            setState({ phase: "loading" });
            await refresh();
            return;
          }
          setState({ phase: "ready", status: result.data });
          return;
        }
        case "open_folder": {
          const result = await commands.openGoogleFolder();
          if (result.status === "error") setActionError(String(result.error));
          return;
        }
        case "open_doc": {
          const result = await commands.openGoogleDoc();
          if (result.status === "error") setActionError(String(result.error));
          return;
        }
        case "disconnect": {
          const result = await commands.disconnectGoogleDocs();
          if (result.status === "error") {
            setActionError(String(result.error));
            return;
          }
          setState({ phase: "ready", status: result.data });
          return;
        }
      }
    } catch (error) {
      connecting.current = false;
      setActionError(String(error));
      setState({ phase: "loading" });
      await refresh();
    }
  };

  const view = describeGoogleDocs(state, layout, rollover);
  const description = actionError
    ? t("settings.notes.google.actionFailed", { error: actionError })
    : [
        t(view.descriptionKey, view.params),
        view.lastRunKey ? t(view.lastRunKey, view.lastRunParams) : null,
      ]
        .filter(Boolean)
        .join(" ");

  const buttons = (
    <div className="flex flex-wrap gap-2 justify-end">
      {view.actions.map((action, index) => (
        <Button
          key={action}
          variant={index === 0 ? "primary" : "secondary"}
          size="md"
          onClick={() => act(action)}
        >
          {t(GOOGLE_ACTION_LABEL_KEYS[action])}
        </Button>
      ))}
    </div>
  );

  const infoKey = googleDocsInfoKey(view);
  if (!infoKey) {
    return (
      <SettingContainer
        title={t(view.titleKey)}
        description={description}
        descriptionMode="inline"
        grouped={grouped}
      >
        {buttons}
      </SettingContainer>
    );
  }

  // SettingContainer's inline layout, plus an info hover beside the title.
  // Kept here rather than as a SettingContainer option so the upstream
  // component stays as upstream ships it.
  return (
    <div
      className={`flex items-center justify-between min-h-12 px-4 p-2${
        grouped ? "" : " rounded-lg border border-line"
      }`}
    >
      <div className="max-w-2/3">
        <div className="flex items-center gap-2">
          <h3 className="text-sm font-medium">{t(view.titleKey)}</h3>
          <InfoTooltip text={t(infoKey)} />
        </div>
        <p className="text-sm">{description}</p>
      </div>
      <div className="relative">{buttons}</div>
    </div>
  );
};
