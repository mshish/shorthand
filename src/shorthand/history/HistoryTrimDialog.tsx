import React from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/Button";
import { Dialog } from "@/components/ui/Dialog";
import type { PendingRetention } from "./useHistoryRetention";

interface HistoryTrimDialogProps {
  pending: PendingRetention | null;
  onConfirm: () => void;
  onCancel: () => void;
}

/**
 * Asks before a retention change deletes history.
 *
 * It names both the number of entries that would go and what was asked for,
 * because the case it exists for is a number typed wrong. Neither button
 * starts focused, so the Enter that saved the number can't also confirm it.
 */
export const HistoryTrimDialog: React.FC<HistoryTrimDialogProps> = ({
  pending,
  onConfirm,
  onCancel,
}) => {
  const { t } = useTranslation();
  if (!pending) return null;

  const { period, limit, deletes } = pending;
  const kept = {
    never: "",
    preserve_limit: t("settings.history.confirm.keepsLatest", { count: limit }),
    days3: t("settings.history.confirm.keepsDays3"),
    weeks2: t("settings.history.confirm.keepsWeeks2"),
    months3: t("settings.history.confirm.keepsMonths3"),
  }[period];

  return (
    <Dialog
      open={true}
      title={t("settings.history.confirm.title", { count: deletes })}
      onOpenChange={onCancel}
      closeLabel={t("common.close")}
      className="sm:max-w-md"
      contentFades={false}
      footer={
        <>
          <Button variant="secondary" onClick={onCancel}>
            {t("settings.postProcessing.prompts.cancel")}
          </Button>
          <Button variant="danger" onClick={onConfirm}>
            {t("settings.history.confirm.confirm", { count: deletes })}
          </Button>
        </>
      }
    >
      <div className="space-y-2 text-sm">
        <p>{kept}</p>
        {deletes > 0 && <p>{t("settings.history.confirm.consequence")}</p>}
      </div>
    </Dialog>
  );
};
