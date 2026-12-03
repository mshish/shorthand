import React, { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  commands,
  type CredentialStatus,
  type ListableBackend,
  type NotesAgent,
  type NotesAgentBackend,
  type NotesLlmProvider,
  type NotesModelList,
} from "@/bindings";
import { Button } from "@/components/ui/Button";
import { ApiKeyField } from "@/components/settings/PostProcessingSettingsApi/ApiKeyField";
import { Dropdown } from "@/components/ui/Dropdown";
import { Input } from "@/components/ui/Input";
import { SettingContainer } from "@/components/ui/SettingContainer";
import { useSettings } from "@/hooks/useSettings";
import { useAdvanced } from "@/shorthand/useAdvanced";
import { SETUP_GUIDE_URL } from "@/shorthand/settings/NoteTakingSetupNote";
import {
  agentFields,
  agentMissingKey,
  effortRow,
  BACKEND_LABEL_KEYS,
  MODEL_FIELDS,
  modelRow,
  NOTES_AGENT_BACKENDS,
  NOTES_LLM_PROVIDERS,
  PROVIDER_LABEL_KEYS,
  withDefaults,
  type AgentTextField,
  type Copy,
  type ModelField,
} from "./notesAgentState";

/** Matches `shorthand::google::STATUS_EVENT`. */
const STATUS_EVENT = "google-docs-status-changed";

interface NotesAgentRowProps {
  grouped?: boolean;
}

/** Copy for each text field, by the setting it edits. */
const TEXT_FIELD_KEYS: Record<AgentTextField, string> = {
  acp_model: "model",
  acp_program: "program",
  acp_args: "args",
  llm_model: "llmModel",
  llm_base_url: "endpoint",
};

/**
 * Fork-only rows: who writes the meeting notes into the doc, with the same
 * five choices as the Obsidian plugin, and whatever that choice needs. Each
 * text field saves when it loses focus; the setting is saved whole, because
 * the runner reads a choice's fields together.
 */
