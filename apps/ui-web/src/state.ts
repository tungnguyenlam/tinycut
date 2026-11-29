import { createContext, createSignal, useContext } from "solid-js";
import type {
  AudioRedactMode,
  AudioRedactRange,
  CutSpan,
  GlossaryEntry,
  MediaRef,
  ModelInstallStatus,
  Project,
  ProjectWorkspaceState,
  RedactionKind,
  RedactionTrack,
  ShieldConfig,
  Transcript,
  WhitelistedFaceInfo,
} from "./bindings";
import { defaultLightweightModels } from "./domainExt";
import {
  applyThemeToDocument,
  commands,
  detectInitialIsLight,
  isTauriRuntime,
  type JobProgressPayload,
} from "./bridge";

export type StudioMode = "subtitles" | "shield" | "glossary" | "media";
export type StudioTheme = "light" | "dark";
export type TrackVerdict = "not_pii" | "whitelisted";
export type ToastSeverity = "info" | "success" | "warning" | "error";

export interface ToastItem {
  id: number;
  severity: ToastSeverity;
  message: string;
}

export type ExportFormat = "srt" | "ass" | "fcpxml" | "premiere_xml" | "edl";

export interface ExportFormatInfo {
  id: ExportFormat;
  label: string;
  hint: string;
  extension: string;
}

export const EXPORT_FORMATS: ExportFormatInfo[] = [
  { id: "srt", label: "SRT", hint: "YouTube, CapCut, universal", extension: "srt" },
  { id: "ass", label: "ASS", hint: "Styled bilingual burn-in", extension: "ass" },
  {
    id: "fcpxml",
    label: "FCPXML",
    hint: "Final Cut Pro 10.6+ titles",
    extension: "fcpxml",
  },
  {
    id: "premiere_xml",
    label: "Premiere XML",
    hint: "XMEML v5 timeline markers",
    extension: "xml",
  },
  { id: "edl", label: "DaVinci EDL", hint: "CMX 3600 Resolve / Pro", extension: "edl" },
];

export function getExportFormatInfo(fmt: ExportFormat): ExportFormatInfo {
  return EXPORT_FORMATS.find((f) => f.id === fmt) ?? EXPORT_FORMATS[0];
}

export interface UndoSnapshot {
  transcript: Transcript;
  tracks: RedactionTrack[];
  trackVerdicts: Record<number, TrackVerdict>;
  beepedSegments: string[];
  cutSpans: CutSpan[];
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
    duration_ms: 45_021,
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
    locale: "vi-VN",
    content_domain: "street_vlog",
  };
}

export function sampleGlossary(): GlossaryEntry[] {
  return [
    { spoken_variant: "vai cô đing", preferred_term: "Vibe Coding", hit_count: 5 },
    { spoken_variant: "cờ lao cốt", preferred_term: "Claude Code", hit_count: 4 },
    { spoken_variant: "đà vĩnh xi", preferred_term: "DaVinci Resolve", hit_count: 2 },
    { spoken_variant: "tai ni cắt", preferred_term: "TinyCut", hit_count: 3 },
  ];
}

