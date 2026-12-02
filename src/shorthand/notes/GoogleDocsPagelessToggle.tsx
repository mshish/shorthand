import React from "react";
import { useTranslation } from "react-i18next";
import { ToggleSwitch } from "@/components/ui/ToggleSwitch";
import { useSettings } from "@/hooks/useSettings";

interface GoogleDocsPagelessToggleProps {
  grouped?: boolean;
}

/**
 * Fork-only, Advanced: whether docs Shorthand creates for notes are made
 * pageless. Never touches a doc the user picked or one already made.
 */
export const GoogleDocsPagelessToggle: React.FC<
  GoogleDocsPagelessToggleProps
> = ({ grouped = false }) => {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();
  return (
    <ToggleSwitch
      checked={getSetting("google_docs_pageless") ?? true}
      onChange={(value) => updateSetting("google_docs_pageless", value)}
      isUpdating={isUpdating("google_docs_pageless")}
      label={t("settings.notes.google.pageless.label")}
      description={t("settings.notes.google.pageless.description")}
      descriptionMode="tooltip"
      grouped={grouped}
    />
  );
};
