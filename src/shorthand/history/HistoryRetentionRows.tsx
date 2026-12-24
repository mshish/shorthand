import React, { useState } from "react";
import { useTranslation } from "react-i18next";
import { Dropdown } from "@/components/ui/Dropdown";
import { Input } from "@/components/ui/Input";
import { SettingContainer } from "@/components/ui/SettingContainer";
import {
  parseLimit,
  type HistoryRetention,
  type RetentionPeriod,
} from "./historyRetention";

interface HistoryRetentionRowsProps extends HistoryRetention {
  busy: boolean;
  onRequest: (change: Partial<HistoryRetention>) => void;
}

/**
 * What History keeps: one choice, and the number one of its options uses.
 *
 * In place of upstream's `RecordingRetentionPeriodSelector` and `HistoryLimit`,
 * over the same two settings. Upstream calls the first "Auto-Delete
 * Recordings", which hides that it deletes the entries too and that its
 * "Never" is the way to keep everything, and shows the limit as if it always
 * applied.
 *
 * The number stays on screen under every choice instead of hiding until
 * "Latest entries" is picked. Picking it applies the number, so the number
 * has to be settable first.
 */
export const HistoryRetentionRows: React.FC<HistoryRetentionRowsProps> = ({
  period,
  limit,
  busy,
  onRequest,
}) => {
  const { t } = useTranslation();
  const [draft, setDraft] = useState<string | null>(null);

  const options: { value: RetentionPeriod; label: string }[] = [
    { value: "never", label: t("settings.history.keep.forever") },
    {
      value: "preserve_limit",
      label: t("settings.history.keep.latest", { count: limit }),
    },
    { value: "days3", label: t("settings.history.keep.days3") },
    { value: "weeks2", label: t("settings.history.keep.weeks2") },
    { value: "months3", label: t("settings.history.keep.months3") },
  ];

  const save = () => {
    if (draft === null) return;
    const next = parseLimit(draft);
    setDraft(null);
    if (next !== null) onRequest({ limit: next });
  };

  return (
    <>
      <SettingContainer
        title={t("settings.history.keep.title")}
        description={t("settings.history.keep.description")}
        descriptionMode="inline"
        grouped={true}
      >
        <Dropdown
          options={options}
          selectedValue={period}
          onSelect={(value) => onRequest({ period: value as RetentionPeriod })}
          disabled={busy}
        />
      </SettingContainer>
      <SettingContainer
        title={t("settings.history.limit.title")}
        description={t("settings.history.limit.description")}
        descriptionMode="inline"
        grouped={true}
      >
        <Input
          type="number"
          min="0"
          aria-label={t("settings.history.limit.title")}
          value={draft ?? limit}
          onChange={(event) => setDraft(event.target.value)}
          onBlur={() => {
            // Going to another window blurs the field too, mid-number.
            if (document.hasFocus()) save();
          }}
          onKeyDown={(event) => {
            if (event.key === "Enter") save();
            if (event.key === "Escape") setDraft(null);
          }}
          disabled={busy}
          className="w-24"
        />
      </SettingContainer>
    </>
  );
};
