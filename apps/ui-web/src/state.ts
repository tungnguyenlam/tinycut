import { createEffect, createContext, createMemo, createSignal, useContext } from "solid-js";
import type {
  AudioRedactMode,
  AudioRedactRange,
  CorrectionKind,
  CutSpan,
  FeatureArea,
  GlossaryEntry,
  LabelCorrectionFeedback,
  MediaRef,
  ModelIntegrityReport,
  ModelInstallStatus,
  NormalizedBox,
  Project,
  ProjectWorkspaceState,
  RedactionKind,
  RedactionTrack,
  ShieldConfig,
  SpokenPiiOverride,
  Transcript,
  WhitelistedFaceInfo,
  WordTiming,
} from "./bindings";
import {
  DEMO_ASR_MODEL_VERSION,
  DEMO_GLOSSARY_SEEDS,
  DEMO_LLM_MODEL_VERSION,
  DEMO_SILENCE_SEEDS,
  DEMO_TRACK_SEEDS,
  DEMO_TRANSCRIPT_SEEDS,
  DEMO_WAVEFORM_PEAKS,
} from "./demoAnnotations";
import {
  defaultLightweightModels,
  buildAudioRedactionRanges,
  capitalizeTranscriptSegments,
  carryPiiMarksOnSplit,
  collectUnarmedSpokenPii,
  collectArmedSpokenPii,
  collectUnblurredShieldTracks,
  collectBlurredShieldTracks,
  dedupeTranscriptSegments,
  deleteTranscriptSegment,
  duplicateTranscriptSegment,
  findAdjacentShieldTrack,
  findAdjacentSpokenPiiSegment,
  formatHistoryJumpToast,
  formatHistoryToast,
  formatReplaceAllToast,
  frameToMs,
  insertSubtitleCueAtMs,
  moveTranscriptSegment,
  normalizeUndoLabel,
  planFillerCleanup,
  planHistoryJump,
  planSplitLineMerges,
  planSubtitleSearchReplacement,
  subtitleReplaceUndoLabel,
  RECOMMENDED_MIN_CUE_DURATION_MS,
  resolveLongSubtitleLines,
  resolveOverlappingSubtitles,
  resolveSpokenPii,
  resolveAutosaveNotice,
  resolveSaveSettle,
  guardBlocksAutomaticWrite,
  guardWritePausedNotice,
  blockedSwitchNotice,
  workspaceLoadGuardNotice,
  tidyCutSpans,
  totalEnabledCutMs,
  resolveTelemetryErasureNotice,
  resolveTooFastSubtitleDurations,
  resolveTooShortSubtitleDurations,
  resolvePreviewCacheClearNotice,
  describePreviewCacheUsage,
  type PreviewCacheUsageLike,
  toggleSpokenPiiMarker,
  resolveABLoopRegion,
  resolveSegmentPreview,
  resolveSessionRestore,
  resolveToastAction,
  safeFrameRate,
  setABLoopPoint,
  describeABLoopRegion,
  type ABLoopPoints,
  resolveZoomToFit,
  scrubPiiLocal,
  shiftAllTranscriptTimes,
  stepToastCountdown,
  toastTtlMs,
  TIMELINE_HEADER_WIDTH_PX,
  type SaveState,
  type ToastActionOffer,
} from "./domainExt";
import {
  applyThemeToDocument,
  applyUiTextScaleToDocument,
  commands,
  copyToClipboard,
  detectInitialIsLight,
  isTauriRuntime,
  loadWebStudioSettings,
  loadWebTelemetryOptIn,
  saveWebStudioSettings,
  saveWebTelemetryOptIn,
  type JobProgressPayload,
} from "./bridge";
import {
  EXPORT_FORMATS,
  createDefaultStudioSettings,
  getExportFormatInfo,
  normalizeStudioSettings,
  recordRecentCommandId,
  spokenPiiOptionsFromSettings,
  stepUiTextScaleWithReport,
  type ExportFormat,
  type ExportFormatInfo,
  type StudioSettings,
  type StudioTheme,
  type SubtitleStyleSettings,
  type UiTextScaleChange,
} from "./settings";

export {
  subtitleStyleBinding,
  SUBTITLE_STYLE_PRESETS,
  type SubtitleStylePreset,
  type SubtitleStyleSettings,
} from "./settings";

export {
  EXPORT_FORMATS,
  getExportFormatInfo,
  type ExportFormat,
  type ExportFormatInfo,
  type StudioSettings,
  type StudioTheme,
};

export type StudioMode = "subtitles" | "shield" | "glossary" | "media" | "settings";
export type TrackVerdict = "not_pii" | "whitelisted";
export type ToastSeverity = "info" | "success" | "warning" | "error";

export interface ToastItem {
  id: number;
  severity: ToastSeverity;
  message: string;
  /**
   * One-click reversal this toast offers when its message promises one
   * ("… Ctrl/⌘+Z to undo" → an Undo button). Resolved once at notify time,
   * when the stack depths were still known; absent for every other toast.
   */
  action?: ToastActionOffer;
}

export interface UndoSnapshot {
  /**
   * Short imperative name of the edit this step reverts ("Blur every privacy
   * track"), quoted back by the Undo / Redo toast and toolbar tooltip. Empty
   * only for a step whose caller had nothing to name.
   */
  label: string;
  transcript: Transcript;
  tracks: RedactionTrack[];
  trackVerdicts: Record<number, TrackVerdict>;
  beepedSegments: string[];
  cutSpans: CutSpan[];
  spokenPiiOverrides: Record<string, string | null>;
  manualTrackIds: number[];
}

export interface LabelCorrectionInput {
  feature: FeatureArea;
  correction: CorrectionKind;
  machine_label?: string | null;
  user_label?: string | null;
  machine_text?: string | null;
  user_text?: string | null;
  machine_bbox?: NormalizedBox | null;
  user_bbox?: NormalizedBox | null;
  machine_start_ms?: number | null;
  machine_end_ms?: number | null;
  user_start_ms?: number | null;
  user_end_ms?: number | null;
  model_version?: string | null;
  machine_confidence?: number | null;
}

export function newUuid(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return "xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx".replace(/[xy]/g, (c) => {
    const r = (Math.random() * 16) | 0;
    const v = c === "x" ? r : (r & 0x3) | 0x8;
    return v.toString(16);
  });
}

// ============================================================================
// Rich Composite Demo Data (backed by demo/tinycut_demo.mp4)
// ============================================================================

export const DEMO_MEDIA_PATH = "/tinycut_demo.mp4";

export function sampleMedia(path: string): MediaRef {
  return {
    id: newUuid(),
    path,
    duration_ms: 45_067,
    width: 1280,
    height: 720,
    fps: 30.0,
  };
}

export function sampleProject(): Project {
  return {
    id: newUuid(),
    title: "tinycut_demo",
    media: sampleMedia(DEMO_MEDIA_PATH),
    is_nda_private: true,
    inference_mode: "local",
    locale: "en-US",
    content_domain: "street_vlog",
  };
}

export function sampleGlossary(): GlossaryEntry[] {
  return DEMO_GLOSSARY_SEEDS.map((e) => ({ ...e }));
}

/**
 * Synthesizes demo word timings by spreading a line's tokens evenly across its
 * span, so the demo transcript exercises the karaoke word highlight in the
 * subtitle burn-in preview. Real projects carry ASR word timings instead.
 */
function demoWordTimings(text: string, startMs: number, endMs: number): WordTiming[] {
  const tokens = text.trim().split(/\s+/).filter(Boolean);
  if (tokens.length === 0) return [];
  const per = Math.max(0, endMs - startMs) / tokens.length;
  return tokens.map((tok, i) => ({
    word: tok,
    start_ms: Math.round(startMs + i * per),
    end_ms: Math.round(startMs + (i + 1) * per),
    confidence: 0.95,
  }));
}

export function sampleTranscript(): Transcript {
  return {
    locale: "en-US",
    asr_model_version: DEMO_ASR_MODEL_VERSION,
    llm_model_version: DEMO_LLM_MODEL_VERSION,
    segments: DEMO_TRANSCRIPT_SEEDS.map((s) => ({
      id: newUuid(),
      start_ms: s.start_ms,
      end_ms: s.end_ms,
      raw_asr: s.raw_asr,
      llm_draft: s.llm_draft,
      text: s.text,
      speaker: s.speaker,
      words: demoWordTimings(s.text, s.start_ms, s.end_ms),
    })),
  };
}

/** 30fps * 45.021s = 1350 frames; real YuNet + SFace + RT-DETRv2 + PP-OCR + ByteTrack output */
export function sampleTracks(): RedactionTrack[] {
  return DEMO_TRACK_SEEDS.map((t) => ({
    ...t,
    keyframes: t.keyframes.map((kf) => ({
      frame_index: kf.frame_index,
      bbox: { ...kf.bbox },
      confidence: kf.confidence,
    })),
  }));
}

/** Short human label for a redaction track kind, used by the shield flag-nav toast. */
function shieldTrackKindLabel(kind: RedactionKind): string {
  switch (kind) {
    case "license_plate":
      return "license-plate";
    case "face":
      return "face";
    case "screen_pii":
      return "screen-PII";
    case "qr_code":
      return "QR-code";
  }
}

export function sampleTrackVerdicts(tracks: RedactionTrack[]): Record<number, TrackVerdict> {
  const verdicts: Record<number, TrackVerdict> = {};
  for (const t of tracks) {
    if (t.whitelisted) {
      verdicts[t.track_id] = "whitelisted";
    }
  }
  return verdicts;
}

export function sampleSilences(): CutSpan[] {
  return DEMO_SILENCE_SEEDS.map((c) => ({ ...c }));
}

export function sampleWaveformPeaks(): number[] {
  return [...DEMO_WAVEFORM_PEAKS];
}

// ============================================================================
// Reactive Studio State Store
// ============================================================================