export function sampleTranscript(): Transcript {
  return {
    locale: "vi-VN",
    asr_model_version: "whisper-base-q5_1",
    llm_model_version: "qwen2.5-0.5b-instruct-q4_k_m",
    segments: [
      {
        id: newUuid(),
        start_ms: 400,
        end_ms: 5_300,
        raw_asr: "ờ, mình là quốc anh làm áp mô bai bằng ai a gần và vai cô đing",
        llm_draft: "Mình là Quốc Anh, làm app mobile bằng AI Agent và Vibe Coding.",
        text: "Mình là Quốc Anh — làm app mobile bằng AI Agent & Vibe Coding.",
        speaker: "Host",
        words: [],
      },
      {
        id: newUuid(),
        start_ms: 5_700,
        end_ms: 10_700,
        raw_asr: "từ cờ lao cốt đến phụ đề song ngữ và từ điển riêng trên tai ni cắt",
        llm_draft: "Từ Claude Code đến phụ đề song ngữ và từ điển riêng trên TinyCut.",
        text: "Từ Claude Code đến phụ đề song ngữ & từ điển riêng trên TinyCut.",
        speaker: "Host",
        words: [],
      },
      {
        id: newUuid(),
        start_ms: 11_300,
        end_ms: 16_300,
        raw_asr: "giờ cao điểm sài gòn tự động che biển số ô tô một dòng và xe máy hai dòng",
        llm_draft: "Giờ cao điểm Sài Gòn: tự động che biển số ô tô 1 dòng & xe máy 2 dòng.",
        text: "Giờ cao điểm Sài Gòn: tự động che biển số ô tô 1 dòng & xe máy 2 dòng.",
        speaker: "Host",
        words: [],
      },
      {
        id: newUuid(),
        start_ms: 16_800,
        end_ms: 21_700,
        raw_asr: "bắt dính nhiều góc quay đường phố với lề an toàn mười phần trăm",
        llm_draft: "Bắt dính nhiều góc quay đường phố với Zero-Leak +10% margin.",
        text: "Bắt dính nhiều góc quay đường phố với Zero-Leak +10% margin.",
        speaker: "Host",
        words: [],
      },
      {
        id: newUuid(),
        start_ms: 22_300,
        end_ms: 27_300,
        raw_asr: "giữ nguyên mặt host với cơ ri ây tờ oai lít, tự làm mờ người qua đường",
        llm_draft: "Giữ nguyên mặt Host với Creator Whitelist, tự làm mờ người qua đường.",
        text: "Giữ nguyên mặt Host với Creator Whitelist, tự làm mờ người qua đường.",
        speaker: "Host",
        words: [],
      },
      {
        id: newUuid(),
        start_ms: 27_800,
        end_ms: 32_600,
        raw_asr: "nhắn qua số 0901 234 567 hoặc mở đà vĩnh xi để xuất bản sạch nha",
        llm_draft: "Nhắn qua số 0901 234 567 hoặc mở DaVinci Resolve để xuất bản sạch nha.",
        text: "Nhắn qua số 0901 234 567 hoặc mở DaVinci Resolve để xuất bản sạch nha.",
        speaker: "Host",
        words: [],
      },
      {
        id: newUuid(),
        start_ms: 33_400,
        end_ms: 38_700,
        raw_asr: "quay màn hình gmail tự động ẩn địa chỉ email và tab nhạy cảm",
        llm_draft: "Quay màn hình Gmail: tự động ẩn địa chỉ email & tab nhạy cảm.",
        text: "Quay màn hình Gmail: tự động ẩn địa chỉ email & tab nhạy cảm.",
        speaker: "Host",
        words: [],
      },
      {
        id: newUuid(),
        start_ms: 39_200,
        end_ms: 44_600,
        raw_asr: "che mật khẩu, địa chỉ checkout, biến môi trường chấm en vờ và api key",
        llm_draft: "Che mật khẩu, địa chỉ checkout, MONGODB_URL trong .env & API key.",
        text: "Che mật khẩu, địa chỉ checkout, MONGODB_URL trong .env & API key.",
        speaker: "Host",
        words: [],
      },
    ],
  };
}

