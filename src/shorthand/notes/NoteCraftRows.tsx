import React, { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import {
  commands,
  type NoteCraftSettings,
  type NoteCraftStatus,
} from "@/bindings";
import { Button } from "@/components/ui/Button";
import { Input } from "@/components/ui/Input";
import { SettingContainer } from "@/components/ui/SettingContainer";
import { ToggleSwitch } from "@/components/ui/ToggleSwitch";
import { useSettings } from "@/hooks/useSettings";
import { AdvancedOnly } from "@/shorthand/ui/AdvancedOnly";
import { describeNoteCraft } from "./noteCraftState";

/** Matches `shorthand::notecraft::STATUS_EVENT`. */
const STATUS_EVENT = "notecraft-status-changed";

interface NoteCraftRowsProps {
  grouped?: boolean;
}

/**
 * Fork-only rows for the NoteCraft target: whether NoteCraft was found and
 * how the last meeting went, which notebooks folder pages go in, whether
 * each week gets its own section, and, under Advanced, the section (or,
 * weekly, the notebook or section group) and where `notecraft-cli` is. The app starts
 * NoteCraft's MCP server itself for each meeting (`shorthand::notecraft`),
 * so there is nothing to connect.
 */
export const NoteCraftRows: React.FC<NoteCraftRowsProps> = ({
  grouped = false,
}) => {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();
  const saved: NoteCraftSettings = getSetting("notecraft") ?? {};
  const [status, setStatus] = useState<NoteCraftStatus | null>(null);
  const [section, setSection] = useState(saved.section ?? "");
  const [cliPath, setCliPath] = useState(saved.cli_path ?? "");

  const refresh = useCallback(async () => {
    try {
      setStatus(await commands.getNotecraftStatus());
    } catch (e) {
      console.error("Couldn't read NoteCraft's status:", e);
    }
  }, []);

  useEffect(() => {
    refresh();
    const unlisten = listen(STATUS_EVENT, () => refresh());
    return () => {
      unlisten.then((fn) => fn());
    };
  }, [refresh]);

  useEffect(() => setSection(saved.section ?? ""), [saved.section]);
  useEffect(() => setCliPath(saved.cli_path ?? ""), [saved.cli_path]);

  const save = (change: Partial<NoteCraftSettings>) =>
    updateSetting("notecraft", { ...saved, ...change });
  const busy = isUpdating("notecraft");

  const chooseFolder = async () => {
    const folder = await open({
      directory: true,
      multiple: false,
      defaultPath: saved.notebooks_folder ?? undefined,
      title: t("settings.notes.notecraft.folder.pick"),
    });
    if (typeof folder === "string") await save({ notebooks_folder: folder });
  };

  const view = describeNoteCraft(status);
  const weekly = saved.weekly_sections ?? false;

  return (
    <>
      <SettingContainer
        title={t("settings.notes.notecraft.app.title")}
        description={t(view.key, view.params)}
        descriptionMode="inline"
        grouped={grouped}
      >
        <div />
      </SettingContainer>
      <SettingContainer
        title={t("settings.notes.notecraft.folder.title")}
        description={
          saved.notebooks_folder ?? t("settings.notes.notecraft.folder.default")
        }
        descriptionMode="inline"
        grouped={grouped}
      >
        <div className="flex items-center gap-2">
          {saved.notebooks_folder && (
            <Button
              variant="ghost"
              size="sm"
              onClick={() => save({ notebooks_folder: null })}
              disabled={busy}
            >
              {t("settings.notes.notecraft.folder.useDefault")}
            </Button>
          )}
          <Button
            variant="secondary"
            size="sm"
            onClick={chooseFolder}
            disabled={busy}
          >
            {t("settings.notes.notecraft.folder.choose")}
          </Button>
        </div>
      </SettingContainer>
      <ToggleSwitch
        checked={weekly}
        onChange={(value) => save({ weekly_sections: value })}
        isUpdating={busy}
        label={t("settings.notes.notecraft.weekly.label")}
        description={t("settings.notes.notecraft.weekly.description")}
        descriptionMode="inline"
        grouped={grouped}
      />
      <AdvancedOnly>
        <SettingContainer
          title={t(
            weekly
              ? "settings.notes.notecraft.section.weeklyTitle"
              : "settings.notes.notecraft.section.title",
          )}
          description={t(
            weekly
              ? "settings.notes.notecraft.section.weeklyDescription"
              : "settings.notes.notecraft.section.description",
          )}
          descriptionMode="inline"
          grouped={grouped}
          layout="stacked"
        >
          <Input
            type="text"
            value={section}
            onChange={(event) => setSection(event.target.value)}
            onBlur={() => {
              if (section.trim() !== (saved.section ?? "")) save({ section });
            }}
            placeholder={t(
              weekly
                ? "settings.notes.notecraft.section.weeklyPlaceholder"
                : "settings.notes.notecraft.section.placeholder",
            )}
            variant="compact"
            disabled={busy}
            className="w-full"
            spellCheck={false}
            autoComplete="off"
          />
        </SettingContainer>
        <SettingContainer
          title={t("settings.notes.notecraft.cli.title")}
          description={t("settings.notes.notecraft.cli.description")}
          descriptionMode="inline"
          grouped={grouped}
          layout="stacked"
        >
          <Input
            type="text"
            value={cliPath}
            onChange={(event) => setCliPath(event.target.value)}
            onBlur={() => {
              if (cliPath.trim() !== (saved.cli_path ?? ""))
                save({ cli_path: cliPath });
            }}
            placeholder={
              status?.cli_path ?? t("settings.notes.notecraft.cli.placeholder")
            }
            variant="compact"
            disabled={busy}
            className="w-full"
            spellCheck={false}
            autoComplete="off"
          />
        </SettingContainer>
      </AdvancedOnly>
    </>
  );
};