export function createStudioState() {
  const demoProject = sampleProject();
  const demoTranscript = sampleTranscript();
  const demoTracks = sampleTracks();
  const firstSeg = demoTranscript.segments[0]?.id ?? null;

  const initialTheme: StudioTheme = detectInitialIsLight() ? "light" : "dark";
  applyThemeToDocument(initialTheme === "light", false);
  const initialSettings = loadWebStudioSettings();

  // Persisted Comprehensive Studio Settings
  const [settings, setSettings] = createSignal<StudioSettings>(initialSettings);

  // Interface text size. Applied synchronously here so a restored "Large"
  // workspace never flashes default-sized type on the first paint, and again
  // from an effect so changing the setting in the sheet previews live instead
  // of only taking effect after a restart. Every settings writer (updateSettings,
  // resetAllSettings, refreshStudioSettings, setLastProjectId) flows through the
  // same signal, so none of them can leave the document out of sync.
  applyUiTextScaleToDocument(initialSettings.uiTextScale);
  createEffect(() => {
    applyUiTextScaleToDocument(settings().uiTextScale);
  });

  // Active Project & Media
  const [project, setProject] = createSignal<Project>({
    ...demoProject,
    is_nda_private: initialSettings.defaultNdaPrivate || demoProject.is_nda_private,
    locale: initialSettings.defaultLocale || demoProject.locale,
  });
  const [recentProjects, setRecentProjects] = createSignal<Project[]>([demoProject]);
  const [isDemoMedia, setIsDemoMedia] = createSignal<boolean>(true);
  const [videoReady, setVideoReady] = createSignal<boolean>(false);
  const [dirty, setDirtyRaw] = createSignal<boolean>(false);

  // --- Save state & autosave recovery -------------------------------------
  // A failed SQLite write used to be swallowed: `dirty` stayed true, and the
  // debounced autosave effect in App.tsx tracked `dirty`, so it never re-ran and
  // autosave stayed dead for the rest of the session after one transient error.
  // The generation counter, the leading-edge latch, and the retry ladder below
  // fix both halves — and keep an edit that lands mid-write from being reported
  // as saved.
  const [saveState, setSaveState] = createSignal<SaveState>("saved");
  const [saveGeneration, setSaveGeneration] = createSignal<number>(0);
  const [saveFailures, setSaveFailures] = createSignal<number>(0);
  const [saveRetryInMs, setSaveRetryInMs] = createSignal<number | null>(null);
  const [saveError, setSaveError] = createSignal<string | null>(null);
  const [lastSavedAt, setLastSavedAt] = createSignal<number | null>(null);
  // --- Workspace load guard -------------------------------------------------
  // When a project's stored workspace fails to load on open (corrupt row,
  // transient store error), the Studio opens an empty workspace but keeps the
  // stored copy safe: automatic writes (debounced autosave, failed-save
  // retries, the project-switch flush) refuse to overwrite that row until a
  // manual save replaces it on purpose. Holds the guarded project's title.
  const [workspaceGuard, setWorkspaceGuard] = createSignal<string | null>(null);
  let guardPausedNotified = false;
  let saveRetryTimer: number | null = null;
  let autosaveTimer: number | null = null;

  function cancelSaveRetry(): void {
    if (saveRetryTimer !== null) {
      window.clearTimeout(saveRetryTimer);
      saveRetryTimer = null;
    }
    setSaveRetryInMs(null);
  }

  function cancelAutosave(): void {
    if (autosaveTimer !== null) {
      window.clearTimeout(autosaveTimer);
      autosaveTimer = null;
    }
  }

  /**
   * Arms the debounced autosave. Latched: while a write is already pending the
   * call is a no-op, so a burst of edits cannot keep pushing the save further
   * away — the first edit of the burst decides when it lands.
   */
  function scheduleAutosave(): void {
    if (autosaveTimer !== null) return;
    if (!settings().autoSaveWorkspace) return;
    if (isDemoMedia()) return;
    autosaveTimer = window.setTimeout(() => {
      autosaveTimer = null;
      void persistWorkspaceNow(true);
    }, settings().autoSaveDelayMs);
  }

  function scheduleSaveRetry(delayMs: number): void {
    cancelSaveRetry();
    setSaveRetryInMs(delayMs);
    saveRetryTimer = window.setTimeout(() => {
      saveRetryTimer = null;
      setSaveRetryInMs(null);
      void persistWorkspaceNow(true);
    }, delayMs);
  }

  /** Marks the workspace edited and re-arms the autosave debounce. */
  function markDirty(): void {
    setSaveGeneration((g) => g + 1);
    // A fresh edit supersedes any pending retry; the next attempt restarts the
    // backoff ladder from the first failure.
    cancelSaveRetry();
    // Never downgrade an in-flight write to "unsaved": it settles either way.
    if (saveState() !== "saving") setSaveState("unsaved");
    setDirtyRaw(true);
    scheduleAutosave();
  }

  /**
   * Public dirty setter kept for callers that flag a manual edit. `true` routes
   * through `markDirty` so the edit is counted in the save generation; `false`
   * clears the flag together with every autosave failure breadcrumb.
   */
  function setDirty(next: boolean): void {
    if (next) markDirty();
    else resetSaveState();
  }

  /** Clears the unsaved flag and every autosave failure breadcrumb. */
  function resetSaveState(): void {
    cancelSaveRetry();
    cancelAutosave();
    // Bumping (not zeroing) the generation retires any write still in flight
    // from the previous project.
    setSaveGeneration((g) => g + 1);
    setSaveFailures(0);
    setSaveError(null);
    setLastSavedAt(null);
    setSaveState("saved");
    setDirtyRaw(false);
  }

  const [previewProxyPath, setPreviewProxyPath] = createSignal<string | null>(null);
  const [waveformPeaks, setWaveformPeaks] = createSignal<number[] | null>(
    sampleWaveformPeaks()
  );

  // Playback & Selection
  const [currentMs, setCurrentMs] = createSignal<number>(1_200);
  const [playing, setPlaying] = createSignal<boolean>(false);
  const [playbackRate, setPlaybackRate] = createSignal<number>(
    initialSettings.defaultPlaybackRate
  );
  // Loop playback: wrap the playhead back to the start instead of stopping at the end.
  const [loopPlayback, setLoopPlayback] = createSignal<boolean>(false);
  // A/B loop review points (`{` / `}`): a passage the playhead keeps repeating,
  // independent of whole-timeline loop playback.
  const [loopPointAMs, setLoopPointAMs] = createSignal<number | null>(null);
  const [loopPointBMs, setLoopPointBMs] = createSignal<number | null>(null);
  const abLoopRegion = createMemo(() =>
    resolveABLoopRegion(
      { aMs: loopPointAMs(), bMs: loopPointBMs() },
      project().media.duration_ms
    )
  );

  /** Places the A or B loop point at the playhead and toasts the outcome. */
  function setABLoopPointAtPlayhead(which: "a" | "b"): void {
    const prev: ABLoopPoints = { aMs: loopPointAMs(), bMs: loopPointBMs() };
    const next = setABLoopPoint(prev, currentMs(), which);
    setLoopPointAMs(next.aMs);
    setLoopPointBMs(next.bMs);
    const region = resolveABLoopRegion(
      next,
      project().media.duration_ms
    );
    if (region === null) {
      notify(
        "info",
        which === "a"
          ? `Loop point A set \u2014 press } to set point B`
          : `Loop point B set \u2014 press { to set point A`
      );
      return;
    }
    notify(
      "info",
      `A/B loop armed: ${describeABLoopRegion(region)} \u2014 playback repeats the passage`
    );
  }

  /** Drops both A/B loop points (palette command, chip \u00d7, project switch). */
  function clearABLoop(): void {
    if (loopPointAMs() === null && loopPointBMs() === null) return;
    setLoopPointAMs(null);
    setLoopPointBMs(null);
    notify("info", "A/B loop cleared");
  }
  // Manual preview mute (V key / transport button), independent of the
  // Spoken PII auto-mute that fires at beeped segments.
  const [previewMuted, setPreviewMuted] = createSignal<boolean>(false);
  // Preview volume (0..1), persisted in the settings blob so the level you
  // last mixed at is the level the next session opens at. Mute (V) stays an
  // independent toggle — this only sets the level unmuted playback returns to.
  function setPreviewVolume(volume: number): void {
    const clamped = Math.max(
      0,
      Math.min(1, Number.isFinite(volume) ? volume : 1)
    );
    if (Math.abs(settings().previewVolume - clamped) < 0.005) return;
    updateSettings((prev) => ({ ...prev, previewVolume: clamped }));
  }
  const [selectedSegmentId, setSelectedSegmentId] = createSignal<string | null>(firstSeg);
  // Non-null while an NLE-style "preview selected subtitle" run is armed:
  // playback auto-stops when the playhead reaches this timestamp. Any manual
  // seek (seekMs) disarms it.
  const [segmentPreviewEndMs, setSegmentPreviewEndMs] = createSignal<number | null>(null);
  const [selectedTrackId, setSelectedTrackId] = createSignal<number | null>(
    demoTracks[0]?.track_id ?? null
  );

  // Workspace Mode & UI Panels
  const [mode, setRawMode] = createSignal<StudioMode>("subtitles");
  const [lastEditorMode, setLastEditorMode] = createSignal<Exclude<StudioMode, "settings">>("subtitles");
  function setMode(next: StudioMode): void {
    if (next !== "settings") {
      setLastEditorMode(next);
    }
    setRawMode(next);
  }
  const [theme, setTheme] = createSignal<StudioTheme>(initialTheme);
  const [showExportDrawer, setShowExportDrawer] = createSignal<boolean>(false);
  const [showProjectMenu, setShowProjectMenu] = createSignal<boolean>(false);
  const [showPrivacyMenu, setShowPrivacyMenu] = createSignal<boolean>(false);
  const [showViewMenu, setShowViewMenu] = createSignal<boolean>(false);
  const [showShortcutsModal, setShowShortcutsModal] = createSignal<boolean>(false);
  const [showCommandPalette, setShowCommandPalette] = createSignal<boolean>(false);
  const [showRetimeSheet, setShowRetimeSheet] = createSignal<boolean>(false);
  const [showSubtitleReplace, setShowSubtitleReplace] =
    createSignal<boolean>(false);
  const [showHistorySheet, setShowHistorySheet] = createSignal<boolean>(false);
  const [editingText, setEditingText] = createSignal<boolean>(false);

  // Subtitles, Glossary & Smart Auto-Cut
  const [transcript, setTranscript] = createSignal<Transcript>(demoTranscript);
  const [showDiffs, setShowDiffs] = createSignal<boolean>(initialSettings.defaultShowDiffs);
  const [showSubtitlesOverlay, setShowSubtitlesOverlay] = createSignal<boolean>(
    initialSettings.defaultShowSubtitlesOverlay
  );
  const [subFilter, setSubFilter] = createSignal<string>("");
  const [subOnlyPii, setSubOnlyPii] = createSignal<boolean>(false);
  const [glossary, setGlossary] = createSignal<GlossaryEntry[]>(sampleGlossary());
  const [beepedSegments, setBeepedSegments] = createSignal<Set<string>>(new Set());
  const [spokenPiiOverrides, setSpokenPiiOverrides] = createSignal<
    Record<string, string | null>
  >({});
  const [audioRedactMode, setAudioRedactMode] = createSignal<AudioRedactMode>(
    initialSettings.defaultAudioRedactMode
  );
  const [cutSpans, setCutSpans] = createSignal<CutSpan[]>([]);
  const [selectedCutIndex, setSelectedCutIndex] = createSignal<number | null>(null);
  const [skipCutsOnPlayback, setSkipCutsOnPlayback] = createSignal<boolean>(
    initialSettings.defaultSkipCutsOnPlayback
  );

  // Per-Feature Manual Edit Modes (for correcting missing or false machine labels)
  const [subtitlesManualEdit, setSubtitlesManualEdit] = createSignal<boolean>(false);
  const [shieldManualEdit, setShieldManualEdit] = createSignal<boolean>(false);
  const [autoCutManualEdit, setAutoCutManualEdit] = createSignal<boolean>(false);
  const [glossaryManualEdit, setGlossaryManualEdit] = createSignal<boolean>(false);

  // Timeline View
  const [timelineZoom, setTimelineZoom] = createSignal<number>(
    initialSettings.defaultTimelineZoom
  );
  const [timelineSnap, setTimelineSnap] = createSignal<boolean>(
    initialSettings.defaultTimelineSnap
  );

  // Privacy Shield
  const [shieldCfg, setShieldCfg] = createSignal<ShieldConfig>({
    ...initialSettings.defaultShieldConfig,
  });
  const [tracks, setTracks] = createSignal<RedactionTrack[]>(demoTracks);
  const [trackVerdicts, setTrackVerdicts] = createSignal<Record<number, TrackVerdict>>(
    sampleTrackVerdicts(demoTracks)
  );
  const [whitelistedFaces, setWhitelistedFaces] = createSignal<WhitelistedFaceInfo[]>([]);
  const [manualTrackIds, setManualTrackIds] = createSignal<Set<number>>(new Set());
  const [drawingMaskKind, setDrawingMaskKind] = createSignal<RedactionKind | null>(null);
  const [showMasks, setShowMasks] = createSignal<boolean>(initialSettings.defaultShowMasks);
  const [showZeroLeakMargin, setShowZeroLeakMargin] = createSignal<boolean>(
    initialSettings.defaultShowZeroLeakMargin
  );
  const [optInTelemetry, setOptInTelemetry] = createSignal<boolean>(
    isTauriRuntime() ? false : loadWebTelemetryOptIn()
  );
  const [pendingFeedbackCount, setPendingFeedbackCount] = createSignal<number>(0);
  const [recentFeedback, setRecentFeedback] = createSignal<LabelCorrectionFeedback[]>([]);

  // Export Drawer
  const [exportFormat, setExportFormat] = createSignal<ExportFormat>(
    initialSettings.defaultExportFormat
  );
  const [exportStripFillers, setExportStripFillers] = createSignal<boolean>(
    initialSettings.defaultExportStripFillers
  );
  const [exportIncludeSpeaker, setExportIncludeSpeaker] = createSignal<boolean>(
    initialSettings.defaultExportIncludeSpeaker
  );
  const [exportApplyCuts, setExportApplyCuts] = createSignal<boolean>(
    initialSettings.defaultExportApplyCuts
  );
  const [exportMaxChars, setExportMaxChars] = createSignal<number>(
    initialSettings.defaultExportMaxChars
  );
  const [subtitleStyle, setSubtitleStyle] = createSignal<SubtitleStyleSettings>(
    { ...initialSettings.subtitleStyle }
  );
  const [exportCopied, setExportCopied] = createSignal<boolean>(false);

  // Local Lightweight Models
  const [models, setModels] = createSignal<ModelInstallStatus[]>(
    defaultLightweightModels().map((spec) => ({
      spec,
      installed: false,
      local_path: null,
      bytes_on_disk: 0,
    }))
  );
  // Digest sweep results, keyed by task. Empty until the user runs "Verify integrity".
  const [modelIntegrity, setModelIntegrity] = createSignal<
    Record<string, ModelIntegrityReport>
  >({});

  // Preview proxy cache disk footprint (desktop only; null until the first read).
  const [previewCacheUsage, setPreviewCacheUsage] = createSignal<PreviewCacheUsageLike | null>(
    null
  );

  // Status, Jobs, Progress & Toasts
  const [seekNonce, setSeekNonce] = createSignal<number>(0);
  const [busyJob, setBusyJob] = createSignal<string | null>(null);
  const [jobProgress, setJobProgress] = createSignal<JobProgressPayload | null>(null);
  const [statusMsg, setStatusMsg] = createSignal<[ToastSeverity, string]>([
    "success",
    "Ready — 100% local & offline (TinyCut Demo)",
  ]);
  const [toasts, setToasts] = createSignal<ToastItem[]>([]);
  let nextToastId = 1;

  // Auto-dismiss is paused while the pointer rests on a toast or one of its
  // controls has keyboard focus, so a long error is not yanked away mid-read.
  // Holds are tracked per toast id (a Set, not a bool) so moving between two
  // stacked toasts never flickers the countdown back on, and a toast that
  // leaves the stack releases its hold with it.
  const heldToastIds = new Set<number>();
  // The live countdown lives here, not on the reactive list: a toast's item
  // keeps its identity until it is added or removed, so draining a countdown
  // never rebuilds the toast DOM (which would restart its entrance animation
  // and drop focus). `toastRemainingMs` exposes it for inspection.
  const toastRemaining = new Map<number, number>();
  const [toastPaused, setToastPaused] = createSignal(false);
  let toastTicker: number | null = null;
  let lastTickAt = 0;

  function stopToastTicker(): void {
    if (toastTicker !== null) {
      window.clearInterval(toastTicker);
      toastTicker = null;
    }
  }

  /** Remaining auto-dismiss time for a toast, in ms (0 once it is gone). */
  function toastRemainingMs(id: number): number {
    return toastRemaining.get(id) ?? 0;
  }

  /** Drop a toast's countdown and hold state; used whenever it leaves the stack. */
  function forgetToast(id: number): void {
    toastRemaining.delete(id);
    heldToastIds.delete(id);
  }

  // A single 250 ms ticker drains every toast's countdown. It keeps ticking
  // while paused (refreshing `lastTickAt`) so the paused gap is never charged
  // against the countdown on resume, and it stops itself once the stack empties.
  function ensureToastTicker(): void {
    if (toastTicker !== null) return;
    lastTickAt = Date.now();
    toastTicker = window.setInterval(() => {
      const now = Date.now();
      const dt = Math.max(0, now - lastTickAt);
      lastTickAt = now;
      // Frozen while held: keep `lastTickAt` fresh so the paused gap is not
      // charged on resume, and leave every countdown untouched.
      if (toastPaused()) return;
      const current = toasts();
      const entries = current.map((t) => ({ id: t.id, remainingMs: toastRemainingMs(t.id) }));
      const next = stepToastCountdown(entries, dt, false);
      const nextIds = new Set(next.map((e) => e.id));
      const elapsed = entries.filter((e) => !nextIds.has(e.id)).map((e) => e.id);
      for (const e of next) toastRemaining.set(e.id, e.remainingMs);
      if (elapsed.length === 0) return;
      for (const id of elapsed) forgetToast(id);
      setToasts((prev) => prev.filter((t) => !elapsed.includes(t.id)));
      setToastPaused(heldToastIds.size > 0);
      if (toasts().length === 0) stopToastTicker();
    }, 250);
  }

  function holdToast(id: number): void {
    if (heldToastIds.has(id)) return;
    heldToastIds.add(id);
    setToastPaused(true);
  }

  function releaseToast(id: number): void {
    if (!heldToastIds.delete(id)) return;
    setToastPaused(heldToastIds.size > 0);
  }

  function clearBusyJob(): void {
    setBusyJob(null);
    setJobProgress(null);
  }

  // Undo / Redo History
  const [undoStack, setUndoStack] = createSignal<UndoSnapshot[]>([]);
  const [redoStack, setRedoStack] = createSignal<UndoSnapshot[]>([]);

  function snapshot(label = ""): UndoSnapshot {
    return {
      label: normalizeUndoLabel(label),
      transcript: structuredClone(transcript()),
      tracks: structuredClone(tracks()),
      trackVerdicts: { ...trackVerdicts() },
      beepedSegments: Array.from(beepedSegments()),
      cutSpans: structuredClone(cutSpans()),
      spokenPiiOverrides: { ...spokenPiiOverrides() },
      manualTrackIds: Array.from(manualTrackIds()),
    };
  }

  /**
   * Snapshots the workspace before an edit and names the step, so Undo can say
   * what it is about to revert instead of the anonymous "last edit".
   */
  function pushUndo(label = ""): void {
    const snap = snapshot(label);
    setUndoStack((prev) => {
      const next = [...prev, snap];
      return next.length > 50 ? next.slice(next.length - 50) : next;
    });
    setRedoStack([]);
    markDirty();
  }

  /**
   * Loads one recorded workspace back into the live signals. Shared by undo,
   * redo and the history panel's jump, so no path can restore a transcript and
   * forget the shield tracks (or the other way round).
   */
  function applySnapshot(snap: UndoSnapshot): void {
    setTranscript(snap.transcript);
    setTracks(snap.tracks);
    setTrackVerdicts(snap.trackVerdicts);
    setBeepedSegments(new Set(snap.beepedSegments));
    setCutSpans(snap.cutSpans);
    setSpokenPiiOverrides(snap.spokenPiiOverrides);
    setManualTrackIds(new Set(snap.manualTrackIds));
    setSelectedCutIndex(null);
  }

  function undo(): void {
    const stack = undoStack();
    if (stack.length === 0) return;
    const prev = stack[stack.length - 1];
    setUndoStack(stack.slice(0, -1));
    // The counterpart redo entry keeps the same name: redoing re-applies that
    // very action, so both directions announce it identically.
    setRedoStack((r) => [...r, snapshot(prev.label)]);
    applySnapshot(prev);
    markDirty();
    notify("info", formatHistoryToast("undo", prev.label));
  }

  function redo(): void {
    const stack = redoStack();
    if (stack.length === 0) return;
    const next = stack[stack.length - 1];
    setRedoStack(stack.slice(0, -1));
    // Undoing a redo reverts the action the redo re-applied, so carry its name.
    setUndoStack((u) => [...u, snapshot(next.label)]);
    applySnapshot(next);
    markDirty();
    notify("info", formatHistoryToast("redo", next.label));
  }

  /**
   * Moves the workspace to a recorded point in the edit history in one move.
   *
   * `target` is a pointer: `0` is the live workspace, `k` is `k` undos back, and
   * a target past the current point steps forward through the redo stack. Every
   * state the jump walks over is parked on the stack it belongs to, so a jump is
   * never destructive — it is the same set of states `Ctrl/⌘+Z` / `Ctrl/⌘+Shift+Z`
   * would walk through, arrived at in one click. Returns `false` when the request
   * lands where the workspace already is.
   */
  function jumpHistory(target: number): boolean {
    const plan = planHistoryJump<UndoSnapshot>({
      undoStack: undoStack().map((snap) => ({ label: snap.label, state: snap })),
      redoStack: redoStack().map((snap) => ({ label: snap.label, state: snap })),
      currentState: snapshot(),
      target,
    });
    if (!plan) return false;
    // The plan owns the names: a snapshot's own label records the action it was
    // taken *for*, which is not the action a jump re-labels it as, so the
    // stack entries are rebuilt with the label the jump landed on. That keeps
    // the toolbar tooltip and the panel row in agreement with the toast.
    setUndoStack(plan.undoStack.map((rec) => ({ ...rec.state, label: rec.label })));
    setRedoStack(plan.redoStack.map((rec) => ({ ...rec.state, label: rec.label })));
    applySnapshot(plan.restore);
    markDirty();
    notify("info", formatHistoryJumpToast(plan.stepsMoved, plan.landedLabel));
    return true;
  }

  function notify(
    severity: ToastSeverity,
    message: string,
    customAction?: ToastActionOffer
  ): void {
    setStatusMsg([severity, message]);
    if (!settings().enableToastNotifications) return;
    const id = nextToastId++;
    toastRemaining.set(id, toastTtlMs(severity));
    // A toast that quotes a reversal gesture carries a button for it, so the
    // promise in the text and the control on screen can never disagree; the
    // depths are read now because a click may land after later edits. A caller
    // may also hand in a custom action (e.g. restoring a deleted project) that
    // runs its own reversal instead of the history stacks.
    const action =
      customAction ??
      resolveToastAction(message, undoStack().length, redoStack().length);
    setToasts((prev) => {
      const next = [...prev, { id, severity, message, ...(action ? { action } : {}) }];
      // Keep at most the newest 3; drop the countdown and hold state for any
      // that fall off the end so nothing lingers for a toast no longer shown.
      const kept = next.length > 3 ? next.slice(next.length - 3) : next;
      for (const t of next) {
        if (!kept.some((k) => k.id === t.id)) forgetToast(t.id);
      }
      return kept;
    });
    // Auto-dismiss so toasts never pile up over the workspace; the countdown
    // freezes while a toast is hovered or focused (see holdToast / stepToastCountdown).
    ensureToastTicker();
  }

  function applySettingsToLiveSession(s: StudioSettings): void {
    setPlaybackRate(s.defaultPlaybackRate);
    setShowDiffs(s.defaultShowDiffs);
    setShowMasks(s.defaultShowMasks);
    setShowZeroLeakMargin(s.defaultShowZeroLeakMargin);
    setShowSubtitlesOverlay(s.defaultShowSubtitlesOverlay);
    setAudioRedactMode(s.defaultAudioRedactMode);
    setSkipCutsOnPlayback(s.defaultSkipCutsOnPlayback);
    setTimelineZoom(s.defaultTimelineZoom);
    setTimelineSnap(s.defaultTimelineSnap);
    setShieldCfg({ ...s.defaultShieldConfig });
    setExportFormat(s.defaultExportFormat);
    setExportStripFillers(s.defaultExportStripFillers);
    setExportIncludeSpeaker(s.defaultExportIncludeSpeaker);
    setExportApplyCuts(s.defaultExportApplyCuts);
    setExportMaxChars(s.defaultExportMaxChars);
    setSubtitleStyle({ ...s.subtitleStyle });
    if (s.disableCloudBoostGlobally && project().inference_mode === "cloud_boost") {
      const updated = { ...project(), inference_mode: "local" as const };
      setProject(updated);
      if (isTauriRuntime() && !isDemoMedia()) {
        void commands.saveProject(updated).catch(() => {});
      }
    }
  }

  /**
   * Records the resume-session pointer without touching any live session state,
   * so switching projects never trips the Cloud Boost kill-switch side effect that
   * `updateSettings` owns. Passing null (demo workspace) clears the pointer.
   */
  function setLastProjectId(projectId: string | null): void {
    if (settings().lastProjectId === projectId) return;
    const next = normalizeStudioSettings({
      ...settings(),
      lastProjectId: projectId,
    });
    setSettings(next);
    saveWebStudioSettings(next);
    if (isTauriRuntime()) {
      void commands.saveStudioSettings(JSON.stringify(next)).catch(() => {});
    }
  }

  /**
   * Reopens the project the user was last editing so a restart lands back in that
   * workspace (transcript, cuts, shield tracks) instead of the demo. A stale or
   * deleted pointer falls back to the demo with a short explanation.
   */
  async function restoreLastSession(libraryReady: boolean): Promise<void> {
    const s = settings();
    const decision = resolveSessionRestore({
      restoreEnabled: s.restoreLastSession,
      lastProjectId: s.lastProjectId,
      knownProjects: recentProjects().map((p) => ({
        id: p.id,
        title: p.title,
        mediaPath: p.media.path,
      })),
      demoMediaPath: DEMO_MEDIA_PATH,
      desktop: isTauriRuntime(),
      libraryReady,
    });
    if (decision.reason !== "restored" || !decision.projectId) {
      // A pointer to a project the library no longer knows about is reported once
      // and then dropped, so a deleted project cannot nag on every launch.
      if (decision.reason === "session-gone") setLastProjectId(null);
      if (decision.message) notify("info", decision.message);
      return;
    }
    const proj = recentProjects().find((p) => p.id === decision.projectId);
    if (!proj) return;
    try {
      const restoredWorkspace = await loadProjectWorkspace(proj);
      notify(
        "success",
        restoredWorkspace
          ? `Resumed “${proj.title}” — transcript, cuts, and shield tracks restored from your last session`
          : (decision.message ?? `Resumed ${proj.title}`)
      );
    } catch (e) {
      // Media may be offline or unreadable; the demo workspace stays usable.
      notify("warning", `Could not resume ${proj.title}: ${String(e)}`);
    }
  }

  /**
   * Records that a command palette entry just ran, so the next time the palette
   * opens it can offer the command in a "Recent" section instead of hiding it
   * behind a search. Like `setLastProjectId`, it persists the settings blob
   * without replaying `updateSettings`' Cloud Boost kill-switch side effect.
   */
  function recordCommandUsage(commandId: string): void {
    const trimmed = commandId.trim();
    if (trimmed.length === 0) return;
    const prev = settings();
    const nextIds = recordRecentCommandId(prev.recentCommandIds, trimmed);
    if (nextIds.length === prev.recentCommandIds.length && nextIds.every((id, i) => id === prev.recentCommandIds[i])) {
      return;
    }
    const next = normalizeStudioSettings({ ...prev, recentCommandIds: nextIds });
    setSettings(next);
    saveWebStudioSettings(next);
    if (isTauriRuntime()) {
      void commands.saveStudioSettings(JSON.stringify(next)).catch(() => {});
    }
  }

  function updateSettings(
    updater: Partial<StudioSettings> | ((prev: StudioSettings) => StudioSettings)
  ): void {
    const prev = settings();
    const rawNext =
      typeof updater === "function" ? updater(prev) : { ...prev, ...updater };
    const next = normalizeStudioSettings(rawNext);
    setSettings(next);
    saveWebStudioSettings(next);
    if (isTauriRuntime()) {
      void commands.saveStudioSettings(JSON.stringify(next)).catch(() => {});
    }
    if (next.disableCloudBoostGlobally && project().inference_mode === "cloud_boost") {
      const updated = { ...project(), inference_mode: "local" as const };
      setProject(updated);
      if (isTauriRuntime() && !isDemoMedia()) {
        void commands.saveProject(updated).catch(() => {});
      }
    }
  }

  async function refreshStudioSettings(): Promise<void> {
    if (!isTauriRuntime()) return;
    try {
      const raw = await commands.getStudioSettings();
      if (raw) {
        const parsed = normalizeStudioSettings(JSON.parse(raw));
        setSettings(parsed);
        saveWebStudioSettings(parsed);
        applySettingsToLiveSession(parsed);
      }
    } catch {
      // Keep local/default settings on parse or storage error
    }
  }

  function resetAllSettings(): void {
    const defaults = createDefaultStudioSettings();
    setSettings(defaults);
    saveWebStudioSettings(defaults);
    applySettingsToLiveSession(defaults);
    if (isTauriRuntime()) {
      void commands.saveStudioSettings(JSON.stringify(defaults)).catch(() => {});
    }
    notify("info", "Restored all Studio settings to defaults");
  }

  function dismissToast(id: number): void {
    forgetToast(id);
    setToastPaused(heldToastIds.size > 0);
    setToasts((prev) => {
      const next = prev.filter((t) => t.id !== id);
      if (next.length === 0) stopToastTicker();
      return next;
    });
  }

  function seekMs(ms: number): void {
    const dur = Math.max(1, project().media.duration_ms);
    setCurrentMs(Math.max(0, Math.min(dur, Math.round(ms))));
    setSeekNonce((n) => n + 1);
    // A manual seek means the user took over — drop any armed segment preview.
    setSegmentPreviewEndMs(null);
  }

  /**
   * NLE-style segment preview (Enter): seek to the selected subtitle line's
   * start, play, and auto-stop exactly at its end. No-op toast when nothing
   * is selected.
   */
  function playSelectedSegment(): void {
    const segId = selectedSegmentId();
    const window = resolveSegmentPreview(transcript().segments, segId);
    if (!window) {
      notify("info", "Select a subtitle line first (Enter previews it)");
      return;
    }
    seekMs(window.startMs); // seekMs disarms any stale bound…
    setSegmentPreviewEndMs(window.endMs); // …so arm the new one after it
    setSegmentPreviewEndMs(window.endMs);
    setPlaying(true);
  }

  function togglePlay(): void {
    const now = playing();
    if (!now) {
      const dur = project().media.duration_ms;
      if (currentMs() >= Math.max(0, dur - 50)) {
        seekMs(0);
      }
    }
    setPlaying(!now);
  }

  function canCollectFeedback(): boolean {
    return optInTelemetry() && !project().is_nda_private;
  }

  async function refreshTelemetryStatus(): Promise<void> {
    if (!isTauriRuntime()) return;
    try {
      const [status, list] = await Promise.all([
        commands.getTelemetryStatus(),
        commands.listPendingLabelCorrections(25),
      ]);
      setOptInTelemetry(status.opt_in);
      setPendingFeedbackCount(status.total_pending);
      setRecentFeedback(list);
    } catch {
      // Keep safe defaults
    }
  }

  async function setTelemetryOptIn(enabled: boolean): Promise<void> {
    if (enabled && project().is_nda_private) {
      notify("warning", "NDA Privacy Lock is enabled — telemetry stays disabled");
      return;
    }
    setOptInTelemetry(enabled);
    if (isTauriRuntime()) {
      try {
        const status = await commands.setTelemetryOptIn(enabled);
        setOptInTelemetry(status.opt_in);
        setPendingFeedbackCount(status.total_pending);
      } catch (e) {
        notify("error", `Failed updating telemetry preference: ${String(e)}`);
        return;
      }
    } else {
      saveWebTelemetryOptIn(enabled);
    }

    if (enabled) {
      notify(
        "info",
        "Opted in — PII-scrubbed manual label corrections will be queued locally to improve future models"
      );
    } else {
      const queued = pendingFeedbackCount();
      notify(
        "info",
        queued > 0
          ? `Opted out — no new corrections will be collected (${queued} previously queued; clear anytime in Media -> Privacy Firewall)`
          : "Opted out — manual edits stay 100% local and are never collected"
      );
    }
  }

  /**
   * Pushes the offline opt-in telemetry queues to the configured `/v1` endpoint
   * (`TINYCUT_API_BASE_URL`). Queued rows survive any failure and retry next sync.
   */
  async function syncTelemetryQueue(): Promise<void> {
    if (!isTauriRuntime()) {
      notify("info", "Telemetry queue sync is only available in the desktop app");
      return;
    }
    if (!optInTelemetry()) {
      notify("warning", "Opt in to model improvement feedback before syncing the queue");
      return;
    }
    try {
      const status = await commands.flushTelemetryQueue();
      setPendingFeedbackCount(status.total_pending);
      if (status.total_pending === 0) {
        setRecentFeedback([]);
      } else {
        void refreshTelemetryStatus();
      }
      const failures = status.last_flush_failures ?? [];
      if (failures.length > 0) {
        // One rejected group (a poisoned locale batch, a flaky endpoint) must
        // not read as a total sync failure: healthy groups already drained.
        const shown = failures.slice(0, 2).join("; ");
        const more =
          failures.length > 2 ? ` (+${failures.length - 2} more group(s))` : "";
        notify(
          status.total_pending === 0
            ? "info"
            : "warning",
          `Telemetry sync kept ${status.total_pending} item(s) queued — ${shown}${more}. They retry on the next sync.`
        );
      } else {
        notify(
          "info",
          status.total_pending === 0
            ? "Synced all queued feedback to the configured telemetry endpoint"
            : `Synced what the server accepted — ${status.total_pending} item(s) still queued`
        );
      }
    } catch (e) {
      notify("error", `Telemetry sync failed: ${String(e)}`);
    }
  }

  async function clearCollectedFeedback(): Promise<void> {
    if (isTauriRuntime()) {
      try {
        const cleared = await commands.clearTelemetryQueue();
        setPendingFeedbackCount(0);
        setRecentFeedback([]);
        notify("info", `Cleared ${cleared} queued feedback item(s)`);
      } catch (e) {
        notify("error", `Failed to clear feedback queue: ${String(e)}`);
      }
    } else {
      const cleared = pendingFeedbackCount();
      setPendingFeedbackCount(0);
      setRecentFeedback([]);
      notify("info", `Cleared ${cleared} queued feedback item(s)`);
    }
  }

  /**
   * One-click Right-to-Erasure of opt-in telemetry: deletes every queued text diff and label
   * correction, turns collection off, and retires the anonymous client id so a later opt-in
   * cannot be linked back to the erased one. When a `/v1` endpoint is configured the retired
   * id is also erased server-side; a failing endpoint is reported as a warning and never
   * blocks or hides the local wipe.
   */
  async function eraseAllTelemetry(): Promise<void> {
    if (!isTauriRuntime()) {
      const wasOptedIn = optInTelemetry();
      const cleared = pendingFeedbackCount();
      setOptInTelemetry(false);
      saveWebTelemetryOptIn(false);
      setPendingFeedbackCount(0);
      setRecentFeedback([]);
      const notice = resolveTelemetryErasureNotice({
        local_rows_erased: cleared,
        opt_in_disabled: wasOptedIn,
        client_id_retired: false,
        server_erasure: "no_endpoint_configured",
      });
      notify(notice.tone, notice.message);
      return;
    }
    try {
      const receipt = await commands.eraseMyTelemetry();
      setOptInTelemetry(false);
      setPendingFeedbackCount(0);
      setRecentFeedback([]);
      const notice = resolveTelemetryErasureNotice(receipt);
      notify(notice.tone, notice.message);
    } catch (e) {
      notify("error", `Failed to erase telemetry: ${String(e)}`);
    }
  }

  /**
   * Reads the on-device preview proxy cache footprint for the settings row.
   * Desktop-only: the browser demo has no cache to report, so the signal stays
   * `null` and the row renders its unavailable state instead of a wrong "0 B".
   */
  async function refreshPreviewCacheUsage(): Promise<void> {
    if (!isTauriRuntime()) {
      setPreviewCacheUsage(null);
      return;
    }
    try {
      const usage = await commands.previewCacheUsage();
      setPreviewCacheUsage({
        proxy_files: usage.proxy_files,
        proxy_bytes: usage.proxy_bytes,
        temp_files: usage.temp_files,
        temp_bytes: usage.temp_bytes,
      });
    } catch (e) {
      setPreviewCacheUsage(null);
      notify("warning", `Could not read the preview cache size: ${String(e)}`);
    }
  }

  /**
   * One-click "free up space": deletes every cached preview proxy and temp file.
   * Nothing is lost — proxies rebuild automatically the next time each clip is
   * opened — and the toast reports exactly what the purge removed.
   */
  async function clearPreviewCache(): Promise<void> {
    if (!isTauriRuntime()) {
      notify("info", "Preview caching is a desktop-only feature — nothing to clear here.");
      return;
    }
    try {
      const result = await commands.clearPreviewCache();
      const notice = resolvePreviewCacheClearNotice(result);
      notify(notice.tone, notice.message);
      await refreshPreviewCacheUsage();
    } catch (e) {
      notify("error", `Failed to clear the preview cache: ${String(e)}`);
    }
  }

  /**
   * Records a user manual label correction for improving future models.
   * Strictly enforces user opt-in consent AND the per-project NDA lock:
   * when opted out or NDA-locked, zero data is collected or persisted.
   */
  function recordLabelCorrection(input: LabelCorrectionInput): boolean {
    if (!canCollectFeedback()) {
      return false;
    }
    const proj = project();
    const feedback: LabelCorrectionFeedback = {
      id: newUuid(),
      feature: input.feature,
      correction: input.correction,
      machine_label:
        input.machine_label !== undefined && input.machine_label !== null
          ? scrubPiiLocal(input.machine_label)
          : null,
      user_label:
        input.user_label !== undefined && input.user_label !== null
          ? scrubPiiLocal(input.user_label)
          : null,
      machine_text:
        input.machine_text !== undefined && input.machine_text !== null
          ? scrubPiiLocal(input.machine_text)
          : null,
      user_text:
        input.user_text !== undefined && input.user_text !== null
          ? scrubPiiLocal(input.user_text)
          : null,
      machine_bbox: input.machine_bbox ?? null,
      user_bbox: input.user_bbox ?? null,
      machine_start_ms: input.machine_start_ms ?? null,
      machine_end_ms: input.machine_end_ms ?? null,
      user_start_ms: input.user_start_ms ?? null,
      user_end_ms: input.user_end_ms ?? null,
      model_version: input.model_version ?? null,
      machine_confidence: input.machine_confidence ?? null,
      locale: proj.locale,
      content_domain: proj.content_domain,
      created_at_unix: Math.floor(Date.now() / 1000),
    };

    if (isTauriRuntime()) {
      void commands
        .recordLabelCorrection(proj, feedback, optInTelemetry())
        .then((recorded) => {
          if (recorded) {
            setPendingFeedbackCount((c) => c + 1);
            setRecentFeedback((prev) => [feedback, ...prev].slice(0, 25));
          }
        })
        .catch(() => {});
    } else {
      setPendingFeedbackCount((c) => c + 1);
      setRecentFeedback((prev) => [feedback, ...prev].slice(0, 25));
    }
    return true;
  }

  /**
   * Deletes a subtitle segment with full cleanup: undo snapshot, beep flags, spoken-PII
   * overrides, opt-in label-correction feedback, and a toast. Shared by the inspector's
   * delete button and the global Delete/Backspace keyboard shortcut.
   */
  function deleteSegmentById(segmentId: string): void {
    const result = deleteTranscriptSegment(transcript(), segmentId);
    if (!result) return;
    pushUndo("Delete subtitle line");
    if (beepedSegments().has(segmentId)) {
      const nextBeep = new Set(beepedSegments());
      nextBeep.delete(segmentId);
      setBeepedSegments(nextBeep);
    }
    setSpokenPiiOverrides((prev) => {
      if (!Object.prototype.hasOwnProperty.call(prev, segmentId)) {
        return prev;
      }
      const next = { ...prev };
      delete next[segmentId];
      return next;
    });
    setTranscript(result.transcript);
    if (selectedSegmentId() === segmentId) {
      setSelectedSegmentId(result.nextSelectedId);
    }
    const cur = result.deleted;
    const markedFalse = subtitlesManualEdit() && cur.raw_asr.trim().length > 0;
    if (cur.raw_asr.trim().length > 0) {
      recordLabelCorrection({
        feature: "subtitles",
        correction: "false_label",
        machine_label: "asr_segment",
        user_label: null,
        machine_text: cur.raw_asr,
        machine_start_ms: cur.start_ms,
        machine_end_ms: cur.end_ms,
        model_version: transcript().asr_model_version,
      });
    }
    notify(
      "warning",
      markedFalse
        ? "Marked false subtitle & removed — Ctrl/⌘+Z to undo"
        : "Deleted segment — Ctrl/⌘+Z to undo"
    );
  }

  /**
   * Removes consecutive duplicate subtitle lines (ASR stutter takes) in one
   * undoable step — the inspector's "Dups" button and the command palette. The
   * first occurrence of each repeated line is kept; beep flags and spoken-PII
   * overrides on removed lines are cleaned up, and the selection falls to the
   * nearest surviving neighbour line.
   */
  function dedupeSubtitleSegments(): void {
    const segs = transcript().segments;
    const result = dedupeTranscriptSegments(segs);
    if (result.removedIds.length === 0) {
      notify("info", "No consecutive duplicate subtitle lines found");
      return;
    }
    const removed = new Set(result.removedIds);
    pushUndo("Remove duplicate subtitle lines");
    if (beepedSegments().size > 0) {
      setBeepedSegments(
        new Set([...beepedSegments()].filter((id) => !removed.has(id)))
      );
    }
    setSpokenPiiOverrides((prev) => {
      const next: typeof prev = {};
      let changed = false;
      for (const [key, value] of Object.entries(prev)) {
        if (removed.has(key)) {
          changed = true;
          continue;
        }
        next[key] = value;
      }
      return changed ? next : prev;
    });
    setTranscript((tr) => ({ ...tr, segments: result.segments }));
    const selId = selectedSegmentId();
    if (selId && removed.has(selId)) {
      const at = segs.findIndex((s) => s.id === selId);
      let nextSel: string | null = null;
      for (let i = at + 1; i < segs.length; i++) {
        const id = segs[i].id;
        if (!removed.has(id)) {
          nextSel = id;
          break;
        }
      }
      if (!nextSel) {
        for (let i = at - 1; i >= 0; i--) {
          const id = segs[i].id;
          if (!removed.has(id)) {
            nextSel = id;
            break;
          }
        }
      }
      setSelectedSegmentId(nextSel);
    }
    const n = result.removedIds.length;
    notify(
      "success",
      `Removed ${n} consecutive duplicate subtitle line${n === 1 ? "" : "s"} — Ctrl/⌘+Z to undo`
    );
  }

  /**
   * Folds subtitle cues the ASR pass split mid-sentence back together in one
   * undoable step — the inspector's "Splits" button and the command palette.
   * A pair merges only when the gap between the cues is tiny, the speakers
   * match, and the earlier line does not already end a sentence, so a real
   * pause or a speaker change is never collapsed. Beep flags and spoken-PII
   * overrides on absorbed lines are cleaned up, and the selection falls to the
   * nearest surviving neighbour.
   */
  function mergeSplitSubtitleLines(): void {
    const segs = transcript().segments;
    const plan = planSplitLineMerges(segs);
    if (plan.merges.length === 0) {
      notify("info", "No mid-sentence split subtitle lines found");
      return;
    }
    const removed = new Set(plan.removedIds);
    const keptOf = new Map(plan.merges.map((m) => [m.removedId, m.keptId]));
    pushUndo("Merge mid-sentence split subtitle lines");
    // An absorbed line's beep arm and PII override transfer to the cue that
    // now spans its text, so arming a flagged sentence can never be lost by
    // merging the sentence back together.
    if (beepedSegments().size > 0) {
      const nextBeeped = new Set(beepedSegments());
      for (const id of [...nextBeeped]) {
        if (removed.has(id)) {
          nextBeeped.delete(id);
          const keptId = keptOf.get(id);
          if (keptId) nextBeeped.add(keptId);
        }
      }
      setBeepedSegments(nextBeeped);
    }
    setSpokenPiiOverrides((prev) => {
      const next: typeof prev = {};
      let changed = false;
      const moved: Record<string, string | null> = {};
      for (const [key, value] of Object.entries(prev)) {
        if (!removed.has(key)) {
          next[key] = value;
          continue;
        }
        changed = true;
        const keptId = keptOf.get(key);
        // First absorbed override for a cue wins; a kept cue's own entry (if
        // any) is never overwritten by an absorbed one.
        if (keptId && !Object.prototype.hasOwnProperty.call(moved, keptId)) {
          moved[keptId] = value;
        }
      }
      for (const [key, value] of Object.entries(moved)) {
        if (!Object.prototype.hasOwnProperty.call(next, key)) {
          next[key] = value;
        }
      }
      return changed ? next : prev;
    });
    setTranscript((tr) => ({ ...tr, segments: plan.segments }));
    const selId = selectedSegmentId();
    if (selId && removed.has(selId)) {
      // Selection moves to the cue that absorbed the deleted line.
      const absorbed = plan.merges.find((m) => m.removedId === selId);
      setSelectedSegmentId(absorbed?.keptId ?? null);
    }
    const n = plan.merges.length;
    notify(
      "success",
      `Merged ${n} mid-sentence split line${n === 1 ? "" : "s"} — Ctrl/⌘+Z to undo`
    );
  }

  /**
   * Capitalizes the first letter of every subtitle line in a single undoable
   * step — the inspector's "Capitalize" button and the command palette. ASR
   * passes often emit lowercase-first text; this fixes the common "starts
   * with a lowercase letter" case without touching proper nouns, acronyms, or
   * anything mid-line. Lines with no changeable letter are left with object
   * identity intact.
   */
  function capitalizeSubtitleLines(): void {
    const result = capitalizeTranscriptSegments(transcript().segments);
    if (result.changedIds.length === 0) {
      notify("info", "Every subtitle line already starts capitalized");
      return;
    }
    pushUndo("Capitalize subtitle lines");
    setTranscript((tr) => ({ ...tr, segments: result.segments }));
    const n = result.changedIds.length;
    notify(
      "success",
      `Capitalized ${n} subtitle line${n === 1 ? "" : "s"} — Ctrl/⌘+Z to undo`
    );
  }

  /**
   * Strips speech filler words ("uh", "um", "er", plus regional packs as
   * countries roll out) from every subtitle line in one undoable step — the
   * inspector's "Clean fillers" button and the command palette. Lines are only
   * replaced when they actually contain a filler, and empty results fall back
   * to the original text so a cue never disappears entirely.
   */
  function stripFillerWords(): void {
    const plan = planFillerCleanup(transcript().segments);
    if (plan.count === 0) {
      notify("info", "No filler words found in the transcript");
      return;
    }
    // Only cues the plan actually rewrites are touched, so a filler-only cue
    // (`"Um."`) survives and the toast count matches what changed.
    const rewritten = new Map(plan.changes.map((c) => [c.id, c.text]));
    pushUndo("Strip speech filler words");
    setTranscript((tr) => ({
      ...tr,
      segments: tr.segments.map((seg) => {
        const next = rewritten.get(seg.id);
        return next === undefined ? seg : { ...seg, text: next };
      }),
    }));
    notify(
      "success",
      `Cleaned ${plan.count} filler word${plan.count === 1 ? "" : "s"} — Ctrl/⌘+Z to undo`
    );
  }

  /**
   * Trims subtitle cues that overlap in time in a single undoable step — the
   * inspector's "Overlaps" button and the command palette. Each earlier cue
   * that spills into the next one gets its end pulled back to the next cue's
   * start, so every player and export renderer agrees on what is on screen.
   * Pairs whose two cues share the same start time cannot be trimmed without
   * collapsing a cue to zero length, so they are left for a manual retime and
   * the toast says so. Later cues, text, and selection are untouched.
   */
  function resolveSubtitleOverlaps(): void {
    const result = resolveOverlappingSubtitles(transcript().segments);
    if (result.overlapCount === 0) {
      notify("info", "No overlapping subtitle timings found");
      return;
    }
    const trimmed = result.trimmedIds.length;
    if (trimmed === 0) {
      // Every overlapping pair shares its start time — nothing can be trimmed
      // without creating a zero-length flash cue, so no undo step is pushed.
      const u = result.unresolvedCount;
      notify(
        "info",
        `${u} overlapping subtitle pair${u === 1 ? "" : "s"} ${u === 1 ? "shares" : "share"} the same start time — retime one line by hand`
      );
      return;
    }
    pushUndo("Trim overlapping subtitle cues");
    setTranscript((tr) => ({ ...tr, segments: result.segments }));
    const unresolvedNote =
      result.unresolvedCount > 0
        ? ` — ${result.unresolvedCount} pair${result.unresolvedCount === 1 ? "" : "s"} still share${result.unresolvedCount === 1 ? "s" : ""} a start time (retime by hand)`
        : "";
    notify(
      "success",
      `Trimmed ${trimmed} overlapping subtitle cue${trimmed === 1 ? "" : "s"} — Ctrl/⌘+Z to undo${unresolvedNote}`
    );
  }

  /**
   * Extends subtitle cues that read too fast (> 17 cps) in a single undoable
   * step — the inspector's "Fast" button and the command palette. Each cue's
   * end is stretched to the shortest comfortable reading window, capped at the
   * next cue's start so no overlap appears; packed cues are left for a manual
   * reword. Starts, text, and selection are untouched.
   */
  function fixTooFastSubtitleDurations(): void {
    const result = resolveTooFastSubtitleDurations(transcript().segments);
    if (result.extendedIds.length === 0) {
      notify(
        "info",
        result.tooFastCount > 0
          ? "Fast lines are packed against the next cue — reword or retime them by hand"
          : "Every subtitle line reads at a comfortable speed"
      );
      return;
    }
    pushUndo("Extend too-fast subtitle lines");
    setTranscript((tr) => ({ ...tr, segments: result.segments }));
    const n = result.extendedIds.length;
    notify(
      "success",
      `Extended ${n} too-fast subtitle line${n === 1 ? "" : "s"} toward a comfortable reading speed — Ctrl/⌘+Z to undo`
    );
  }

  /**
   * Holds flash-short subtitle cues (under the recommended ~500 ms on screen)
   * in a single undoable step — the inspector's "Short" button and the command
   * palette. Each cue's end is stretched to the minimum window, capped at the
   * next cue's start so no overlap appears; packed cues are left for a manual
   * retime. Starts, text, and selection are untouched.
   */
  function fixTooShortSubtitleDurations(): void {
    const result = resolveTooShortSubtitleDurations(transcript().segments);
    if (result.extendedIds.length === 0) {
      notify(
        "info",
        result.tooShortCount > 0
          ? "Flash-short lines are packed against the next cue — retime or reword them by hand"
          : `Every subtitle line stays on screen for at least ${RECOMMENDED_MIN_CUE_DURATION_MS} ms`
      );
      return;
    }
    pushUndo("Hold flash-short subtitle lines");
    setTranscript((tr) => ({ ...tr, segments: result.segments }));
    const n = result.extendedIds.length;
    notify(
      "success",
      `Held ${n} flash-short subtitle line${n === 1 ? "" : "s"} on screen for at least ${RECOMMENDED_MIN_CUE_DURATION_MS} ms — Ctrl/⌘+Z to undo`
    );
  }

  /**
   * Re-wraps subtitle lines longer than the recommended ~42 characters per
   * line in a single undoable step — the inspector's "Long" button and the
   * command palette. Each over-long line is packed at word boundaries into
   * multiple display lines so it never runs off-screen or wraps badly in
   * players. Timings, ids, and selection are untouched.
   */
  function fixLongSubtitleLines(): void {
    const result = resolveLongSubtitleLines(transcript().segments);
    if (result.rewrappedIds.length === 0) {
      notify("info", "Every subtitle line already fits the caption width");
      return;
    }
    pushUndo("Re-wrap over-long subtitle lines");
    setTranscript((tr) => ({ ...tr, segments: result.segments }));
    const n = result.rewrappedIds.length;
    notify(
      "success",
      `Re-wrapped ${n} over-long subtitle line${n === 1 ? "" : "s"} at word boundaries — Ctrl/⌘+Z to undo`
    );
  }

  /**
   * Shifts every subtitle line's timing by one offset in a single undoable step
   * — the "Retime all subtitles…" sheet from the command palette. Fixes a
   * globally drifted ASR pass (sync offset) without retouching lines by hand.
   * The offset is clamped so no line starts before t=0, and the toast reports
   * the offset actually applied.
   */
  function shiftAllSubtitles(deltaMs: number): void {
    const segs = transcript().segments;
    if (segs.length === 0) {
      notify("info", "No subtitle lines to retime yet");
      return;
    }
    const result = shiftAllTranscriptTimes(transcript(), deltaMs);
    if (!result || result.appliedDeltaMs === 0) {
      notify("info", "Nothing to retime — enter a non-zero offset in ms");
      return;
    }
    pushUndo("Shift all subtitle timings");
    setTranscript(result.transcript);
    const applied = result.appliedDeltaMs;
    const sign = applied > 0 ? "+" : "−";
    notify(
      result.clamped ? "warning" : "success",
      `Shifted all ${segs.length} subtitle lines by ${sign}${Math.abs(applied)} ms${
        result.clamped ? " (clamped at the start of the timeline)" : ""
      } — Ctrl/⌘+Z to undo`
    );
  }

  /**
   * Duplicates a subtitle line into a fresh copy directly below it (⌘D and the
   * inspector's Duplicate button). Undo-snapshotted; selection moves to the copy.
   */
  // NLE-style clipboard copy for the selected subtitle line (keyboard `C`, palette, row button).
  async function copySelectedSegmentText(): Promise<void> {
    const selId = selectedSegmentId();
    const seg = selId
      ? transcript().segments.find((s) => s.id === selId)
      : undefined;
    if (!seg) {
      notify("info", "Select a subtitle line first (C / ⌘C copies it)");
      return;
    }
    try {
      await copyToClipboard(seg.text);
      notify("success", "Copied subtitle line to clipboard");
    } catch (e) {
      notify("error", `Copy failed: ${String(e)}`);
    }
  }

  /**
   * Browser-style search affordance for the subtitle filter (⌘F / Ctrl+F): switch
   * to the Subtitles editor when needed, then focus the filter box and select its
   * contents so a fresh query replaces the old one in one keystroke.
   */
  /**
   * "Fit timeline to view": pick the zoom at which the whole media duration
   * spans the timeline viewport (the toolbar's Fit button, single-key `0`,
   * and the palette command all route here). The playhead is kept visible
   * after the rescale, mirroring the playback follow behavior. Returns false
   * when no timeline is on screen (e.g. the settings page).
   */
  function fitTimelineToView(): boolean {
    const body = document.querySelector(".tc-tl-body");
    if (!(body instanceof HTMLElement)) return false;
    const zoom = resolveZoomToFit({
      viewportWidthPx: body.clientWidth,
      headerWidthPx: TIMELINE_HEADER_WIDTH_PX,
      durationMs: Math.max(1, project().media.duration_ms),
    });
    setTimelineZoom(zoom);
    // Wait one frame so the narrower/wider canvas is laid out before reading
    // scrollLeft, then keep the playhead out from under the sticky headers.
    requestAnimationFrame(() => {
      const contentX =
        TIMELINE_HEADER_WIDTH_PX + currentMs() * (zoom / 1000);
      const leftInset = Math.min(TIMELINE_HEADER_WIDTH_PX, body.clientWidth);
      const target =
        contentX < leftInset || contentX > body.scrollLeft + body.clientWidth
          ? Math.max(0, contentX - leftInset)
          : body.scrollLeft;
      body.scrollLeft = target;
    });
    return true;
  }

  function focusSubtitleFilter(): void {
    if (mode() !== "subtitles") {
      setMode("subtitles");
    }
    // Wait one frame so Solid has flushed a possible mode switch into the DOM
    // before querying for the inspector's search input.
    requestAnimationFrame(() => {
      const el = document.getElementById("subtitle-filter-input");
      if (el instanceof HTMLInputElement) {
        el.focus();
        el.select();
      }
    });
  }

  /**
   * Opens the find & replace row under the subtitle filter (⌘⌥F / Ctrl+Alt+F
   * and the command palette): switches to the Subtitles editor when needed and
   * focuses the replace field on the next frame.
   */
  function openSubtitleReplace(): void {
    if (mode() !== "subtitles") {
      setMode("subtitles");
    }
    setShowSubtitleReplace(true);
    requestAnimationFrame(() => {
      const el = document.getElementById("subtitle-replace-input");
      if (el instanceof HTMLInputElement) {
        el.focus();
        el.select();
      }
    });
  }

  /**
   * Replaces every occurrence of the current filter query across the given
   * (visible) subtitle rows in one named undo step. The scope keeps the swap
   * identical to the matches the search box highlights, so "Replace all" can
   * never rewrite a line the user could not see.
   */
  function replaceAllSubtitleSearch(replacement: string, scopeIds: string[]): void {
    const q = subFilter().trim();
    if (!q) {
      notify("info", "Type a search term in the subtitle filter first (⌘F)");
      return;
    }
    const plan = planSubtitleSearchReplacement(transcript(), scopeIds, q, replacement);
    if (!plan || plan.replacements === 0) {
      notify("info", `No occurrence of "${q}" in the visible subtitle lines`);
      return;
    }
    pushUndo(subtitleReplaceUndoLabel(q, replacement));
    setTranscript(plan.transcript);
    notify("success", formatReplaceAllToast(q, plan));
  }

  /**
   * Replaces the first occurrence of the current filter query in one subtitle
   * line (the focused search match, or the first matching line). Falls back to
   * the first matching line when `segmentId` no longer contains the term, and
   * is a single named undo step like "Replace all".
   */
  function replaceFirstSubtitleSearch(replacement: string, segmentId: string | null): void {
    const q = subFilter().trim();
    if (!q) {
      notify("info", "Type a search term in the subtitle filter first (⌘F)");
      return;
    }
    const hay = q.toLowerCase();
    const target =
      segmentId &&
      transcript().segments.some((s) => s.id === segmentId && s.text.toLowerCase().includes(hay))
        ? segmentId
        : transcript().segments.find((s) => s.text.toLowerCase().includes(hay))?.id ?? null;
    if (!target) {
      notify("info", `No occurrence of "${q}" left to replace`);
      return;
    }
    const plan = planSubtitleSearchReplacement(transcript(), [target], q, replacement);
    if (!plan) return;
    pushUndo(subtitleReplaceUndoLabel(q, replacement));
    setTranscript(plan.transcript);
    setSelectedSegmentId(target);
    notify("info", `Replaced "${q}" in one subtitle line — Ctrl/⌘+Z to undo`);
  }

  function duplicateSegmentById(segmentId: string): void {
    const result = duplicateTranscriptSegment(transcript(), segmentId, newUuid());
    if (!result) return;
    pushUndo("Duplicate subtitle line");
    setTranscript(result.transcript);
    setSelectedSegmentId(result.newSelectedId);
    notify("info", "Duplicated subtitle line — Ctrl/⌘+Z to undo");
  }

  /**
   * Creates a brand-new subtitle cue at the playhead (`I` key and the command
   * palette). Catches phrases ASR missed entirely, which split/duplicate can't
   * recover. Undo-snapshotted; selection lands on the empty cue so the user can
   * type the missing words right away. When the playhead sits inside an existing
   * line the new cue is placed after it, and insertion fails when the room is
   * shorter than the minimum cue length.
   */
  function insertSubtitleCueAtPlayhead(): void {
    insertSubtitleCueAtTime(currentMs(), "playhead");
  }

  /**
   * Same insertion as {@link insertSubtitleCueAtPlayhead}, but at an explicit
   * timeline position — the double-click on the timeline's subtitle lane
   * (`source: "timeline"`) drops the new line exactly where the creator clicked
   * instead of at the current playhead.
   */
  function insertSubtitleCueAtTime(
    ms: number,
    source: "playhead" | "timeline" = "playhead"
  ): void {
    if (mode() !== "subtitles") {
      setMode("subtitles");
    }
    const result = insertSubtitleCueAtMs(transcript(), ms, newUuid());
    if (!result) {
      notify(
        "warning",
        source === "timeline"
          ? "No room for a new subtitle line there — double-click a wider gap between lines"
          : "No room for a new subtitle line at the playhead — move it into a gap between lines (I inserts one)"
      );
      return;
    }
    pushUndo("Insert subtitle line");
    setTranscript(result.transcript);
    setSelectedSegmentId(result.newSelectedId);
    // A lane double-click parks the playhead on the fresh cue, so the next `[`
    // / `]` / `,` / `.` trim or nudge edits the line that was just created.
    // The `I` key keeps the playhead exactly where the user left it.
    if (source === "timeline") {
      setCurrentMs(result.inserted.start_ms);
    }
    notify(
      "success",
      `New subtitle line at ${(result.inserted.start_ms / 1000).toFixed(1)}s — type the missed words${
        source === "timeline" ? "" : " (I)"
      } — Ctrl/⌘+Z to undo`
    );
  }

  /**
   * Toggles the spoken-PII audio censorship marker (beep/mute at export) on a
   * segment (B key, palette, inspector button). Undo-snapshotted so the armed
   * redaction can be reverted with Ctrl/⌘+Z.
   */
  function toggleBeepForSegment(segmentId: string): void {
    pushUndo("Toggle audio censorship marker");
    const result = toggleSpokenPiiMarker(Array.from(beepedSegments()), segmentId);
    setBeepedSegments(new Set(result.beepedIds));
    if (result.added) {
      notify(
        "success",
        `Armed audio ${audioRedactMode()} censorship for this line (B) — Ctrl/⌘+Z to undo`
      );
    } else {
      notify("info", "Removed audio censorship marker (B) — Ctrl/⌘+Z to undo");
    }
  }

  /**
   * Carries a split line's PII marks to the fresh right-half id: an armed
   * beep/mute and any manual Spoken PII override (reclassification or false
   * positive dismissal) transfer to the new half too, so splitting a beeped
   * line can never silently un-redact the half the sensitive word landed on.
   * Call it *after* `pushUndo` at each split site so Ctrl/⌘+Z still takes the
   * whole split — marks included — back in one step.
   */
  function carryPiiMarksOnSegmentSplit(
    originalId: string,
    newId: string
  ): { beepArmCopied: boolean; overrideCopied: boolean } {
    const result = carryPiiMarksOnSplit(
      originalId,
      newId,
      Array.from(beepedSegments()),
      spokenPiiOverrides()
    );
    if (result.beepArmCopied) {
      setBeepedSegments(new Set(result.beepedIds));
    }
    if (result.overrideCopied) {
      setSpokenPiiOverrides(result.overrides);
    }
    return {
      beepArmCopied: result.beepArmCopied,
      overrideCopied: result.overrideCopied,
    };
  }

  /**
   * B-key entry point: toggles the censorship marker on the currently selected
   * subtitle line, nudging the user to pick a line first.
   */
  function toggleBeepForSelectedSegment(): void {
    const selId = selectedSegmentId();
    if (!selId) {
      notify("info", "Select a subtitle line first (B beeps it)");
      return;
    }
    toggleBeepForSegment(selId);
  }

  /**
   * Arms the audio censorship marker (beep or silent mute at export) on every
   * subtitle line that still speaks PII aloud but is not armed yet — the one-click
   * "Beep all" chip and the command palette. Detection can flag sensitive lines
   * long after transcription (a detector enabled in Settings, a missed line marked
   * by hand), and pressing `B` row by row does not scale; this arms the whole
   * transcript in a single undoable step and leaves already-armed lines untouched.
   */
  function armAllSpokenPii(): void {
    const pending = collectUnarmedSpokenPii(
      transcript().segments,
      spokenPiiOverrides(),
      Array.from(beepedSegments()),
      spokenPiiOptionsFromSettings(settings())
    );
    if (pending.length === 0) {
      notify("info", "Every spoken PII line is already armed for redaction");
      return;
    }
    pushUndo("Beep every spoken PII line");
    const armed = new Set(beepedSegments());
    for (const id of pending) armed.add(id);
    setBeepedSegments(armed);
    notify(
      "success",
      `Armed audio ${audioRedactMode()} censorship on ${pending.length} spoken PII ${
        pending.length === 1 ? "line" : "lines"
      } — Ctrl/⌘+Z to undo`
    );
  }

  /**
   * Disarms the audio censorship marker on every spoken-PII line that is still
   * armed — the one-click complement of "Beep all" for the inspector chip and
   * the command palette. Deliberate manual beeps on lines that no longer speak
   * PII stay armed; a single `B` press re-arms any of them. One undoable step.
   */
  function disarmAllSpokenPii(): void {
    const armed = collectArmedSpokenPii(
      transcript().segments,
      spokenPiiOverrides(),
      Array.from(beepedSegments()),
      spokenPiiOptionsFromSettings(settings())
    );
    if (armed.length === 0) {
      notify("info", "No spoken PII lines are armed for audio redaction");
      return;
    }
    pushUndo("Disarm every spoken PII line");
    const next = new Set(beepedSegments());
    for (const id of armed) next.delete(id);
    setBeepedSegments(next);
    notify(
      "success",
      `Disarmed audio ${audioRedactMode()} censorship on ${armed.length} spoken PII ${
        armed.length === 1 ? "line" : "lines"
      } — Ctrl/⌘+Z to undo`
    );
  }

  /**
   * Jumps the playhead and selection to the nearest subtitle line that still
   * speaks PII aloud (`P` / `⇧P` and the command palette): review each flagged
   * cue in turn instead of scrubbing the timeline hunting for the red dots.
   * The target is selected, the playhead seeks to its start, and the toast
   * names the PII kind so the ear knows what to listen for. Stops with an
   * explanatory toast at either end of the transcript instead of wrapping.
   */
  function jumpToAdjacentSpokenPii(direction: 1 | -1): void {
    const target = findAdjacentSpokenPiiSegment(
      transcript().segments,
      spokenPiiOverrides(),
      currentMs(),
      direction,
      spokenPiiOptionsFromSettings(settings())
    );
    if (!target) {
      notify(
        "info",
        direction === 1
          ? "No spoken PII line after the playhead (P jumps forward)"
          : "No spoken PII line before the playhead (⇧P jumps backward)"
      );
      return;
    }
    if (mode() !== "subtitles") setMode("subtitles");
    setSelectedSegmentId(target.id);
    seekMs(target.start_ms);
    const kind =
      resolveSpokenPii(target.id, target.text, spokenPiiOverrides(), spokenPiiOptionsFromSettings(settings())).kind ??
      "PII";
    notify(
      "info",
      `Jumped to ${direction === 1 ? "next" : "previous"} spoken ${kind} line — B ${
        audioRedactMode() === "beep" ? "beeps" : "mutes"
      } it, Enter previews it`
    );
  }

  /**
   * Jumps the playhead and selection to the nearest shield track that still
   * speaks privacy (`G` / `⇧G` and the command palette) — the Shield-side
   * mirror of `P` / `⇧P`: a QR code or on-screen PII crop can flash for a
   * handful of frames in an hour-long screen recording, and every flagged
   * track (never a dismissed `not_pii` row or a whitelisted face) is one press
   * away. The track is selected, the Shield panel opens, and the playhead seeks
   * to the track's start; neither direction wraps.
   */
  function jumpToAdjacentShieldTrack(direction: 1 | -1): void {
    const target = findAdjacentShieldTrack(
      tracks(),
      trackVerdicts(),
      currentMs(),
      direction,
      safeFrameRate(project().media.fps)
    );
    if (!target) {
      notify(
        "info",
        direction === 1
          ? "No privacy track after the playhead (G jumps forward)"
          : "No privacy track before the playhead (⇧G jumps backward)"
      );
      return;
    }
    if (mode() !== "shield") setMode("shield");
    setSelectedSegmentId(null);
    setSelectedTrackId(target.track.track_id);
    seekMs(target.startMs);
    notify(
      "info",
      `Jumped to ${direction === 1 ? "next" : "previous"} ${shieldTrackKindLabel(
        target.track.kind
      )} track #${target.track.track_id} — toggle its blur or dismiss it in the Shield panel`
    );
  }

  /**
   * Moves a subtitle line up or down past its neighbour (Alt+↑ / Alt+↓ and the
   * command palette). The line keeps its selection; the whole line (timings
   * included) swaps with the adjacent one, so list order and time order are
   * independent afterwards — temporal consumers pick neighbours by timing,
   * never by array position.
   */
  function moveSegmentById(segmentId: string, direction: -1 | 1): void {
    const result = moveTranscriptSegment(transcript(), segmentId, direction);
    if (!result) {
      notify(
        "info",
        direction === -1
          ? "Already at the top of the subtitle list (Alt+↑ moves it up)"
          : "Already at the bottom of the subtitle list (Alt+↓ moves it down)"
      );
      return;
    }
    pushUndo(direction === -1 ? "Move subtitle line up" : "Move subtitle line down");
    setTranscript(result.transcript);
    setSelectedSegmentId(segmentId);
    notify(
      "info",
      `Moved subtitle ${direction === -1 ? "up" : "down"} — Ctrl/⌘+Z to undo`
    );
  }

  function visionModelVersionForKind(kind: RedactionKind): string {
    switch (kind) {
      case "license_plate":
        return "rtdetrv2-r18-plate";
      case "face":
        return "yunet-2023mar";
      case "screen_pii":
        return "ppocrv4-mobile-det";
      case "qr_code":
        return "rqrr-builtin";
    }
  }

  function markTrackNotPii(trackId: number): void {
    const target = tracks().find((t) => t.track_id === trackId);
    if (!target) return;
    const alreadyRejected = trackVerdicts()[trackId] === "not_pii";
    pushUndo(
      alreadyRejected ? "Restore privacy track" : "Mark privacy track Not PII"
    );
    if (alreadyRejected) {
      setTrackVerdicts((v) => {
        const next = { ...v };
        delete next[trackId];
        return next;
      });
      setTracks((prev) =>
        prev.map((t) => (t.track_id === trackId ? { ...t, enabled: true } : t))
      );
      notify("info", `Restored Track #${trackId}`);
      return;
    }

    setTrackVerdicts((v) => ({ ...v, [trackId]: "not_pii" }));
    setTracks((prev) =>
      prev.map((t) =>
        t.track_id === trackId ? { ...t, enabled: false, whitelisted: false } : t
      )
    );
    if (!manualTrackIds().has(trackId)) {
      const fpsVal = safeFrameRate(project().media.fps);
      const firstKf = target.keyframes[0];
      const lastKf = target.keyframes[target.keyframes.length - 1];
      recordLabelCorrection({
        feature: "vision_shield",
        correction: "false_label",
        machine_label: target.kind,
        user_label: null,
        machine_bbox: firstKf?.bbox ?? null,
        machine_start_ms: firstKf ? frameToMs(firstKf.frame_index, fpsVal) : null,
        machine_end_ms: lastKf ? frameToMs(lastKf.frame_index, fpsVal) : null,
        model_version: visionModelVersionForKind(target.kind),
        machine_confidence: firstKf?.confidence ?? null,
      });
    }
    notify("info", `Marked Track #${trackId} as Not PII`);
  }

  /**
   * Reports a shield track the user believes was wrongly flagged: crops the padded box of
   * the track's most confident keyframe out of the original media, caps it to the 256px
   * contract bound, and uploads it as an opt-in vision hard negative for model improvement.
   * Every gate is enforced in the desktop shell before any byte leaves the machine — the
   * persisted telemetry opt-in, a configured backend, and the project's NDA privacy lock —
   * so this action never changes local redaction state; "Not PII" stays the local dismissal.
   */
  async function reportTrackFalsePositive(trackId: number): Promise<void> {
    const target = tracks().find((t) => t.track_id === trackId);
    if (!target) return;
    if (!isTauriRuntime()) {
      notify(
        "info",
        "False-positive reports need the desktop app with a configured TinyCut backend"
      );
      return;
    }
    try {
      const uploadId = await commands.reportShieldFalsePositive(
        project(),
        target,
        project().media
      );
      notify(
        "success",
        `Reported Track #${trackId} as a false positive (upload ${uploadId.slice(0, 8)}…) — thank you!`
      );
    } catch (err) {
      notify("error", `Could not report the false positive: ${String(err)}`);
    }
  }

  /**
   * Switches the blur back on for every privacy-flagged shield track that is
   * not currently blurred — the one-click "Blur all" chip and the command
   * palette. Tracks dismissed as Not PII and faces on the Creator Whitelist
   * are deliberate decisions and stay untouched; a re-scan or a stray toggle
   * off can no longer leave a flagged region playing unblurred. One undoable step.
   */
  function blurAllShieldTracks(): void {
    const pending = collectUnblurredShieldTracks(tracks(), trackVerdicts());
    if (pending.length === 0) {
      notify("info", "Every privacy track is already being blurred");
      return;
    }
    pushUndo("Blur every privacy track");
    const ids = new Set(pending);
    setTracks((prev) =>
      prev.map((t) => (ids.has(t.track_id) ? { ...t, enabled: true } : t))
    );
    notify(
      "success",
      `Blurring ${pending.length} unblurred ${
        pending.length === 1 ? "privacy track" : "privacy tracks"
      } — Ctrl/⌘+Z to undo`
    );
  }

  /**
   * Switches the blur off for every shield track that is actively blurring —
   * the one-click complement of "Blur all" for the inspector chip and the
   * command palette. Whitelisted faces and Not-PII dismissals never appear in
   * the set, so a bulk disarm cannot silently re-expose a track the user
   * deliberately kept unblurred, and a single row toggle re-arms any of them.
   * One undoable step.
   */
  function disarmAllShieldTracks(): void {
    const active = collectBlurredShieldTracks(tracks(), trackVerdicts());
    if (active.length === 0) {
      notify("info", "No privacy tracks are currently being blurred");
      return;
    }
    pushUndo("Stop blurring privacy tracks");
    const ids = new Set(active);
    setTracks((prev) =>
      prev.map((t) => (ids.has(t.track_id) ? { ...t, enabled: false } : t))
    );
    notify(
      "success",
      `Stopped blurring ${active.length} ${
        active.length === 1 ? "privacy track" : "privacy tracks"
      } — Ctrl/⌘+Z to undo`
    );
  }

  function toggleFaceWhitelist(trackId: number, label = "Host"): void {
    const targetTrack = tracks().find(
      (t) => t.track_id === trackId && t.kind === "face"
    );
    if (!targetTrack) return;
    const becomingWl = !targetTrack.whitelisted;
    pushUndo(
      becomingWl
        ? "Remove Creator Face from whitelist"
        : "Whitelist Creator Face"
    );
    setTracks((prev) =>
      prev.map((t) =>
        t.track_id === trackId && t.kind === "face"
          ? { ...t, whitelisted: becomingWl, enabled: !becomingWl }
          : t
      )
    );
    const media = project().media;
    const enrollmentId = `creator-${media.id}-${trackId}`;
    if (becomingWl) {
      setTrackVerdicts((v) => ({ ...v, [trackId]: "whitelisted" }));
      notify("success", `Whitelisted Creator Face #${trackId}`);
      if (isTauriRuntime() && !isDemoMedia()) {
        void commands
          .whitelistFaceFromTrack(media, targetTrack, label)
          .then((updated) => {
            setWhitelistedFaces(updated);
          })
          .catch((e) => {
            notify(
              "warning",
              `Face #${trackId} kept unblurred in this project (${String(e)})`
            );
          });
      }
    } else {
      setTrackVerdicts((v) => {
        const next = { ...v };
        delete next[trackId];
        return next;
      });
      notify("info", `Removed Face #${trackId} from Creator Whitelist`);
      if (isTauriRuntime() && !isDemoMedia()) {
        void commands
          .deleteWhitelistedFace(enrollmentId)
          .then((updated) => {
            setWhitelistedFaces(updated);
          })
          .catch(() => {});
      }
    }
  }

  function removeWhitelistedFace(face: WhitelistedFaceInfo): void {
    const mediaPrefix = `creator-${project().media.id}-`;
    const matchingTrackId = face.id.startsWith(mediaPrefix)
      ? Number.parseInt(face.id.slice(mediaPrefix.length), 10)
      : Number.NaN;

    const syncLocalTrack = () => {
      if (Number.isFinite(matchingTrackId)) {
        setTracks((prev) =>
          prev.map((t) =>
            t.track_id === matchingTrackId && t.kind === "face" && t.whitelisted
              ? { ...t, whitelisted: false, enabled: true }
              : t
          )
        );
        setTrackVerdicts((v) => {
          if (v[matchingTrackId] !== "whitelisted") return v;
          const next = { ...v };
          delete next[matchingTrackId];
          return next;
        });
        markDirty();
      }
    };

    if (isTauriRuntime()) {
      void commands
        .deleteWhitelistedFace(face.id)
        .then((updated) => {
          setWhitelistedFaces(updated);
          syncLocalTrack();
          notify("info", `Removed ${face.label} from Creator Whitelist`);
        })
        .catch((e) => {
          notify("error", `Remove failed: ${String(e)}`);
        });
    } else {
      setWhitelistedFaces((prev) => prev.filter((f) => f.id !== face.id));
      syncLocalTrack();
      notify("info", `Removed ${face.label} from Creator Whitelist`);
    }
  }

  function toggleTheme(): void {
    const next: StudioTheme = theme() === "light" ? "dark" : "light";
    setTheme(next);
    applyThemeToDocument(next === "light", true);
  }

  /**
   * Steps the interface text size one notch (⌘⌥↑ / ⌘⌥↓) and reports the new
   * size back, so a user who never opens Settings can still enlarge the whole UI
   * for readability. Persisted like every other setting, and clamped at both ends
   * instead of wrapping around.
   */
  function stepInterfaceTextSize(dir: 1 | -1): UiTextScaleChange {
    const before = settings().uiTextScale;
    const change = stepUiTextScaleWithReport(before, dir);
    if (change.unchanged) {
      notify(
        "info",
        dir > 0
          ? "Interface text is already at its largest step (Extra Large)"
          : "Interface text is already at its smallest step (Compact)"
      );
      return change;
    }
    updateSettings({ uiTextScale: change.id });
    notify("info", `Interface text size: ${change.label} (${change.percent})`);
    return change;
  }

  /**
   * Closes every sheet, palette, and menu overlay. Returns whether at least
   * one was open, so the global Escape handler can tell an overlay-absorbed
   * Esc from one that should fall through to the next dismiss step (the
   * NLE-style deselect of the current subtitle line).
   */
  function closeOverlays(): boolean {
    const wasOpen =
      showExportDrawer() ||
      showProjectMenu() ||
      showPrivacyMenu() ||
      showViewMenu() ||
      showShortcutsModal() ||
      showCommandPalette() ||
      showRetimeSheet() ||
      showHistorySheet() ||
      showSubtitleReplace();
    setShowExportDrawer(false);
    setShowProjectMenu(false);
    setShowPrivacyMenu(false);
    setShowViewMenu(false);
    setShowShortcutsModal(false);
    setShowCommandPalette(false);
    setShowRetimeSheet(false);
    setShowHistorySheet(false);
    setShowSubtitleReplace(false);
    return wasOpen;
  }

  /**
   * Builds the FFmpeg censor windows for every armed line. A line whose PII
   * occupies only part of the cue ("so anyway, my number is 0912 345 678,
   * give me a call") is narrowed to the spoken/printed span of the matched
   * words via the ASR word timings, so beeping or muting a number no longer
   * silences the whole sentence around it; lines without usable word timings,
   * or whose matches cannot be mapped back onto words, keep the whole-cue
   * window. The ±150 ms zero-leak padding still grows every window at the
   * export choke point either way.
   */
  function getAudioRedactionRanges(): AudioRedactRange[] {
    if (beepedSegments().size === 0) return [];
    // Pure builder (unit-tested): machine-only cues narrow to their PII words,
    // while any manual Spoken PII override (a flagged missed PII, or a manual
    // beep on a dismissed line) keeps the whole-cue window — the machine span
    // map cannot locate user-asserted PII, so narrowing there would export
    // the flagged words un-beeped.
    return buildAudioRedactionRanges(
      transcript().segments,
      Array.from(beepedSegments()),
      spokenPiiOverrides(),
      audioRedactMode(),
      spokenPiiOptionsFromSettings(settings())
    );
  }

  /**
   * Folds every run of overlapping Smart Auto-Cut spans into one span in a single undoable step
   * — the toolbar's "Tidy Cuts" chip and the command palette. A detected silence and a bad take
   * (or a hand-painted cut) frequently cover the same milliseconds; the exporter already removes
   * that region once, so merging only makes the timeline chips, the span count, and the
   * "seconds cut" readout agree with what the Cut EDL / keep ranges actually do. Merged spans
   * keep the strongest provenance in the run, so a hand-painted cut is never relabelled.
   */
  function tidyAutoCutSpans(): void {
    const result = tidyCutSpans(cutSpans());
    if (result.collapsed === 0) {
      notify("info", "No overlapping Smart Auto-Cut spans to merge");
      return;
    }
    pushUndo("Merge overlapping cut spans");
    setCutSpans(result.spans);
    setSelectedCutIndex(null);
    const n = result.collapsed;
    const totalSec = totalEnabledCutMs(
      result.spans,
      Math.max(1, project().media.duration_ms)
    );
    notify(
      "success",
      `Merged ${n} overlapping cut span${n === 1 ? "" : "s"} — ${(totalSec / 1000).toFixed(1)}s cut in total; Ctrl/⌘+Z to undo`
    );
  }

  /**
   * Writes the workspace to the local store.
   *
   * Returns whether the bytes on disk now match the workspace in memory. A
   * failure is no longer silent: it records the error, escalates the save
   * indicator, and schedules a bounded backoff retry, because a single wedged
   * SQLite write otherwise stopped autosave for the whole session.
   */
  async function persistWorkspaceNow(silent = false): Promise<boolean> {
    cancelSaveRetry();
    cancelAutosave();
    if (!isTauriRuntime() || isDemoMedia()) {
      resetSaveState();
      return true;
    }
    // The load guard: while a project's stored workspace could not be read,
    // no automatic write may replace it. A manual save is the user's explicit
    // intent to overwrite and always passes (clearing the guard on success).
    if (guardBlocksAutomaticWrite(workspaceGuard() !== null, silent)) {
      if (!guardPausedNotified) {
        guardPausedNotified = true;
        const notice = guardWritePausedNotice(project().title);
        notify(notice.tone, notice.message);
      }
      return false;
    }
    const proj = project();
    const overrideList: SpokenPiiOverride[] = Object.entries(
      spokenPiiOverrides()
    ).map(([segment_id, pii_kind]) => ({ segment_id, pii_kind }));
    const workspace: ProjectWorkspaceState = {
      project_id: proj.id,
      transcript: transcript(),
      tracks: tracks(),
      shield_config: shieldCfg(),
      beeped_segment_ids: Array.from(beepedSegments()),
      cut_spans: cutSpans(),
      spoken_pii_overrides: overrideList,
      manual_track_ids: Array.from(manualTrackIds()),
    };
    // Snapshot the generation *before* the await: any edit landing during the
    // write bumps it, and the write must then leave the unsaved flag alone.
    const startedAtGeneration = saveGeneration();
    const recovered = saveFailures() > 0;
    setSaveState("saving");
    try {
      await commands.saveProject(proj);
      await commands.saveWorkspaceState(workspace);
      const settle = resolveSaveSettle({
        startedAtGeneration,
        currentGeneration: saveGeneration(),
        ok: true,
      });
      setSaveFailures(0);
      setSaveError(null);
      setSaveRetryInMs(null);
      // A successful manual save replaces the stored row on purpose, so the
      // load guard retires with it; automatic saves can never reach here
      // while the guard is armed.
      if (!silent) setWorkspaceGuard(null);
      if (settle.clearDirty) {
        setDirtyRaw(false);
        setLastSavedAt(Date.now());
        setSaveState("saved");
      } else {
        // Newer edits arrived mid-write; the debounced autosave picks them up.
        setSaveState("unsaved");
      }
      const notice = resolveAutosaveNotice({
        failures: 0,
        retryInMs: null,
        recovered,
      });
      // A manual save reports its own outcome; only the silent autosave path
      // spends a toast on the recovery it just achieved.
      if (!silent) {
        notify("success", `Saved workspace for ${proj.title}`);
      } else if (notice) {
        notify(notice.tone, notice.message);
      }
      return settle.clearDirty;
    } catch (e) {
      const settle = resolveSaveSettle({
        startedAtGeneration,
        currentGeneration: saveGeneration(),
        ok: false,
        consecutiveFailures: saveFailures(),
      });
      const failureText = String(e);
      setSaveFailures(settle.consecutiveFailures);
      setSaveError(failureText);
      setSaveState(settle.state);
      if (settle.retryInMs !== null) scheduleSaveRetry(settle.retryInMs);
      const notice = resolveAutosaveNotice({
        failures: settle.consecutiveFailures,
        retryInMs: settle.retryInMs,
        recovered: false,
        // Pass the reason so the give-up toast tells the user what to fix
        // instead of only that something broke.
        lastError: failureText,
      });
      if (notice) notify(notice.tone, notice.message);
      // A manual save reports its own error verbatim; the silent autosave path
      // only speaks up on the first failure and when it gives up for good.
      if (!silent) notify("error", `Save failed: ${String(e)}`);
      return false;
    }
  }

  /**
   * Loads a project's workspace. Resolves `true` only when a workspace was really
   * read back from the local store, so a resume toast can tell the user whether
   * their edits came back or they landed on a fresh workspace. Resolves `false`
   * for a fresh workspace *and* for a switch the pending-flush safety net
   * blocked (see below); callers that announce success therefore verify the
   * project actually changed instead of trusting this return value alone.
   */
  async function loadProjectWorkspace(proj: Project): Promise<boolean> {
    if (dirty() && !isDemoMedia() && isTauriRuntime() && project().id !== proj.id) {
      const flushed = await persistWorkspaceNow(true);
      if (!flushed) {
        // The flush did not fully persist: the load guard is holding the
        // unreadable row back, the store just refused the write, or newer
        // edits landed mid-write. Switching now would drop the in-memory
        // edits, so the switch is blocked instead — nothing is mutated and
        // the toast carries the manual-save escape hatch ("Save & switch")
        // that the guard itself points to. The underlying save machinery has
        // already announced its first failure or give-up verbatim, so this
        // notice only has to explain the block and the way through it.
        const blocked = blockedSwitchNotice(project().title, proj.title);
        notify("warning", blocked.message, {
          label: "Save & switch",
          direction: "undo",
          shortcut: "",
          onActivate: () => {
            void saveAndSwitchTo(proj);
          },
        });
        return false;
      }
    }
    setProject(proj);
    const isDemo = proj.media.path === DEMO_MEDIA_PATH;
    setIsDemoMedia(isDemo);
    setLastProjectId(isDemo ? null : proj.id);
    setCurrentMs(0);
    setPlaying(false);
    setDrawingMaskKind(null);
    setUndoStack([]);
    setRedoStack([]);
    // A/B loop points are absolute timestamps of the previous media; carrying
    // them into another project would loop an unrelated passage.
    setLoopPointAMs(null);
    setLoopPointBMs(null);
    // Every open starts unguarded; the load below arms the guard only when
    // this project's stored workspace cannot be read.
    setWorkspaceGuard(null);
    guardPausedNotified = false;

    if (isDemo) {
      setPreviewProxyPath(null);
      setWaveformPeaks(sampleWaveformPeaks());
      return false;
    }

    hydrateMediaAssets(proj.media);

    if (isTauriRuntime()) {
      let saved: ProjectWorkspaceState | null = null;
      let loadFailed = false;
      try {
        saved = await commands.loadWorkspaceState(proj.id);
      } catch {
        // The stored workspace could not be read — a corrupt row or a store
        // hiccup, never a silent "no workspace yet". Open fresh, but guard the
        // stored row: automatic writes (autosave, save retries, the
        // project-switch flush) refuse to overwrite it until a manual save
        // replaces it on purpose, so one transient read failure can no longer
        // destroy the edits sitting in the database.
        loadFailed = true;
      }
      if (!loadFailed && saved && project().id === proj.id) {
        setTranscript(saved.transcript);
        setTracks(saved.tracks);
        setShieldCfg(saved.shield_config);
        setBeepedSegments(new Set(saved.beeped_segment_ids ?? []));
        setCutSpans(saved.cut_spans ?? []);
        const restoredOverrides: Record<string, string | null> = {};
        for (const ov of saved.spoken_pii_overrides ?? []) {
          restoredOverrides[ov.segment_id] = ov.pii_kind;
        }
        setSpokenPiiOverrides(restoredOverrides);
        setManualTrackIds(new Set(saved.manual_track_ids ?? []));
        setSelectedCutIndex(null);
        const verdicts: Record<number, TrackVerdict> = {};
        for (const t of saved.tracks) {
          if (t.whitelisted) verdicts[t.track_id] = "whitelisted";
        }
        setTrackVerdicts(verdicts);
        setSelectedSegmentId(saved.transcript.segments[0]?.id ?? null);
        setSelectedTrackId(saved.tracks[0]?.track_id ?? null);
        resetSaveState();
        return true;
      }
      if (loadFailed) {
        setWorkspaceGuard(proj.title);
        const notice = workspaceLoadGuardNotice(proj.title);
        notify(notice.tone, notice.message);
      }
    }

    // Fresh empty workspace for a newly opened real media file
    setTranscript({
      locale: proj.locale,
      asr_model_version: "whisper-base-q5_1",
      llm_model_version: null,
      segments: [],
    });
    setTracks([]);
    setTrackVerdicts({});
    setBeepedSegments(new Set<string>());
    setSpokenPiiOverrides({});
    setManualTrackIds(new Set<number>());
    setCutSpans([]);
    setSelectedCutIndex(null);
    setSelectedSegmentId(null);
    setSelectedTrackId(null);
    resetSaveState();
    return false;
  }

  /**
   * The "Save & switch" toast action behind a blocked project switch: saves the
   * current project by hand — the user's explicit intent, so it passes the load
   * guard and clears it on success — then performs the switch the blocked
   * request wanted. A failed save reports its own error verbatim and the user
   * stays put with the edits intact; a stale write leaves the newest edits to
   * the pending autosave, and the next attempt re-runs the same safe path.
   */
  async function saveAndSwitchTo(target: Project): Promise<void> {
    if (!(await persistWorkspaceNow(false))) return;
    await loadProjectWorkspace(target);
  }

  async function openMediaPath(path: string, isNdaPrivate: boolean): Promise<boolean> {
    const p = path.trim();
    if (!p) {
      notify("warning", "Enter a local video or audio path");
      return false;
    }
    if (isTauriRuntime()) {
      try {
        const proj = await commands.openProjectFromPath(p, isNdaPrivate);
        setRecentProjects((rec) => [proj, ...rec.filter((x) => x.id !== proj.id)]);
        await loadProjectWorkspace(proj);
        if (project().id !== proj.id) {
          // The switch was blocked: the previous project's unsaved edits are
          // not safely on disk. The block notice already told the user and
          // carries the "Save & switch" retry; the newly opened project stays
          // in recents for the next attempt.
          return false;
        }
        notify(
          "success",
          `Opened ${proj.title} (${proj.media.width}×${proj.media.height} · ${Math.round(safeFrameRate(proj.media.fps))}fps)`
        );
        return true;
      } catch (e) {
        notify("error", `Open failed: ${String(e)}`);
        return false;
      }
    }
    const fname = p.split(/[\\/]/).pop() ?? "project";
    const title = fname.split(".")[0] || "project";
    const proj: Project = {
      id: newUuid(),
      title,
      media: sampleMedia(p),
      is_nda_private: isNdaPrivate,
      inference_mode: "local",
      locale: settings().defaultLocale || "en-US",
      content_domain: "creator",
    };
    setProject(proj);
    setRecentProjects((rec) => [proj, ...rec]);
    notify("info", `Loaded '${title}' (browser preview)`);
    return true;
  }

  /** Probes an object-URL blob for truthful duration & dimensions in the browser preview. */
  function probeMediaBlob(
    url: string,
    mime: string
  ): Promise<{ durationMs: number; width: number; height: number }> {
    return new Promise((resolve) => {
      const fallback = { durationMs: 60_000, width: 1280, height: 720 };
      const isAudio = mime.startsWith("audio/");
      const probe = document.createElement(
        isAudio ? "audio" : "video"
      ) as HTMLVideoElement;
      let settled = false;
      const timer = window.setTimeout(() => finish(fallback), 4000);
      const finish = (meta: { durationMs: number; width: number; height: number }) => {
        if (settled) return;
        settled = true;
        window.clearTimeout(timer);
        probe.onloadedmetadata = null;
        probe.onerror = null;
        probe.removeAttribute("src");
        resolve(meta);
      };
      probe.preload = "metadata";
      probe.muted = true;
      probe.onloadedmetadata = () => {
        const durationMs = Number.isFinite(probe.duration)
          ? Math.round(probe.duration * 1000)
          : fallback.durationMs;
        finish({
          durationMs: Math.max(500, durationMs),
          width: probe.videoWidth > 0 ? probe.videoWidth : fallback.width,
          height: probe.videoHeight > 0 ? probe.videoHeight : fallback.height,
        });
      };
      probe.onerror = () => finish(fallback);
      probe.src = url;
    });
  }

  let lastBlobUrl: string | null = null;

  /**
   * Browser runtime: opens a dropped File as a real preview project backed by
   * an object URL, with probed duration & dimensions so the timeline is truthful.
   */
  async function openBrowserMediaFile(file: File): Promise<boolean> {
    const url = URL.createObjectURL(file);
    const meta = await probeMediaBlob(url, file.type);
    if (lastBlobUrl) URL.revokeObjectURL(lastBlobUrl);
    lastBlobUrl = url;

    const title = file.name.replace(/\.[^.]+$/, "") || "dropped media";
    const proj: Project = {
      id: newUuid(),
      title,
      media: {
        id: newUuid(),
        path: url,
        duration_ms: meta.durationMs,
        width: meta.width,
        height: meta.height,
        fps: 30.0,
      },
      is_nda_private: settings().defaultNdaPrivate,
      inference_mode: "local",
      locale: settings().defaultLocale || "en-US",
      content_domain: "creator",
    };
    setProject(proj);
    setIsDemoMedia(false);
    setRecentProjects((rec) =>
      [proj, ...rec.filter((x) => x.id !== proj.id)].slice(0, 12)
    );
    setTranscript({
      locale: proj.locale,
      asr_model_version: "whisper-base-q5_1",
      llm_model_version: null,
      segments: [],
    });
    setTracks([]);
    setTrackVerdicts({});
    setBeepedSegments(new Set<string>());
    setSpokenPiiOverrides({});
    setManualTrackIds(new Set<number>());
    setCutSpans([]);
    setSelectedCutIndex(null);
    setSelectedSegmentId(null);
    setSelectedTrackId(null);
    setPreviewProxyPath(url);
    setWaveformPeaks(null);
    setCurrentMs(0);
    setSeekNonce((n) => n + 1);
    setPlaying(false);
    setUndoStack([]);
    setRedoStack([]);
    resetSaveState();
    notify(
      "success",
      `Loaded '${title}' (${meta.width}×${meta.height} browser preview)`
    );
    return true;
  }

  /** Hydrates preview proxy and real waveform peaks for a real local media file in Tauri. */
  function hydrateMediaAssets(media: MediaRef): void {
    setPreviewProxyPath(null);
    setWaveformPeaks(null);
    const mediaPath = media.path;
    if (!isTauriRuntime() || !mediaPath.trim()) return;
    const cfg = settings();

    if (cfg.enablePreviewProxy) {
      void commands
        .preparePreviewProxy(media)
        .then((proxy) => {
          if (proxy && project().media.path === mediaPath) {
            setPreviewProxyPath(proxy);
          }
        })
        .catch(() => {
          // Fallback to direct source path via convertFileSrc
        });
    }

    if (cfg.enableWaveformExtraction) {
      void commands
        .extractWaveform(media, 160)
        .then((peaks) => {
          if (peaks.length > 0 && project().media.path === mediaPath) {
            setWaveformPeaks(peaks);
          }
        })
        .catch(() => {
          // Fallback to synthetic waveform
        });
    }
  }

  function loadDemo(): void {
    const proj = sampleProject();
    const tr = sampleTranscript();
    const trk = sampleTracks();
    setProject(proj);
    setIsDemoMedia(true);
    // The demo is not a real project: drop the resume pointer so the next launch
    // does not try to reopen a workspace that only exists in memory.
    setLastProjectId(null);
    setPreviewProxyPath(null);
    setWaveformPeaks(sampleWaveformPeaks());
    setTranscript(tr);
    setTracks(trk);
    setTrackVerdicts(sampleTrackVerdicts(trk));
    setBeepedSegments(new Set<string>());
    setSpokenPiiOverrides({});
    setManualTrackIds(new Set<number>());
    setCutSpans([]);
    setSelectedCutIndex(null);
    setDrawingMaskKind(null);
    setSelectedSegmentId(tr.segments[0]?.id ?? null);
    setSelectedTrackId(trk[0]?.track_id ?? null);
    setCurrentMs(1_200);
    setSeekNonce((n) => n + 1);
    setPlaying(false);
    setUndoStack([]);
    setRedoStack([]);
    resetSaveState();
    notify("info", "Loaded TinyCut composite demo project");
  }

  return {
    // Active Project & Media
    project,
    setProject,
    recentProjects,
    setRecentProjects,
    isDemoMedia,
    setIsDemoMedia,
    videoReady,
    setVideoReady,
    dirty,
    // Inspector forms and the shield tweak path call `setDirty(true)` directly;
    // routing it through `markDirty` keeps their edits inside the same generation
    // accounting as the undo stack, so a save in flight can never claim work it
    // snapshotted before it happened.
    setDirty,
    markDirty,
    saveState,
    saveGeneration,
    saveFailures,
    saveRetryInMs,
    saveError,
    lastSavedAt,
    previewProxyPath,
    setPreviewProxyPath,
    waveformPeaks,
    setWaveformPeaks,
    hydrateMediaAssets,
    persistWorkspaceNow,
    loadProjectWorkspace,
    openMediaPath,
    openBrowserMediaFile,

    // Playback & Selection
    currentMs,
    setCurrentMs,
    seekNonce,
    playing,
    setPlaying,
    playbackRate,
    setPlaybackRate,
    loopPlayback,
    setLoopPlayback,
    loopPointAMs,
    loopPointBMs,
    abLoopRegion,
    setABLoopPointAtPlayhead,
    clearABLoop,
    previewMuted,
    setPreviewMuted,
    setPreviewVolume,
    selectedSegmentId,
    setSelectedSegmentId,
    selectedTrackId,
    setSelectedTrackId,

    // Workspace Mode & UI Panels
    mode,
    setMode,
    lastEditorMode,
    theme,
    setTheme,
    settings,
    updateSettings,
    recordCommandUsage,
    setLastProjectId,
    restoreLastSession,
    refreshStudioSettings,
    resetAllSettings,
    showExportDrawer,
    setShowExportDrawer,
    showProjectMenu,
    setShowProjectMenu,
    showPrivacyMenu,
    setShowPrivacyMenu,
    showViewMenu,
    setShowViewMenu,
    showShortcutsModal,
    setShowShortcutsModal,
    showCommandPalette,
    setShowCommandPalette,
    showHistorySheet,
    setShowHistorySheet,
    editingText,
    setEditingText,

    // Subtitles, Glossary & Smart Auto-Cut
    transcript,
    setTranscript,
    showDiffs,
    setShowDiffs,
    showSubtitlesOverlay,
    setShowSubtitlesOverlay,
    subFilter,
    setSubFilter,
    subOnlyPii,
    setSubOnlyPii,
    glossary,
    setGlossary,
    beepedSegments,
    setBeepedSegments,
    spokenPiiOverrides,
    setSpokenPiiOverrides,
    carryPiiMarksOnSegmentSplit,
    audioRedactMode,
    setAudioRedactMode,
    getAudioRedactionRanges,
    cutSpans,
    setCutSpans,
    selectedCutIndex,
    setSelectedCutIndex,
    tidyAutoCutSpans,
    skipCutsOnPlayback,
    setSkipCutsOnPlayback,

    // Per-Feature Manual Edit Modes
    subtitlesManualEdit,
    setSubtitlesManualEdit,
    shieldManualEdit,
    setShieldManualEdit,
    autoCutManualEdit,
    setAutoCutManualEdit,
    glossaryManualEdit,
    setGlossaryManualEdit,

    // Timeline View
    timelineZoom,
    setTimelineZoom,
    timelineSnap,
    setTimelineSnap,
    fitTimelineToView,

    // Privacy Shield
    shieldCfg,
    setShieldCfg,
    tracks,
    setTracks,
    trackVerdicts,
    setTrackVerdicts,
    whitelistedFaces,
    setWhitelistedFaces,
    manualTrackIds,
    setManualTrackIds,
    drawingMaskKind,
    setDrawingMaskKind,
    showMasks,
    setShowMasks,
    showZeroLeakMargin,
    setShowZeroLeakMargin,
    optInTelemetry,
    setOptInTelemetry,
    pendingFeedbackCount,
    setPendingFeedbackCount,
    recentFeedback,
    canCollectFeedback,
    refreshTelemetryStatus,
    setTelemetryOptIn,
    clearCollectedFeedback,
    eraseAllTelemetry,
    syncTelemetryQueue,
    recordLabelCorrection,
    visionModelVersionForKind,
    markTrackNotPii,
    reportTrackFalsePositive,
    blurAllShieldTracks,
    disarmAllShieldTracks,

    // Subtitle segment actions
    deleteSegmentById,
    dedupeSubtitleSegments,
    mergeSplitSubtitleLines,
    stripFillerWords,
    resolveSubtitleOverlaps,
    fixTooFastSubtitleDurations,
    fixTooShortSubtitleDurations,
    fixLongSubtitleLines,
    capitalizeSubtitleLines,
    duplicateSegmentById,
    insertSubtitleCueAtPlayhead,
    insertSubtitleCueAtTime,
    toggleBeepForSegment,
    toggleBeepForSelectedSegment,
    armAllSpokenPii,
    disarmAllSpokenPii,
    jumpToAdjacentSpokenPii,
    jumpToAdjacentShieldTrack,
    moveSegmentById,
    copySelectedSegmentText,
    focusSubtitleFilter,
    openSubtitleReplace,
    replaceAllSubtitleSearch,
    replaceFirstSubtitleSearch,
    showSubtitleReplace,
    setShowSubtitleReplace,
    shiftAllSubtitles,
    showRetimeSheet,
    setShowRetimeSheet,

    // Export Drawer
    exportFormat,
    setExportFormat,
    exportStripFillers,
    setExportStripFillers,
    exportIncludeSpeaker,
    setExportIncludeSpeaker,
    exportApplyCuts,
    setExportApplyCuts,
    exportMaxChars,
    setExportMaxChars,
    subtitleStyle,
    setSubtitleStyle,
    exportCopied,
    setExportCopied,

    // Local Lightweight Models
    models,
    setModels,
    modelIntegrity,
    setModelIntegrity,

    // Preview Proxy Cache Storage
    previewCacheUsage,
    refreshPreviewCacheUsage,
    clearPreviewCache,
    describePreviewCacheUsage,

    // Status, Jobs, Progress & Toasts
    busyJob,
    setBusyJob,
    clearBusyJob,
    jobProgress,
    setJobProgress,
    statusMsg,
    setStatusMsg,
    toasts,
    toastPaused,
    toastRemainingMs,
    holdToast,
    releaseToast,
    dismissToast,
    notify,

    // Undo / Redo
    undoStack,
    redoStack,
    pushUndo,
    undo,
    redo,
    jumpHistory,

    // Actions
    seekMs,
    togglePlay,
    segmentPreviewEndMs,
    setSegmentPreviewEndMs,
    playSelectedSegment,
    toggleTheme,
    stepInterfaceTextSize,
    toggleFaceWhitelist,
    removeWhitelistedFace,
    closeOverlays,
    loadDemo,
  };
}

export type StudioState = ReturnType<typeof createStudioState>;

export const StudioContext = createContext<StudioState>();

export function useStudio(): StudioState {
  const ctx = useContext(StudioContext);
  if (!ctx) {
    throw new Error("useStudio must be called within StudioContext.Provider");
  }
  return ctx;
}
