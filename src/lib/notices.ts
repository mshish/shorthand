import type { TFunction } from "i18next";
import { platform } from "@tauri-apps/plugin-os";
import type { NoticeCode } from "@/bindings";

interface NoticeDisplay {
  title: string;
  // Without one, the Live overlay shows the notice's detail instead.
  explanation?: (t: TFunction) => string;
}

// See "Error notices" in AGENTS.md for how to add a code.
const NOTICE_DISPLAY: Record<NoticeCode, NoticeDisplay> = {
  TranscriptionFailed: {
    title: "errors.transcriptionFailedTitle",
  },
  PasteFailed: {
    title: "errors.pasteFailedTitle",
    explanation: (t) => t("errors.pasteFailed"),
  },
  PasteBlockedElevated: {
    title: "errors.pasteBlockedElevatedTitle",
    explanation: (t) => t("errors.pasteBlockedElevated"),
  },
  NoMicrophone: {
    title: "errors.noInputDeviceTitle",
    explanation: (t) => t("errors.noInputDevice"),
  },
  MicrophoneSilent: {
    title: "errors.microphoneSilentTitle",
    explanation: (t) => t("errors.microphoneSilent"),
  },
  MicPermissionDenied: {
    title: "errors.micPermissionDeniedTitle",
    explanation: (t) =>
      t(`errors.micPermissionDenied.${platform()}`, {
        defaultValue: t("errors.micPermissionDenied.generic"),
      }),
  },
  RecordingFailed: {
    title: "errors.recordingFailedTitle",
  },
  ModelLoadFailed: {
    title: "errors.modelLoadFailedTitle",
    explanation: (t) => t("errors.modelLoadFailed"),
  },
  NoModelSelected: {
    title: "errors.noModelSelectedTitle",
    explanation: (t) => t("errors.noModelSelected"),
  },
  PostProcessFailed: {
    title: "errors.postProcessFailedTitle",
    explanation: (t) => t("errors.postProcessFailed"),
  },
  FileTranscriptionFailed: {
    title: "errors.fileTranscriptionFailedTitle",
  },
  // Fork: an entry transcribed again, which is not a file.
  RetryTranscriptionFailed: {
    title: "errors.retryTranscriptionFailedTitle",
  },
  // Fork: the live-typing shortcut needs a model with live text.
  LiveTypeNeedsStreaming: {
    title: "errors.liveTypeNeedsStreamingTitle",
    explanation: (t) => t("errors.liveTypeNeedsStreaming"),
  },
  // Fork: the continue-notes shortcut was pressed during a capture.
  AlreadyTakingNotes: {
    title: "errors.alreadyTakingNotesTitle",
    explanation: (t) => t("errors.alreadyTakingNotes"),
  },
  // Fork: one side of a Meeting's transcript is cut short.
  OwnWordsMissing: {
    title: "errors.ownWordsMissingTitle",
    explanation: (t) => t("errors.ownWordsMissing"),
  },
  OthersWordsMissing: {
    title: "errors.othersWordsMissingTitle",
    explanation: (t) => t("errors.othersWordsMissing"),
  },
  // Fork: the detail says what stopped a meeting's notes.
  NotesFailed: {
    title: "errors.notesFailedTitle",
  },
  // Fork: the detail says why, and where the file is.
  TranscriptKept: {
    title: "errors.transcriptKeptTitle",
  },
  FilePostProcessFailed: {
    title: "errors.filePostProcessFailedTitle",
    explanation: (t) => t("errors.filePostProcessFailed"),
  },
};

export const noticeDisplay = (code: NoticeCode) => NOTICE_DISPLAY[code];