/** 30fps * 45s = 1350 frames */
export function sampleTracks(): RedactionTrack[] {
  return [
    {
      track_id: 1,
      kind: "face",
      enabled: false,
      whitelisted: true,
      keyframes: [
        { frame_index: 0, bbox: { x: 0.67, y: 0.27, w: 0.16, h: 0.29 }, confidence: 0.98 },
        { frame_index: 80, bbox: { x: 0.67, y: 0.27, w: 0.16, h: 0.29 }, confidence: 0.98 },
        { frame_index: 164, bbox: { x: 0.67, y: 0.27, w: 0.16, h: 0.29 }, confidence: 0.97 },
      ],
    },
    {
      track_id: 2,
      kind: "license_plate",
      enabled: true,
      whitelisted: false,
      keyframes: [
        { frame_index: 330, bbox: { x: 0.72, y: 0.57, w: 0.07, h: 0.055 }, confidence: 0.96 },
        { frame_index: 390, bbox: { x: 0.735, y: 0.575, w: 0.065, h: 0.05 }, confidence: 0.95 },
        { frame_index: 494, bbox: { x: 0.74, y: 0.58, w: 0.065, h: 0.05 }, confidence: 0.93 },
      ],
    },
    {
      track_id: 3,
      kind: "face",
      enabled: false,
      whitelisted: true,
      keyframes: [
        { frame_index: 660, bbox: { x: 0.42, y: 0.16, w: 0.16, h: 0.28 }, confidence: 0.97 },
        { frame_index: 740, bbox: { x: 0.43, y: 0.17, w: 0.16, h: 0.28 }, confidence: 0.96 },
        { frame_index: 824, bbox: { x: 0.42, y: 0.16, w: 0.16, h: 0.28 }, confidence: 0.96 },
      ],
    },
    {
      track_id: 4,
      kind: "face",
      enabled: true,
      whitelisted: false,
      keyframes: [
        { frame_index: 825, bbox: { x: 0.36, y: 0.67, w: 0.07, h: 0.12 }, confidence: 0.91 },
        { frame_index: 905, bbox: { x: 0.36, y: 0.67, w: 0.07, h: 0.12 }, confidence: 0.9 },
        { frame_index: 989, bbox: { x: 0.36, y: 0.67, w: 0.07, h: 0.12 }, confidence: 0.89 },
      ],
    },
    {
      track_id: 5,
      kind: "screen_pii",
      enabled: true,
      whitelisted: false,
      keyframes: [
        { frame_index: 990, bbox: { x: 0.33, y: 0.51, w: 0.21, h: 0.045 }, confidence: 0.97 },
        { frame_index: 1080, bbox: { x: 0.33, y: 0.51, w: 0.21, h: 0.045 }, confidence: 0.96 },
        { frame_index: 1169, bbox: { x: 0.33, y: 0.51, w: 0.21, h: 0.045 }, confidence: 0.96 },
      ],
    },
    {
      track_id: 6,
      kind: "screen_pii",
      enabled: true,
      whitelisted: false,
      keyframes: [
        { frame_index: 990, bbox: { x: 0.03, y: 0.045, w: 0.135, h: 0.035 }, confidence: 0.94 },
        { frame_index: 1169, bbox: { x: 0.03, y: 0.045, w: 0.135, h: 0.035 }, confidence: 0.94 },
      ],
    },
    {
      track_id: 7,
      kind: "screen_pii",
      enabled: true,
      whitelisted: false,
      keyframes: [
        { frame_index: 1170, bbox: { x: 0.675, y: 0.255, w: 0.15, h: 0.04 }, confidence: 0.95 },
        { frame_index: 1349, bbox: { x: 0.675, y: 0.255, w: 0.15, h: 0.04 }, confidence: 0.94 },
      ],
    },
  ];
}

// ============================================================================
// Reactive Studio State Store
// ============================================================================