export const NotesAgentRows: React.FC<NotesAgentRowProps> = ({
  grouped = false,
}) => {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();
  const { advanced } = useAdvanced();
  const agent = withDefaults(getSetting("google_notes_agent"));
  const [drafts, setDrafts] = useState<Partial<Record<AgentTextField, string>>>(
    {},
  );
  const [keyStatus, setKeyStatus] = useState<CredentialStatus | undefined>();
  const [keyError, setKeyError] = useState<string | null>(null);

  const refreshKey = useCallback(async () => {
    try {
      setKeyStatus((await commands.getGoogleDocsStatus()).notes_llm_key);
    } catch {
      setKeyStatus("unavailable");
    }
  }, []);

  useEffect(() => {
    refreshKey();
    const unlisten = listen(STATUS_EVENT, () => refreshKey());
    return () => {
      unlisten.then((fn) => fn());
    };
  }, [refreshKey]);

  // The selected tool's models, fetched when it's picked and on "Check
  // again". A slow answer for a tool the user has since switched away from
  // is dropped, not shown under the new one.
  const listable: ListableBackend | null =
    agent.backend in MODEL_FIELDS ? (agent.backend as ListableBackend) : null;
  const [models, setModels] = useState<{
    backend: ListableBackend;
    listing: NotesModelList;
  }>();
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (listable === null) return;
    let current = true;
    setModels(undefined);
    commands
      .listNotesAgentModels(listable)
      .then((result) => {
        if (!current) return;
        const listing: NotesModelList =
          result.status === "ok"
            ? result.data
            : { kind: "failed", reason: "spawn-failed" };
        setModels({ backend: listable, listing });
      })
      .catch(() => {
        if (current) {
          setModels({
            backend: listable,
            listing: { kind: "failed", reason: "spawn-failed" },
          });
        }
      });
    return () => {
      current = false;
    };
  }, [listable, attempt]);

  const save = (next: Partial<NotesAgent>) =>
    updateSetting("google_notes_agent", { ...agent, ...next });

  const commitText = (field: AgentTextField) => {
    const draft = drafts[field];
    setDrafts(({ [field]: _done, ...rest }) => rest);
    if (draft !== undefined && draft.trim() !== agent[field]) {
      void save({ [field]: draft.trim() });
    }
  };

  const applyKey = async (
    call: Promise<Awaited<ReturnType<typeof commands.setGoogleNotesLlmKey>>>,
  ) => {
    const result = await call;
    if (result.status === "error") {
      setKeyError(result.error);
      throw new Error(result.error);
    }
    setKeyError(null);
    setKeyStatus(result.data.notes_llm_key);
  };

  const missing = agentMissingKey(agent, keyStatus);
  const pickerDescription = [
    t(`settings.notes.agent.description.${agent.backend}`),
    missing ? t(missing) : null,
  ]
    .filter(Boolean)
    .join(" ");
  const saving = isUpdating("google_notes_agent");

  const copy = (text: Copy) => t(text.key, text.values);

  const modelPickerRow = (field: ModelField) => {
    const backend = listable as ListableBackend;
    const listing = models?.backend === backend ? models.listing : undefined;
    const row = modelRow(backend, listing, agent[field]);
    return (
      <SettingContainer
        key={field}
        title={t("settings.notes.agent.model.title")}
        description={row.description ? copy(row.description) : ""}
        descriptionMode="inline"
        grouped={grouped}
      >
        <div className="flex items-center gap-2 ps-4">
          {row.needsSetup && (
            <Button
              variant="secondary"
              size="md"
              onClick={() => openUrl(SETUP_GUIDE_URL)}
            >
              {t("settings.notetaking.setup.button")}
            </Button>
          )}
          {row.canRetry && (
            <Button
              variant="secondary"
              size="md"
              onClick={() => setAttempt((n) => n + 1)}
            >
              {t("settings.notes.agent.models.checkAgain")}
            </Button>
          )}
          <Dropdown
            options={row.options.map((option) => ({
              value: option.value,
              label:
                "text" in option.label ? option.label.text : copy(option.label),
              disabled: option.disabled,
            }))}
            selectedValue={row.selected}
            onSelect={(value) => save({ [field]: value })}
            disabled={row.disabled || saving}
            className="w-64"
          />
        </div>
      </SettingContainer>
    );
  };

  const effortPickerRow = (
    model: string,
    field: "claude_efforts" | "codex_efforts",
  ) => {
    const listing = models?.backend === listable ? models?.listing : undefined;
    const saved = Object.prototype.hasOwnProperty.call(agent[field], model)
      ? agent[field][model]
      : "";
    const row = effortRow(listing, model, saved ?? "");
    return (
      <SettingContainer
        title={t("settings.notes.agent.effort.title")}
        description={row.description ? copy(row.description) : ""}
        descriptionMode="inline"
        grouped={grouped}
      >
        <div className="ps-4">
          <Dropdown
            options={row.options.map((option) => ({
              value: option.value,
              label:
                "text" in option.label ? option.label.text : copy(option.label),
              disabled: option.disabled,
            }))}
            selectedValue={row.selected}
            onSelect={(value) => {
              const next = { ...agent[field], [model]: value };
              if (value === "") delete next[model];
              return save({ [field]: next });
            }}
            disabled={row.disabled || saving}
            className="w-64"
          />
        </div>
      </SettingContainer>
    );
  };

  const textRow = (field: AgentTextField) => {
    const copy = TEXT_FIELD_KEYS[field];
    const required =
      field === "llm_base_url" && agent.llm_provider === "openai-compatible";
    return (
      <SettingContainer
        key={field}
        title={t(`settings.notes.agent.${copy}.title`)}
        description={t(
          `settings.notes.agent.${copy}.${required ? "descriptionRequired" : "description"}`,
        )}
        descriptionMode="inline"
        grouped={grouped}
      >
        <div className="ps-4">
          <Input
            type="text"
            value={drafts[field] ?? agent[field]}
            onChange={(event) =>
              setDrafts((current) => ({
                ...current,
                [field]: event.target.value,
              }))
            }
            onBlur={() => commitText(field)}
            placeholder={t(
              `settings.notes.agent.${copy}.${required ? "placeholderRequired" : "placeholder"}`,
            )}
            variant="compact"
            className="w-64"
            spellCheck={false}
            autoComplete="off"
          />
        </div>
      </SettingContainer>
    );
  };

  return (
    <>
      <SettingContainer
        title={t("settings.notes.agent.title")}
        description={pickerDescription}
        descriptionMode="inline"
        grouped={grouped}
      >
        <div className="ps-4">
          <Dropdown
            options={NOTES_AGENT_BACKENDS.map((backend) => ({
              value: backend,
              label: t(BACKEND_LABEL_KEYS[backend]),
            }))}
            selectedValue={agent.backend}
            onSelect={(value) => save({ backend: value as NotesAgentBackend })}
            disabled={saving}
            className="w-64"
          />
        </div>
      </SettingContainer>
      {agentFields(agent, advanced).map((field) => {
        if (field === "llm_provider") {
          return (
            <SettingContainer
              key={field}
              title={t("settings.notes.agent.provider.title")}
              description=""
              descriptionMode="inline"
              grouped={grouped}
            >
              <div className="ps-4">
                <Dropdown
                  options={NOTES_LLM_PROVIDERS.map((provider) => ({
                    value: provider,
                    label: t(PROVIDER_LABEL_KEYS[provider]),
                  }))}
                  selectedValue={agent.llm_provider}
                  onSelect={(value) =>
                    save({ llm_provider: value as NotesLlmProvider })
                  }
                  disabled={saving}
                  className="w-64"
                />
              </div>
            </SettingContainer>
          );
        }
        if (field === "llm_key") {
          const optional = agent.llm_provider === "openai-compatible";
          return (
            <SettingContainer
              key={field}
              title={t("settings.notes.agent.key.title")}
              description={
                keyError
                  ? t("settings.notes.agent.saveFailed", { error: keyError })
                  : t(
                      `settings.notes.agent.key.${optional ? "descriptionOptional" : "description"}`,
                    )
              }
              descriptionMode="inline"
              grouped={grouped}
            >
              <div className="flex w-[17rem] items-center gap-2 ps-4 [&_input]:min-w-0">
                <ApiKeyField
                  status={keyStatus ?? "unavailable"}
                  onCommit={(secret) =>
                    applyKey(commands.setGoogleNotesLlmKey(secret))
                  }
                  onClear={() => {
                    applyKey(commands.clearGoogleNotesLlmKey()).catch(() => {
                      // `applyKey` already shows the error.
                    });
                  }}
                  disabled={
                    keyStatus === undefined || keyStatus === "unavailable"
                  }
                />
              </div>
            </SettingContainer>
          );
        }
        if (
          field === "claude_model" ||
          field === "codex_model" ||
          field === "cursor_model"
        ) {
          const effortField =
            field === "claude_model"
              ? "claude_efforts"
              : field === "codex_model"
                ? "codex_efforts"
                : null;
          return (
            <React.Fragment key={field}>
              {modelPickerRow(field)}
              {effortField && effortPickerRow(agent[field], effortField)}
            </React.Fragment>
          );
        }
        return textRow(field);
      })}
    </>
  );
};
