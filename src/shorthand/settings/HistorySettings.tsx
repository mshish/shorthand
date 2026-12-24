import React, { useState } from "react";
import { useTranslation } from "react-i18next";
import { HistorySettings as UpstreamHistorySettings } from "@/components/settings/history/HistorySettings";
import { HistoryRetentionRows } from "@/shorthand/history/HistoryRetentionRows";
import { HistoryTrimDialog } from "@/shorthand/history/HistoryTrimDialog";
import { useHistoryRetention } from "@/shorthand/history/useHistoryRetention";
import { Sheet } from "@/shorthand/ui/Sheet";
import { TabPanel, Tabs } from "@/shorthand/ui/Tabs";

/**
 * Fork-only "History" section: upstream's entry list on one tab, and the
 * settings that decide what it keeps on the other.
 *
 * The settings used to sit under the list, which loads more entries as it
 * scrolls, so with a long history they could not be reached. The list opens
 * first because it is what people come here for. As on the Model page, the
 * active tab is view state and isn't persisted.
 *
 * The settings show without the Advanced switch. They used to be behind it to
 * keep the page short, which the tab now does, and a rule that deletes history
 * should not be hidden from the person whose history it is.
 *
 * Upstream's `HistorySettings` has nowhere to put any of this: it renders
 * exactly a heading, the open-recordings button and the entry card, and takes
 * no children and no props. So the fork owns the *page*, and upstream keeps
 * owning the list.
 *
 * That is also why this is a thin wrapper rather than a reimplementation. The
 * entry list is several hundred lines of pagination, audio playback,
 * re-transcription and clipboard handling; copying it to add a tab would be
 * the most expensive possible way to merge upstream's next bug fix. The list
 * doesn't hear about entries a setting deletes, so it loads again when its tab
 * opens and, through its `key`, when a change applies while it is showing.
 *
 * Consequence, stated rather than hidden: upstream's component draws its own
 * bordered card and its own uppercase micro-label heading, so this one
 * section keeps a card that the rest of the redesign removes. It is a
 * documented exception to "kill the card", taken deliberately because the
 * alternative is forking the list.
 */

type HistoryTab = "history" | "retention";

export const HistorySettings: React.FC = () => {
  const { t } = useTranslation();
  const [activeTab, setActiveTab] = useState<HistoryTab>("history");
  const { period, limit, busy, pending, applied, request, confirm, cancel } =
    useHistoryRetention();

  const tabs = [
    { id: "history" as const, label: t("settings.history.title") },
    { id: "retention" as const, label: t("settings.history.tabs.settings") },
  ];

  return (
    // No `space-y-8` on this element: TabPanel is a sibling of the tab bar,
    // and the gap would land on top of TabPanel's own (see ModesSettings).
    <div className="max-w-3xl w-full mx-auto">
      <Tabs
        tabs={tabs}
        active={activeTab}
        onChange={setActiveTab}
        label={t("settings.history.tabs.label")}
      />

      {activeTab === "history" && (
        <TabPanel id="history">
          <UpstreamHistorySettings key={applied} />
        </TabPanel>
      )}

      {activeTab === "retention" && (
        <TabPanel id="retention">
          <Sheet>
            <HistoryRetentionRows
              period={period}
              limit={limit}
              busy={busy}
              onRequest={request}
            />
          </Sheet>
        </TabPanel>
      )}

      <HistoryTrimDialog
        pending={pending}
        onConfirm={confirm}
        onCancel={cancel}
      />
    </div>
  );
};