export function createStudioState() {
  const demoProject = sampleProject();
  const demoTranscript = sampleTranscript();
  const firstSeg = demoTranscript.segments[0]?.id ?? null;

  const initialTheme: StudioTheme = detectInitialIsLight() ? "light" : "dark";
  applyThemeToDocument(initialTheme === "light", false);

  // Active Project & Media
  const [project, setProject] = createSignal<Project>(demoProject);
  const [recentProjects, setRecentProjects] = createSignal<Project[]>([demoProject]);
  const [isDemoMedia, setIsDemoMedia] = createSignal<boolean>(true);
  const [videoReady, setVideoReady] = createSignal<boolean>(false);
  const [dirty, setDirty] = createSignal<boolean>(false);
  const [previewProxyPath, setPreviewProxyPath] = createSignal<string | null>(null);
  const [waveformPeaks, setWaveformPeaks] = createSignal<number[] | null>(null);

  // Playback & Selection
  const [currentMs, setCurrentMs] = createSignal<number>(1_200);
  const [playing, setPlaying] = createSignal<boolean>(false);
  const [playbackRate, setPlaybackRate] = createSignal<number>(1.0);
  const [selectedSegmentId, setSelectedSegmentId] = createSignal<string | null>(firstSeg);
  const [selectedTrackId, setSelectedTrackId] = createSignal<number | null>(1);

  // Workspace Mode & UI Panels
  const [mode, setMode] = createSignal<StudioMode>("subtitles");
  const [theme, setTheme] = createSignal<StudioTheme>(initialTheme);
  const [showExportDrawer, setShowExportDrawer] = createSignal<boolean>(false);
  const [showProjectMenu, setShowProjectMenu] = createSignal<boolean>(false);
  const [showPrivacyMenu, setShowPrivacyMenu] = createSignal<boolean>(false);
  const [showViewMenu, setShowViewMenu] = createSignal<boolean>(false);
  const [showShortcutsModal, setShowShortcutsModal] = createSignal<boolean>(false);
  const [editingText, setEditingText] = createSignal<boolean>(false);

  // Subtitles, Glossary & Smart Auto-Cut
  const [transcript, setTranscript] = createSignal<Transcript>(demoTranscript);
  const [showDiffs, setShowDiffs] = createSignal<boolean>(true);
  const [showSubtitlesOverlay, setShowSubtitlesOverlay] = createSignal<boolean>(true);
  const [subFilter, setSubFilter] = createSignal<string>("");
  const [subOnlyPii, setSubOnlyPii] = createSignal<boolean>(false);
  const [glossary, setGlossary] = createSignal<GlossaryEntry[]>(sampleGlossary());
  const [beepedSegments, setBeepedSegments] = createSignal<Set<string>>(new Set());
  const [audioRedactMode, setAudioRedactMode] = createSignal<AudioRedactMode>("beep");
  const [cutSpans, setCutSpans] = createSignal<CutSpan[]>([]);
  const [skipCutsOnPlayback, setSkipCutsOnPlayback] = createSignal<boolean>(false);

  // Timeline View
  const [timelineZoom, setTimelineZoom] = createSignal<number>(36.0);
  const [timelineSnap, setTimelineSnap] = createSignal<boolean>(true);

  // Privacy Shield
  const [shieldCfg, setShieldCfg] = createSignal<ShieldConfig>({
    detect_plates: true,
    detect_faces: true,
    detect_screen_pii: true,
    detect_qr: true,
    blur_style: "gaussian",
    spatial_padding_ratio: 0.1,
    temporal_padding_frames: 3,
  });
  const [tracks, setTracks] = createSignal<RedactionTrack[]>(sampleTracks());
  const [trackVerdicts, setTrackVerdicts] = createSignal<Record<number, TrackVerdict>>({
    1: "whitelisted",
    3: "whitelisted",
  });
  const [whitelistedFaces, setWhitelistedFaces] = createSignal<WhitelistedFaceInfo[]>([]);
  const [drawingMaskKind, setDrawingMaskKind] = createSignal<RedactionKind | null>(null);
  const [showMasks, setShowMasks] = createSignal<boolean>(true);
  const [showZeroLeakMargin, setShowZeroLeakMargin] = createSignal<boolean>(true);
  const [optInTelemetry, setOptInTelemetry] = createSignal<boolean>(false);

  // Export Drawer
  const [exportFormat, setExportFormat] = createSignal<ExportFormat>("srt");
  const [exportStripFillers, setExportStripFillers] = createSignal<boolean>(true);
  const [exportIncludeSpeaker, setExportIncludeSpeaker] = createSignal<boolean>(false);
  const [exportApplyCuts, setExportApplyCuts] = createSignal<boolean>(false);
  const [exportMaxChars, setExportMaxChars] = createSignal<number>(42);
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

  // Status, Jobs, Progress & Toasts
  const [busyJob, setBusyJob] = createSignal<string | null>(null);
  const [jobProgress, setJobProgress] = createSignal<JobProgressPayload | null>(null);
  const [statusMsg, setStatusMsg] = createSignal<[ToastSeverity, string]>([
    "success",
    "Ready — 100% local & offline (TinyCut Demo)",
  ]);
  const [toasts, setToasts] = createSignal<ToastItem[]>([]);
  let nextToastId = 1;

  // Undo / Redo History
  const [undoStack, setUndoStack] = createSignal<UndoSnapshot[]>([]);
  const [redoStack, setRedoStack] = createSignal<UndoSnapshot[]>([]);

  function snapshot(): UndoSnapshot {
    return {
      transcript: structuredClone(transcript()),
      tracks: structuredClone(tracks()),
      trackVerdicts: { ...trackVerdicts() },
      beepedSegments: Array.from(beepedSegments()),
      cutSpans: structuredClone(cutSpans()),
    };
  }

  function pushUndo(): void {
    const snap = snapshot();
    setUndoStack((prev) => {
      const next = [...prev, snap];
      return next.length > 50 ? next.slice(next.length - 50) : next;
    });
    setRedoStack([]);
    setDirty(true);
  }

  function undo(): void {
    const stack = undoStack();
    if (stack.length === 0) return;
    const prev = stack[stack.length - 1];
    setUndoStack(stack.slice(0, -1));
    setRedoStack((r) => [...r, snapshot()]);
    setTranscript(prev.transcript);
    setTracks(prev.tracks);
    setTrackVerdicts(prev.trackVerdicts);
    setBeepedSegments(new Set(prev.beepedSegments));
    setCutSpans(prev.cutSpans);
    notify("info", "Undid last edit");
  }

  function redo(): void {
    const stack = redoStack();
    if (stack.length === 0) return;
    const next = stack[stack.length - 1];
    setRedoStack(stack.slice(0, -1));
    setUndoStack((u) => [...u, snapshot()]);
    setTranscript(next.transcript);
    setTracks(next.tracks);
    setTrackVerdicts(next.trackVerdicts);
    setBeepedSegments(new Set(next.beepedSegments));
    setCutSpans(next.cutSpans);
    notify("info", "Redid edit");
  }

  function notify(severity: ToastSeverity, message: string): void {
    setStatusMsg([severity, message]);
    const id = nextToastId++;
    setToasts((prev) => {
      const next = [...prev, { id, severity, message }];
      return next.length > 3 ? next.slice(next.length - 3) : next;
    });
  }

  function dismissToast(id: number): void {
    setToasts((prev) => prev.filter((t) => t.id !== id));
  }

  function seekMs(ms: number): void {
    const dur = Math.max(1, project().media.duration_ms);
    setCurrentMs(Math.max(0, Math.min(dur, Math.round(ms))));
  }

  function togglePlay(): void {
    const now = playing();
    if (!now) {
      const dur = project().media.duration_ms;
      if (currentMs() >= Math.max(0, dur - 50)) {
        setCurrentMs(0);
      }
    }
    setPlaying(!now);
  }

  function toggleTheme(): void {
    const next: StudioTheme = theme() === "light" ? "dark" : "light";
    setTheme(next);
    applyThemeToDocument(next === "light", true);
  }

  function closeOverlays(): void {
    setShowExportDrawer(false);
    setShowProjectMenu(false);
    setShowPrivacyMenu(false);
    setShowViewMenu(false);
    setShowShortcutsModal(false);
  }

  function getAudioRedactionRanges(): AudioRedactRange[] {
    const armed = beepedSegments();
    const redactMode = audioRedactMode();
    if (armed.size === 0) return [];
    return transcript()
      .segments.filter((s) => armed.has(s.id) && s.end_ms > s.start_ms)
      .map((s) => ({
        start_ms: s.start_ms,
        end_ms: s.end_ms,
        mode: redactMode,
      }))
      .sort((a, b) => a.start_ms - b.start_ms);
  }

  async function persistWorkspaceNow(silent = false): Promise<void> {
    if (!isTauriRuntime() || isDemoMedia()) {
      setDirty(false);
      return;
    }
    const proj = project();
    const workspace: ProjectWorkspaceState = {
      project_id: proj.id,
      transcript: transcript(),
      tracks: tracks(),
      shield_config: shieldCfg(),
      beeped_segment_ids: Array.from(beepedSegments()),
      cut_spans: cutSpans(),
    };
    try {
      await commands.saveProject(proj);
      await commands.saveWorkspaceState(workspace);
      setDirty(false);
      if (!silent) {
        notify("success", `Saved workspace for ${proj.title}`);
      }
    } catch (e) {
      if (!silent) {
        notify("error", `Save failed: ${String(e)}`);
      }
    }
  }

  async function loadProjectWorkspace(proj: Project): Promise<void> {
    setProject(proj);
    const isDemo = proj.media.path === DEMO_MEDIA_PATH;
    setIsDemoMedia(isDemo);
    setCurrentMs(0);
    setPlaying(false);
    setDrawingMaskKind(null);
    setUndoStack([]);
    setRedoStack([]);

    if (isDemo) {
      setPreviewProxyPath(null);
      setWaveformPeaks(null);
      return;
    }

    hydrateMediaAssets(proj.media);

    if (isTauriRuntime()) {
      try {
        const saved = await commands.loadWorkspaceState(proj.id);
        if (saved && project().id === proj.id) {
          setTranscript(saved.transcript);
          setTracks(saved.tracks);
          setShieldCfg(saved.shield_config);
          setBeepedSegments(new Set(saved.beeped_segment_ids ?? []));
          setCutSpans(saved.cut_spans ?? []);
          const verdicts: Record<number, TrackVerdict> = {};
          for (const t of saved.tracks) {
            if (t.whitelisted) verdicts[t.track_id] = "whitelisted";
          }
          setTrackVerdicts(verdicts);
          setSelectedSegmentId(saved.transcript.segments[0]?.id ?? null);
          setSelectedTrackId(saved.tracks[0]?.track_id ?? null);
          setDirty(false);
          return;
        }
      } catch {
        // Fresh workspace if none persisted yet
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
    setCutSpans([]);
    setSelectedSegmentId(null);
    setSelectedTrackId(null);
    setDirty(false);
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
        notify(
          "success",
          `Opened ${proj.title} (${proj.media.width}×${proj.media.height} · ${Math.round(proj.media.fps)}fps)`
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
      locale: "vi-VN",
      content_domain: "creator",
    };
    setProject(proj);
    setRecentProjects((rec) => [proj, ...rec]);
    notify("info", `Loaded '${title}' (browser preview)`);
    return true;
  }

  /** Hydrates preview proxy and real waveform peaks for a real local media file in Tauri. */
  function hydrateMediaAssets(media: MediaRef): void {
    setPreviewProxyPath(null);
    setWaveformPeaks(null);
    const mediaPath = media.path;
    if (!isTauriRuntime() || !mediaPath.trim()) return;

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

  function loadDemo(): void {
    const proj = sampleProject();
    const tr = sampleTranscript();
    setProject(proj);
    setIsDemoMedia(true);
    setPreviewProxyPath(null);
    setWaveformPeaks(null);
    setTranscript(tr);
    setTracks(sampleTracks());
    setTrackVerdicts({ 1: "whitelisted", 3: "whitelisted" });
    setBeepedSegments(new Set<string>());
    setCutSpans([]);
    setDrawingMaskKind(null);
    setSelectedSegmentId(tr.segments[0]?.id ?? null);
    setSelectedTrackId(1);
    setCurrentMs(1_200);
    setPlaying(false);
    setDirty(false);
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
    setDirty,
    previewProxyPath,
    setPreviewProxyPath,
    waveformPeaks,
    setWaveformPeaks,
    hydrateMediaAssets,
    persistWorkspaceNow,
    loadProjectWorkspace,
    openMediaPath,

    // Playback & Selection
    currentMs,
    setCurrentMs,
    playing,
    setPlaying,
    playbackRate,
    setPlaybackRate,
    selectedSegmentId,
    setSelectedSegmentId,
    selectedTrackId,
    setSelectedTrackId,

    // Workspace Mode & UI Panels
    mode,
    setMode,
    theme,
    setTheme,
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
    audioRedactMode,
    setAudioRedactMode,
    getAudioRedactionRanges,
    cutSpans,
    setCutSpans,
    skipCutsOnPlayback,
    setSkipCutsOnPlayback,

    // Timeline View
    timelineZoom,
    setTimelineZoom,
    timelineSnap,
    setTimelineSnap,

    // Privacy Shield
    shieldCfg,
    setShieldCfg,
    tracks,
    setTracks,
    trackVerdicts,
    setTrackVerdicts,
    whitelistedFaces,
    setWhitelistedFaces,
    drawingMaskKind,
    setDrawingMaskKind,
    showMasks,
    setShowMasks,
    showZeroLeakMargin,
    setShowZeroLeakMargin,
    optInTelemetry,
    setOptInTelemetry,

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
    exportCopied,
    setExportCopied,

    // Local Lightweight Models
    models,
    setModels,

    // Status, Jobs, Progress & Toasts
    busyJob,
    setBusyJob,
    jobProgress,
    setJobProgress,
    statusMsg,
    setStatusMsg,
    toasts,
    dismissToast,
    notify,

    // Undo / Redo
    undoStack,
    redoStack,
    pushUndo,
    undo,
    redo,

    // Actions
    seekMs,
    togglePlay,
    toggleTheme,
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
