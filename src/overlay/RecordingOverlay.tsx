import { listen } from "@tauri-apps/api/event";
import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import "./RecordingOverlay.css";
import { commands, events } from "@/bindings";
import type {
  Notice,
  NotesDestination,
  StreamPhase,
  StreamPhaseEvent,
  StreamSource,
  StreamTextEvent,
  StreamWorkKind,
} from "@/bindings";
import { NoticeBadgeIcon } from "@/components/icons/NoticeBadgeIcon";
import i18n, { syncLanguageFromSettings } from "@/i18n";
import { noticeDisplay } from "@/lib/notices";
import type { ModelStateEvent } from "@/lib/types/events";
import { getLanguageDirection } from "@/lib/utils/rtl";
import { overlayErrorKeys } from "@/shorthand/overlayError";
import { tailStart } from "@/shorthand/overlayTail";
import { FIT_IGNORE_ATTR, useOverlayFit } from "@/shorthand/useOverlayFit";

type OverlayState =
  | "recording"
  | "streaming"
  | "transcribing"
  | "processing"
  | "error"
  | "notice"
  | "live_notice";

const isNoticeState = (state: OverlayState) =>
  state === "notice" || state === "live_notice";

// Number of reactive bars in the waveform (the simple, smoothed style shared by
// every overlay form). Mic levels arrive as 16 FFT buckets; we take the first N.
const WAVE_BARS = 9;

const emptyStreamText = (source: StreamSource): StreamTextEvent => ({
  source,
  committed: "",
  tentative: "",
});

// Only call out a model load in the Live preview once it has run this long.
// Warm loads finish in well under this (~0.2s on Apple Silicon, ~1.5s on a
// Windows CPU backend), so the common case never flashes a loading notice while
// the user is speaking; cold loads can take 40s+.
const SLOW_MODEL_LOAD_MS = 2000;

// Matches the delay in `hide_recording_overlay`, so a notice can fade out.
const OVERLAY_FADE_MS = 300;

// 13px padding on each side, the 16px badge and its 7px gap.
const NOTICE_PILL_CHROME = 49;

