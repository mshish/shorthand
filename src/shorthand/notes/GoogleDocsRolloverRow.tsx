import React from "react";
import { useTranslation } from "react-i18next";
import type { GoogleDocsLayout, GoogleDocsRollover } from "@/bindings";
import { Dropdown } from "@/components/ui/Dropdown";
import { SettingContainer } from "@/components/ui/SettingContainer";
import { useSettings } from "@/hooks/useSettings";

interface GoogleDocsRolloverRowProps {
  grouped?: boolean;
}

/**
 * Fork-only row: with a tab per meeting, when a new doc starts (see
 * `shorthand::google::rollover`). Hidden for a doc per meeting, where every
 * meeting already starts one.
 */
export const GoogleDocsRolloverRow: React.FC<GoogleDocsRolloverRowProps> = ({
  grouped = false,
}) => {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();
  const layout = (getSetting("google_docs_layout") ??
    "tab_per_meeting") as GoogleDocsLayout;
  const selected = (getSetting("google_docs_rollover") ??
    "never") as GoogleDocsRollover;

  if (layout !== "tab_per_meeting") return null;

  return (
    <SettingContainer
      title={t("settings.notes.google.rollover.title")}
      description={t("settings.notes.google.rollover.description")}
      descriptionMode="inline"
      grouped={grouped}
    >
      <Dropdown
        options={[
          { value: "never", label: t("settings.notes.google.rollover.never") },
          { value: "daily", label: t("settings.notes.google.rollover.daily") },
          {
            value: "weekly",
            label: t("settings.notes.google.rollover.weekly"),
          },
        ]}
        selectedValue={selected}
        onSelect={(value) =>
          updateSetting("google_docs_rollover", value as GoogleDocsRollover)
        }
        disabled={isUpdating("google_docs_rollover")}
      />
    </SettingContainer>
  );
};