const RecordingOverlay: React.FC = () => {
  const { t } = useTranslation();
  const [isVisible, setIsVisible] = useState(false);
  const [state, setState] = useState<OverlayState>("recording");
  const [errorLines, setErrorLines] = useState<string[]>([]);
  // `Stream::play()` returning does not mean hardware callbacks are flowing.
  // Stay visually in an arming state until the backend processes the first
  // actual microphone sample chunk.
  const [captureReady, setCaptureReady] = useState(false);
  // Recording starts while the model loads in the background. Say so, otherwise
  // a cold start looks like an empty Live preview that ignores speech, then a
  // hung "Transcribing..." spinner. Once recording stops, any in-flight load is
  // the wait, so the working label reflects it immediately; the Live notice
  // waits for the load to be slow so fast loads don't flash it mid-speech.
  const [modelLoading, setModelLoading] = useState(false);
  const [modelLoadSlow, setModelLoadSlow] = useState(false);
  const modelLoadTimerRef = useRef<ReturnType<typeof setTimeout>>();
  // Latched per Live session: once the loading notice has opened the panel, keep
  // it open after the load so it doesn't collapse and reopen when text arrives.
  const [loadNoticeShown, setLoadNoticeShown] = useState(false);
  const [levels, setLevels] = useState<number[]>(Array(WAVE_BARS).fill(0));
  const [micStreamText, setMicStreamText] = useState<StreamTextEvent>(() =>
    emptyStreamText("mic"),
  );
  const [systemStreamText, setSystemStreamText] = useState<StreamTextEvent>(
    () => emptyStreamText("system"),
  );
  const [phase, setPhase] = useState<StreamPhase>("listening");
  const [workKind, setWorkKind] = useState<StreamWorkKind>("transcribing");
  const [elapsed, setElapsed] = useState(0);
  // Bumped on each new streaming session so the Live card remounts fresh (replays
  // the pop-in, and never animates in from the previous panel's open size).
  const [session, setSession] = useState(0);
  // Overlay placement (top vs bottom of the screen). The Live panel grows downward
  // from a top overlay (oldest line under the pill) and upward from a bottom one.
  const [position, setPosition] = useState<"top" | "bottom">("bottom");
  // True once live text overflows the cap. A top overlay fades its top edge only
  // while overflowing, so the resting first line stays crisp flush under the pill.
  const [overflowing, setOverflowing] = useState(false);
  const [notice, setNotice] = useState<Notice | null>(null);
  // The Google Doc a meeting's notes are going to, while that meeting runs.
  const [notesDoc, setNotesDoc] = useState<NotesDestination | null>(null);
  // Live typing is sending text to the focused window (`shorthand::live_type`).
  const [liveTyping, setLiveTyping] = useState(false);
  const [noticeWidth, setNoticeWidth] = useState<number>();
  const noticeProbeRef = useRef<HTMLSpanElement>(null);
  const fadeTimerRef = useRef<ReturnType<typeof setTimeout>>();
  // Counts native shows, so the window is fitted again after each one resets it.
  const [showCount, setShowCount] = useState(0);
  const fitRef = useOverlayFit(showCount);

  // Where each lane's shown text starts in its committed text (see tailStart).
  const tailStartRef = useRef<Record<StreamSource, number>>({
    mic: 0,
    system: 0,
  });

  const smoothedLevelsRef = useRef<number[]>(Array(16).fill(0));
  // Live-text scroll-back: the text region "sticks" to the newest line while the
  // user is at the bottom; if they scroll up to read history, auto-follow pauses
  // until they scroll back down.
  const capRef = useRef<HTMLDivElement>(null);
  const pinnedRef = useRef(true);
  const direction = getLanguageDirection(i18n.language);

  useEffect(() => {
    const setupEventListeners = async () => {
      const unlistenNotice = await listen<Notice>("overlay-notice", (event) => {
        clearTimeout(fadeTimerRef.current);
        setNotice(event.payload);
      });

      const unlistenNotesDoc = await listen<NotesDestination | null>(
        "notes-destination-changed",
        (event) => setNotesDoc(event.payload),
      );

      const unlistenLiveType = await listen<boolean>(
        "live-type-state-changed",
        (event) => setLiveTyping(event.payload),
      );

      const unlistenShow = await listen("show-overlay", async (event) => {
        const overlayState = event.payload as OverlayState;
        clearTimeout(fadeTimerRef.current);
        if (!isNoticeState(overlayState)) setNotice(null);
        // Reset synchronously before settings I/O. A fast microphone can emit
        // recording-ready while the awaits below are in flight; resetting after
        // them would overwrite that event and leave the overlay stuck arming.
        if (overlayState === "recording" || overlayState === "streaming") {
          setCaptureReady(false);
          smoothedLevelsRef.current = Array(16).fill(0);
          setLevels(Array(WAVE_BARS).fill(0));
          tailStartRef.current = { mic: 0, system: 0 };
          setMicStreamText(emptyStreamText("mic"));
          setSystemStreamText(emptyStreamText("system"));
        }

        await syncLanguageFromSettings();
        // A meeting's doc can be chosen before this window was listening.
        try {
          setNotesDoc(await commands.getNotesDestination());
        } catch {
          // Keep whatever the last event said.
        }
        try {
          setLiveTyping(await commands.getLiveTypeActive());
        } catch {
          // Keep whatever the last event said.
        }
        // The Live panel flows downward from a top overlay and upward from a
        // bottom one; read the placement so the layout can flip to match.
        try {
          const settings = await commands.getAppSettings();
          if (settings.status === "ok") {
            setPosition(
              settings.data.overlay_position === "top" ? "top" : "bottom",
            );
          }
        } catch {
          // Keep the previous/default placement if settings can't be read.
        }
        setState(overlayState);
        if (overlayState === "streaming") {
          setPhase("listening");
          setWorkKind("transcribing");
          setElapsed(0);
          setLoadNoticeShown(false);
          setSession((s) => s + 1); // remount the card fresh for this session
        }
        setIsVisible(true);
        setShowCount((n) => n + 1);
      });

      const unlistenHide = await listen("hide-overlay", () => {
        setIsVisible(false);
        setCaptureReady(false);
        // A notice keeps rendering while it fades. Dropping the transcript here
        // stops a later notice from showing an old session's text.
        clearTimeout(fadeTimerRef.current);
        fadeTimerRef.current = setTimeout(() => {
          setNotice(null);
          setMicStreamText(emptyStreamText("mic"));
          setSystemStreamText(emptyStreamText("system"));
        }, OVERLAY_FADE_MS);
      });

      const unlistenReady = await listen("recording-ready", () => {
        setElapsed(0);
        setCaptureReady(true);
      });

      const unlistenLevel = await listen<number[]>("mic-level", (event) => {
        const newLevels = event.payload as number[];
        // Exponential smoothing across the 16 buckets, then take the first N
        // bars for the shared waveform.
        const smoothed = smoothedLevelsRef.current.map((prev, i) => {
          const target = newLevels[i] || 0;
          return prev * 0.7 + target * 0.3;
        });
        smoothedLevelsRef.current = smoothed;
        setLevels(smoothed.slice(0, WAVE_BARS));
      });

      const unlistenStream = await events.streamTextEvent.listen((event) => {
        const { source, committed, tentative } = event.payload;
        const start = tailStart(committed, tailStartRef.current[source]);
        tailStartRef.current[source] = start;
        const text = { source, committed: committed.slice(start), tentative };
        if (source === "mic") {
          setMicStreamText(text);
        } else {
          setSystemStreamText(text);
        }
      });

      const unlistenPhase = await events.streamPhaseEvent.listen((event) => {
        const payload: StreamPhaseEvent = event.payload;
        if (payload.source !== "mic") return;
        setPhase(payload.phase);
        if (payload.kind) setWorkKind(payload.kind);
      });

      const unlistenError = await listen<{ kind: string; saved: boolean }>(
        "overlay-error",
        (event) => {
          setErrorLines(
            overlayErrorKeys(event.payload.kind, event.payload.saved),
          );
        },
      );

      // The backend ends every `loading_started` with exactly one of completed
      // or failed, so only those end a load. Other events (e.g. `unloaded` from
      // the idle watcher) aren't ordered against an in-flight load and must not
      // clear it.
      const unlistenModel = await listen<ModelStateEvent>(
        "model-state-changed",
        (event) => {
          const type = event.payload.event_type;
          if (type === "loading_started") {
            clearTimeout(modelLoadTimerRef.current);
            setModelLoading(true);
            setModelLoadSlow(false);
            modelLoadTimerRef.current = setTimeout(
              () => setModelLoadSlow(true),
              SLOW_MODEL_LOAD_MS,
            );
          } else if (
            type === "loading_completed" ||
            type === "loading_failed"
          ) {
            clearTimeout(modelLoadTimerRef.current);
            setModelLoading(false);
            setModelLoadSlow(false);
          }
        },
      );

      return () => {
        unlistenNotice();
        unlistenNotesDoc();
        unlistenLiveType();
        unlistenShow();
        unlistenHide();
        unlistenReady();
        unlistenLevel();
        unlistenStream();
        unlistenPhase();
        unlistenError();
        unlistenModel();
        clearTimeout(modelLoadTimerRef.current);
        clearTimeout(fadeTimerRef.current);
      };
    };

    setupEventListeners();
  }, []);

  // Elapsed capture timer starts only once microphone samples are flowing.
  useEffect(() => {
    if (state !== "streaming" || !isVisible || !captureReady) return;
    const id = setInterval(() => setElapsed((e) => e + 1), 1000);
    return () => clearInterval(id);
  }, [state, isVisible, captureReady]);

  // Stick to the bottom as text streams in — but only while pinned, so a user who
  // has scrolled up to read history isn't yanked back down by the next chunk.
  useLayoutEffect(() => {
    const el = capRef.current;
    if (!el) return;
    // Fade the top edge only once text actually overflows the cap.
    setOverflowing(el.scrollHeight > el.clientHeight + 1);
    if (pinnedRef.current) el.scrollTop = el.scrollHeight;
  }, [micStreamText, systemStreamText]);

  // `session` re-runs this when a new Live session starts mid-load (e.g. a
  // retry during a cold load), since the reset doesn't change the other deps.
  useEffect(() => {
    if (modelLoadSlow && state === "streaming") setLoadNoticeShown(true);
  }, [modelLoadSlow, state, session]);

  // Each fresh streaming session starts pinned to the bottom, fade cleared.
  useEffect(() => {
    pinnedRef.current = true;
    setOverflowing(false);
  }, [session]);

  const shownNotice = notice && isNoticeState(state) ? notice : null;
  const noticeTitle = shownNotice
    ? t(noticeDisplay(shownNotice.code).title)
    : "";

  // CSS can't animate to an intrinsic width, so a notice pill gets a measured one.
  useLayoutEffect(() => {
    const probe = noticeProbeRef.current;
    if (!probe) return;
    setNoticeWidth(
      Math.ceil(probe.getBoundingClientRect().width) + NOTICE_PILL_CHROME,
    );
  }, [noticeTitle, isVisible]);

  if (!isVisible && !shownNotice) return null;

  // Re-pin when the user is within ~a line of the bottom; unpin otherwise.
  const handleStreamScroll = () => {
    const el = capRef.current;
    if (!el) return;
    pinnedRef.current = el.scrollHeight - el.scrollTop - el.clientHeight <= 16;
  };

  const fmtTime = (s: number) =>
    `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;

  const transcribingLabel = modelLoading
    ? t("overlay.loadingModel")
    : t("overlay.transcribing");

  // ---- Shared building blocks (one visual language for every overlay form) ----
  const waveform = (
    <div
      className={`swave ${captureReady ? "ready" : "arming"}`}
      {...{ [FIT_IGNORE_ATTR]: "" }}
    >
      {levels.map((v, i) => (
        <i
          key={i}
          style={{
            height: `${Math.max(3, Math.min(18, 3 + Math.pow(v, 0.7) * 15))}px`,
          }}
        />
      ))}
    </div>
  );

  const cancelBtn = (
    <button
      className="sx"
      aria-label={t("tray.cancel")}
      onClick={() => commands.cancelOperation()}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <path
          d="M4 4 L12 12 M12 4 L4 12"
          stroke="currentColor"
          strokeWidth="1.6"
          strokeLinecap="round"
        />
      </svg>
    </button>
  );

  // Where a meeting's notes are going: a small doc glyph beside the dot, plus
  // the doc's name once the Live panel is open. Opens the doc in the browser.
  const notesDocName = notesDoc?.name?.trim() || t("overlay.notesDoc.unnamed");
  const notesDocLink = notesDoc && (
    <button
      type="button"
      className="sdoc"
      title={t("overlay.notesDoc.open", { name: notesDocName })}
      aria-label={t("overlay.notesDoc.open", { name: notesDocName })}
      onClick={(event) => {
        event.stopPropagation();
        void commands.openNotesDestination();
      }}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <path
          d="M3 1.5h6.75L13 4.75v9.75H3z"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.3"
          strokeLinejoin="round"
        />
        <path
          d="M9.5 1.75V5h3.25"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.1"
          strokeLinejoin="round"
        />
        <path
          d="M5.5 8.25h5M5.5 11h5"
          stroke="currentColor"
          strokeWidth="1.3"
          strokeLinecap="round"
        />
      </svg>
      <span className="sdoc-name">{notesDocName}</span>
    </button>
  );

  // Either glyph puts a slot on each side of the centre item; see .has-glyph
  // and .smid in the CSS.
  const hasGlyph = notesDoc || liveTyping ? "has-glyph" : "";

  // Live typing is on (held, or tapped on): a keyboard glyph right of the
  // waveform, the same size as the doc glyph on its left.
  const liveTypingGlyph = liveTyping && (
    <span
      className="skbd"
      role="img"
      title={t("overlay.liveTyping.on")}
      aria-label={t("overlay.liveTyping.on")}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <rect
          x="1.5"
          y="4"
          width="13"
          height="8.5"
          rx="1.5"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.3"
        />
        <path
          d="M4 6.75h1M7.5 6.75h1M11 6.75h1M5 9.75h6"
          stroke="currentColor"
          strokeWidth="1.3"
          strokeLinecap="round"
        />
      </svg>
    </span>
  );

  // The centre item with the doc glyph on its left and the keyboard glyph on
  // its right. Both slots are there whenever either glyph is, each as wide as
  // the wider, so the centre item stays exactly centred.
  const flanked = (centre: React.ReactNode) =>
    hasGlyph ? (
      <div className="smid">
        <div className="smid-l">{notesDocLink}</div>
        {centre}
        <div className="smid-r">{liveTypingGlyph}</div>
      </div>
    ) : (
      centre
    );

  // dot (left) | waveform (center) | timer + cancel (right) — same structure for
  // pill & panel, so the Live morph is a pure width change.
  const listeningRow = (showTimer: boolean, showCancel: boolean) => (
    <div className="sbase">
      <div className="sbase-l">
        <span className={`sdot ${captureReady ? "ready" : "arming"}`} />
      </div>
      {flanked(waveform)}
      <div className="sbase-r">
        {showTimer && <span className="stimer">{fmtTime(elapsed)}</span>}
        {showCancel && cancelBtn}
      </div>
    </div>
  );

  // spinner (left) | label (center) | cancel (right) — same 3-zone grid as the
  // listening row, so the label is centered.
  const workingRow = (label: string, showCancel: boolean) => (
    <div className="sbase">
      <div className="sbase-l">
        <span className="sspinner" />
      </div>
      {flanked(<span className="swork-label">{label}</span>)}
      <div className="sbase-r">{showCancel && cancelBtn}</div>
    </div>
  );

  const noticeRow = (
    <div className="sbase snotice">
      <NoticeBadgeIcon className="nglyph" />
      <span className="nlabel">{noticeTitle}</span>
    </div>
  );
  const noticeProbe = shownNotice && (
    <span ref={noticeProbeRef} className="nlabel nprobe" aria-hidden="true">
      {noticeTitle}
    </span>
  );
  const noticeClass = shownNotice ? `cnotice level-${shownNotice.level}` : "";
  const dismissNotice = shownNotice
    ? () => commands.dismissOverlayNotice()
    : undefined;

  // ---- Live overlay: a pill that sculpts open into a panel ----
  const liveNotice = state === "live_notice" ? shownNotice : null;
  if (state === "streaming" || liveNotice) {
    const laneHasText = (text: StreamTextEvent) =>
      text.committed.length > 0 || text.tentative.length > 0;
    const micHasText = laneHasText(micStreamText);
    const systemHasText = laneHasText(systemStreamText);
    const hasText = micHasText || systemHasText;
    const working = !liveNotice && phase === "working";
    // A notice keeps the transcript; with none, the panel explains the notice.
    const noticeText =
      liveNotice && !hasText
        ? (noticeDisplay(liveNotice.code).explanation?.(t) ?? liveNotice.detail)
        : null;
    // While listening, a slow model load opens the panel with a notice where the
    // text would be, so speech that isn't transcribing yet doesn't look ignored.
    const loadingNotice = !liveNotice && modelLoadSlow && !working && !hasText;
    // Keep the panel open whenever there's text — even while finalizing — so the
    // transcript stays put under a working spinner instead of collapsing and
    // squishing the text mid-stream. Only fall back to the small working pill
    // when there was no text to preserve.
    const open = liveNotice
      ? hasText || !!noticeText
      : hasText || loadingNotice || (loadNoticeShown && !working);
    const collapsed = working && !hasText;

    return (
      <div dir={direction} className={`ov-stage ${position}`}>
        {noticeProbe}
        <div
          ref={fitRef}
          key={session}
          className={`scard ${open ? "open" : ""} ${collapsed ? "working" : ""} ${
            isVisible ? "" : "leaving"
          } ${hasGlyph} ${noticeClass}`}
          style={liveNotice && !open ? { width: noticeWidth } : undefined}
          onClick={dismissNotice}
        >
          <div className="stext">
            <div className="stext-clip">
              <div
                className={`stext-cap ${overflowing ? "overflowing" : ""} ${
                  systemHasText ? "dual-lane" : ""
                }`}
                ref={capRef}
                onScroll={handleStreamScroll}
              >
                {!systemHasText && (
                  <p>
                    {loadingNotice && (
                      <span className="sloading">
                        {t("overlay.loadingModel")}
                      </span>
                    )}
                    {noticeText && (
                      <span className="ndetail">{noticeText}</span>
                    )}
                    <span className="committed">
                      {micStreamText.committed
                        ? micStreamText.committed + " "
                        : ""}
                    </span>
                    <span className="tentative">{micStreamText.tentative}</span>
                    {/* Drop the blinking caret once finalizing — it's no longer
                        capturing, and a static spinner conveys the work. */}
                    {!working && !loadingNotice && !liveNotice && (
                      <span className="scaret" />
                    )}
                  </p>
                )}
                {systemHasText && micHasText && (
                  <div className="stream-lane mic-lane">
                    <span className="stream-lane-label">
                      {t("transcript.speakerMic")}
                    </span>
                    <p>
                      <span className="committed">
                        {micStreamText.committed
                          ? micStreamText.committed + " "
                          : ""}
                      </span>
                      <span className="tentative">
                        {micStreamText.tentative}
                      </span>
                      {!working && <span className="scaret" />}
                    </p>
                  </div>
                )}
                {systemHasText && (
                  <div className="stream-lane system-lane">
                    <span className="stream-lane-label">
                      {t("transcript.speakerSystem")}
                    </span>
                    <p>
                      <span className="committed">
                        {systemStreamText.committed
                          ? systemStreamText.committed + " "
                          : ""}
                      </span>
                      <span className="tentative">
                        {systemStreamText.tentative}
                      </span>
                      {!working && <span className="scaret" />}
                    </p>
                  </div>
                )}
              </div>
            </div>
          </div>
          {liveNotice
            ? noticeRow
            : working
              ? workingRow(
                  workKind === "polishing"
                    ? t("overlay.processing")
                    : transcribingLabel,
                  true,
                )
              : listeningRow(open, true)}
        </div>
      </div>
    );
  }

  // ---- Error: what failed and what to do. The backend hides it after a delay.
  if (state === "error") {
    const [message, ...details] = errorLines;
    return (
      <div dir={direction} className={`ov-stage ${position} ov-fade show`}>
        <div ref={fitRef} className="scard overlay-error" role="alert">
          <span className="overlay-error-dot" />
          <div className="overlay-error-lines">
            {message && (
              <span className="overlay-error-message">{t(message)}</span>
            )}
            {details.map((key) => (
              <span key={key} className="overlay-error-detail">
                {t(key)}
              </span>
            ))}
          </div>
        </div>
      </div>
    );
  }

  // ---- Minimal overlay: exactly one row at a time — waveform (recording), or a
  // spinner + label (transcribing / processing). Never both. The pill animates its
  // width between them; the cancel button is in both rows so it stays put.
  const working = state === "transcribing" || state === "processing";
  const workLabel =
    state === "processing" ? t("overlay.processing") : transcribingLabel;

  return (
    <div
      dir={direction}
      className={`ov-stage ${position} ov-fade ${isVisible ? "show" : ""}`}
    >
      {noticeProbe}
      <div
        ref={fitRef}
        className={`scard compact ${working && isVisible ? "cworking" : ""} ${hasGlyph} ${noticeClass}`}
        style={shownNotice ? { width: noticeWidth } : undefined}
        onClick={dismissNotice}
      >
        {shownNotice
          ? noticeRow
          : working
            ? workingRow(workLabel, true)
            : listeningRow(false, true)}
      </div>
    </div>
  );
};

export default RecordingOverlay;
