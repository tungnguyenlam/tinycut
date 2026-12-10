import type { AudioRedactMode, BlurStyle, ShieldConfig, SubtitleStyle } from "./bindings";
import type { SpokenPiiDetectOptions } from "./domainExt";

export type StageHudMode = "hover" | "always" | "hidden";
export type StudioTheme = "light" | "dark";
export type ExportFormat = "srt" | "ass" | "fcpxml" | "premiere_xml" | "edl" | "txt" | "vtt" | "csv" | "json";

/** Creator-configurable subtitle typography persisted with Studio settings. */
export interface SubtitleStyleSettings {
  fontName: string;
  /** Font size in px at 1080p (clamped 12–288 by normalize). */
  fontSize: number;
  /** `#RRGGBB` fill color. */
  primaryColor: string;
  /** `#RRGGBB` stroke color. */
  outlineColor: string;
  bold: boolean;
  /** Outline stroke width 0–16. */
  outlineWidth: number;
  /** Drop shadow depth 0–16. */
  shadow: number;
  /** Bottom margin in px at 1080p (0–1080). */
  marginV: number;
}

export interface SubtitleStylePreset {
  id: string;
  label: string;
  style: SubtitleStyleSettings;
}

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
  {
    id: "txt",
    label: "Plain Text",
    hint: "Timecoded transcript for docs & notes",
    extension: "txt",
  },
  {
    id: "vtt",
    label: "WebVTT",
    hint: "HTML5 <track> captions & YouTube uploads",
    extension: "vtt",
  },
  {
    id: "csv",
    label: "CSV",
    hint: "Spreadsheet rows for data & QA analysis",
    extension: "csv",
  },
  {
    id: "json",
    label: "JSON",
    hint: "Machine-readable cues for scripts & pipelines",
    extension: "json",
  },
];

export function getExportFormatInfo(fmt: ExportFormat): ExportFormatInfo {
  return EXPORT_FORMATS.find((f) => f.id === fmt) ?? EXPORT_FORMATS[0];
}

export const LOCALE_OPTIONS: { code: string; label: string }[] = [
  { code: "en-US", label: "en-US · English (US)" },
  { code: "en-GB", label: "en-GB · English (UK)" },
  { code: "en-AU", label: "en-AU · English (Australia)" },
  { code: "en-CA", label: "en-CA · English (Canada)" },
  { code: "vi-VN", label: "vi-VN · Vietnamese (Vietnam)" },
  { code: "ja-JP", label: "ja-JP · Japanese (Japan)" },
  { code: "ko-KR", label: "ko-KR · Korean (Korea)" },
  { code: "es-ES", label: "es-ES · Spanish" },
  { code: "fr-FR", label: "fr-FR · French" },
  { code: "de-DE", label: "de-DE · German" },
];

export interface StudioSettings {
  // General & Workspace
  autoSaveWorkspace: boolean;
  autoSaveDelayMs: number;
  enableSingleKeyShortcuts: boolean;
  enableToastNotifications: boolean;
  showStatusBar: boolean;
  /** Reopen the project you were last editing on launch instead of the demo. */
  restoreLastSession: boolean;
  /**
   * Resume-session pointer: the project id opened most recently, recorded in the
   * persisted settings blob (SQLite `studio_settings` / browser localStorage) so a
   * restart can reopen that workspace. Null when nothing has been opened yet.
   */
  lastProjectId: string | null;

  // Stage & Inspector Interface
  showTrackBoxes: boolean;
  showTrackActionPill: boolean;
  stageHudMode: StageHudMode;
  autoFollowPlayhead: boolean;
  transportTimecodeSmpte: boolean;
  defaultShowDiffs: boolean;
  defaultShowMasks: boolean;
  defaultShowZeroLeakMargin: boolean;
  defaultShowSubtitlesOverlay: boolean;

  // Privacy & Security Firewall
  defaultNdaPrivate: boolean;
  disableCloudBoostGlobally: boolean;

  // Subtitles, ASR & LLM
  defaultLocale: string;
  enableLlmCleanup: boolean;
  enableGlossaryInjection: boolean;
  enableFillerDetection: boolean;
  enableGlossarySuggestions: boolean;

  // Spoken PII & Audio Redaction
  enableSpokenPiiDetection: boolean;
  piiDetectPhone: boolean;
  piiDetectEmail: boolean;
  piiDetectApiKey: boolean;
  piiDetectCard: boolean;
  piiDetectIdNumber: boolean;
  defaultAudioRedactMode: AudioRedactMode;
  muteAudioOnBeepPreview: boolean;
  autoArmSpokenPii: boolean;

  // Visual Privacy Shield
  defaultShieldConfig: ShieldConfig;
  enableFaceWhitelist: boolean;
  manualMaskDurationSec: number;

  // Smart Auto-Cut
  enableSilenceDetection: boolean;
  minSilenceMs: number;
  enableBadTakeDetection: boolean;
  defaultSkipCutsOnPlayback: boolean;
  showSilenceHints: boolean;

  // Timeline & Playback
  defaultPlaybackRate: number;
  defaultTimelineZoom: number;
  defaultTimelineSnap: boolean;
  showTimelineWaveform: boolean;
  showTimelinePiiPins: boolean;
  showTimelineSubtitlesLane: boolean;
  showTimelineAudioLane: boolean;
  showTimelinePlatesLane: boolean;
  showTimelineFacesLane: boolean;
  showTimelinePiiLane: boolean;

  // Export Defaults
  defaultExportFormat: ExportFormat;
  defaultExportStripFillers: boolean;
  defaultExportIncludeSpeaker: boolean;
  defaultExportApplyCuts: boolean;
  defaultExportMaxChars: number;
  subtitleStyle: SubtitleStyleSettings;

  // Media Processing & Storage
  enablePreviewProxy: boolean;
  enableWaveformExtraction: boolean;
}

export const DEFAULT_SHIELD_CONFIG: ShieldConfig = {
  detect_plates: true,
  detect_faces: true,
  detect_screen_pii: true,
  detect_qr: true,
  blur_style: "gaussian",
  spatial_padding_ratio: 0.1,
  temporal_padding_frames: 3,
};

export const DEFAULT_SUBTITLE_STYLE: SubtitleStyleSettings = {
  fontName: "Inter",
  fontSize: 54,
  primaryColor: "#FFFFFF",
  outlineColor: "#000000",
  bold: false,
  outlineWidth: 2,
  shadow: 1,
  marginV: 48,
};

export const SUBTITLE_STYLE_PRESETS: SubtitleStylePreset[] = [
  { id: "default", label: "TinyCut Default", style: { ...DEFAULT_SUBTITLE_STYLE } },
  {
    id: "youtube_classic",
    label: "YouTube Classic",
    style: {
      fontName: "Arial",
      fontSize: 64,
      primaryColor: "#FFFFFF",
      outlineColor: "#000000",
      bold: true,
      outlineWidth: 3,
      shadow: 0,
      marginV: 64,
    },
  },
  {
    id: "bold_pop",
    label: "Bold Pop",
    style: {
      fontName: "Montserrat",
      fontSize: 72,
      primaryColor: "#FFCC00",
      outlineColor: "#000000",
      bold: true,
      outlineWidth: 4,
      shadow: 2,
      marginV: 72,
    },
  },
  {
    id: "clean_minimal",
    label: "Clean Minimal",
    style: {
      fontName: "Inter",
      fontSize: 48,
      primaryColor: "#FFFFFF",
      outlineColor: "#1A1A1A",
      bold: false,
      outlineWidth: 1,
      shadow: 0,
      marginV: 40,
    },
  },
  {
    id: "broadcast",
    label: "Broadcast",
    style: {
      fontName: "Georgia",
      fontSize: 56,
      primaryColor: "#FFFFFF",
      outlineColor: "#000000",
      bold: false,
      outlineWidth: 2,
      shadow: 1,
      marginV: 96,
    },
  },
];

export function createDefaultStudioSettings(): StudioSettings {
  return {
    // General & Workspace
    autoSaveWorkspace: true,
    autoSaveDelayMs: 1500,
    enableSingleKeyShortcuts: true,
    enableToastNotifications: true,
    showStatusBar: true,
    restoreLastSession: true,
    lastProjectId: null,

    // Stage & Inspector Interface
    showTrackBoxes: true,
    showTrackActionPill: true,
    stageHudMode: "hover",
    autoFollowPlayhead: true,
    transportTimecodeSmpte: true,
    defaultShowDiffs: true,
    defaultShowMasks: true,
    defaultShowZeroLeakMargin: true,
    defaultShowSubtitlesOverlay: true,

    // Privacy & Security Firewall
    defaultNdaPrivate: false,
    disableCloudBoostGlobally: false,

    // Subtitles, ASR & LLM
    defaultLocale: "en-US",
    enableLlmCleanup: true,
    enableGlossaryInjection: true,
    enableFillerDetection: true,
    enableGlossarySuggestions: true,

    // Spoken PII & Audio Redaction
    enableSpokenPiiDetection: true,
    piiDetectPhone: true,
    piiDetectEmail: true,
    piiDetectApiKey: true,
    piiDetectCard: true,
    piiDetectIdNumber: true,
    defaultAudioRedactMode: "beep",
    muteAudioOnBeepPreview: true,
    autoArmSpokenPii: false,

    // Visual Privacy Shield
    defaultShieldConfig: { ...DEFAULT_SHIELD_CONFIG },
    enableFaceWhitelist: true,
    manualMaskDurationSec: 3,

    // Smart Auto-Cut
    enableSilenceDetection: true,
    minSilenceMs: 400,
    enableBadTakeDetection: true,
    defaultSkipCutsOnPlayback: false,
    showSilenceHints: true,

    // Timeline & Playback
    defaultPlaybackRate: 1.0,
    defaultTimelineZoom: 36,
    defaultTimelineSnap: true,
    showTimelineWaveform: true,
    showTimelinePiiPins: true,
    showTimelineSubtitlesLane: true,
    showTimelineAudioLane: true,
    showTimelinePlatesLane: true,
    showTimelineFacesLane: true,
    showTimelinePiiLane: true,

    // Export Defaults
    defaultExportFormat: "srt",
    defaultExportStripFillers: true,
    defaultExportIncludeSpeaker: false,
    defaultExportApplyCuts: false,
    defaultExportMaxChars: 42,
    subtitleStyle: { ...DEFAULT_SUBTITLE_STYLE },

    // Media Processing & Storage
    enablePreviewProxy: true,
    enableWaveformExtraction: true,
  };
}

function asBool(v: unknown, fallback: boolean): boolean {
  return typeof v === "boolean" ? v : fallback;
}

function asClampedNum(v: unknown, fallback: number, min: number, max: number): number {
  if (typeof v !== "number" || !Number.isFinite(v)) return fallback;
  return Math.max(min, Math.min(max, v));
}

function asStageHudMode(v: unknown, fallback: StageHudMode): StageHudMode {
  return v === "hover" || v === "always" || v === "hidden" ? v : fallback;
}

function asAudioRedactMode(v: unknown, fallback: AudioRedactMode): AudioRedactMode {
  return v === "beep" || v === "mute" ? v : fallback;
}

function asBlurStyle(v: unknown, fallback: BlurStyle): BlurStyle {
  return v === "gaussian" || v === "pixelate" || v === "solid_mask" ? v : fallback;
}

function asExportFormat(v: unknown, fallback: ExportFormat): ExportFormat {
  return v === "srt" ||
    v === "ass" ||
    v === "fcpxml" ||
    v === "premiere_xml" ||
    v === "edl" ||
    v === "txt" ||
    v === "vtt" ||
    v === "csv" ||
    v === "json"
    ? v
    : fallback;
}

function asLocale(v: unknown, fallback: string): string {
  return typeof v === "string" && v.trim().length > 0 ? v.trim() : fallback;
}

/** Trims a persisted project pointer; anything unusable reads as "no session". */
function asProjectPointer(v: unknown): string | null {
  if (typeof v !== "string") return null;
  const trimmed = v.trim();
  return trimmed.length > 0 && trimmed.length <= 128 ? trimmed : null;
}

const HEX_COLOR_RE = /^#[0-9a-fA-F]{6}$/;

function asHexColor(v: unknown, fallback: string): string {
  return typeof v === "string" && HEX_COLOR_RE.test(v.trim()) ? v.trim().toUpperCase() : fallback;
}

function normalizeSubtitleStyle(raw: unknown, fallback: SubtitleStyleSettings): SubtitleStyleSettings {
  const obj = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
  const fontName =
    typeof obj.fontName === "string" && obj.fontName.trim().length > 0
      ? obj.fontName.trim().slice(0, 64)
      : fallback.fontName;
  return {
    fontName,
    fontSize: Math.round(asClampedNum(obj.fontSize, fallback.fontSize, 12, 288)),
    primaryColor: asHexColor(obj.primaryColor, fallback.primaryColor),
    outlineColor: asHexColor(obj.outlineColor, fallback.outlineColor),
    bold: asBool(obj.bold, fallback.bold),
    outlineWidth: Math.round(asClampedNum(obj.outlineWidth, fallback.outlineWidth, 0, 16)),
    shadow: Math.round(asClampedNum(obj.shadow, fallback.shadow, 0, 16)),
    marginV: Math.round(asClampedNum(obj.marginV, fallback.marginV, 0, 1080)),
  };
}

function normalizeShieldConfig(raw: unknown, fallback: ShieldConfig): ShieldConfig {
  const obj = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
  return {
    detect_plates: asBool(obj.detect_plates, fallback.detect_plates),
    detect_faces: asBool(obj.detect_faces, fallback.detect_faces),
    detect_screen_pii: asBool(obj.detect_screen_pii, fallback.detect_screen_pii),
    detect_qr: asBool(obj.detect_qr, fallback.detect_qr),
    blur_style: asBlurStyle(obj.blur_style, fallback.blur_style),
    spatial_padding_ratio: Number(
      asClampedNum(obj.spatial_padding_ratio, fallback.spatial_padding_ratio, 0, 0.3).toFixed(2)
    ),
    temporal_padding_frames: Math.round(
      asClampedNum(obj.temporal_padding_frames, fallback.temporal_padding_frames, 0, 15)
    ),
  };
}

/**
 * Safely merges partial or persisted JSON into a valid, clamped `StudioSettings` object.
 * Guarantees forwards/backwards compatibility across schema versions.
 */
export function normalizeStudioSettings(raw: unknown): StudioSettings {
  const d = createDefaultStudioSettings();
  const obj = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};

  return {
    autoSaveWorkspace: asBool(obj.autoSaveWorkspace, d.autoSaveWorkspace),
    autoSaveDelayMs: Math.round(
      asClampedNum(obj.autoSaveDelayMs, d.autoSaveDelayMs, 500, 10_000)
    ),
    enableSingleKeyShortcuts: asBool(obj.enableSingleKeyShortcuts, d.enableSingleKeyShortcuts),
    enableToastNotifications: asBool(obj.enableToastNotifications, d.enableToastNotifications),
    showStatusBar: asBool(obj.showStatusBar, d.showStatusBar),
    restoreLastSession: asBool(obj.restoreLastSession, d.restoreLastSession),
    lastProjectId: asProjectPointer(obj.lastProjectId),

    showTrackBoxes: asBool(obj.showTrackBoxes, d.showTrackBoxes),
    showTrackActionPill: asBool(obj.showTrackActionPill, d.showTrackActionPill),
    stageHudMode: asStageHudMode(obj.stageHudMode, d.stageHudMode),
    autoFollowPlayhead: asBool(obj.autoFollowPlayhead, d.autoFollowPlayhead),
    transportTimecodeSmpte: asBool(
      obj.transportTimecodeSmpte,
      d.transportTimecodeSmpte
    ),
    defaultShowDiffs: asBool(obj.defaultShowDiffs, d.defaultShowDiffs),
    defaultShowMasks: asBool(obj.defaultShowMasks, d.defaultShowMasks),
    defaultShowZeroLeakMargin: asBool(obj.defaultShowZeroLeakMargin, d.defaultShowZeroLeakMargin),
    defaultShowSubtitlesOverlay: asBool(
      obj.defaultShowSubtitlesOverlay,
      d.defaultShowSubtitlesOverlay
    ),

    defaultNdaPrivate: asBool(obj.defaultNdaPrivate, d.defaultNdaPrivate),
    disableCloudBoostGlobally: asBool(
      obj.disableCloudBoostGlobally,
      d.disableCloudBoostGlobally
    ),

    defaultLocale: asLocale(obj.defaultLocale, d.defaultLocale),
    enableLlmCleanup: asBool(obj.enableLlmCleanup, d.enableLlmCleanup),
    enableGlossaryInjection: asBool(obj.enableGlossaryInjection, d.enableGlossaryInjection),
    enableFillerDetection: asBool(obj.enableFillerDetection, d.enableFillerDetection),
    enableGlossarySuggestions: asBool(obj.enableGlossarySuggestions, d.enableGlossarySuggestions),

    enableSpokenPiiDetection: asBool(obj.enableSpokenPiiDetection, d.enableSpokenPiiDetection),
    piiDetectPhone: asBool(obj.piiDetectPhone, d.piiDetectPhone),
    piiDetectEmail: asBool(obj.piiDetectEmail, d.piiDetectEmail),
    piiDetectApiKey: asBool(obj.piiDetectApiKey, d.piiDetectApiKey),
    piiDetectCard: asBool(obj.piiDetectCard, d.piiDetectCard),
    piiDetectIdNumber: asBool(obj.piiDetectIdNumber, d.piiDetectIdNumber),
    defaultAudioRedactMode: asAudioRedactMode(
      obj.defaultAudioRedactMode,
      d.defaultAudioRedactMode
    ),
    muteAudioOnBeepPreview: asBool(obj.muteAudioOnBeepPreview, d.muteAudioOnBeepPreview),
    autoArmSpokenPii: asBool(obj.autoArmSpokenPii, d.autoArmSpokenPii),

    defaultShieldConfig: normalizeShieldConfig(obj.defaultShieldConfig, d.defaultShieldConfig),
    enableFaceWhitelist: asBool(obj.enableFaceWhitelist, d.enableFaceWhitelist),
    manualMaskDurationSec: Math.round(
      asClampedNum(obj.manualMaskDurationSec, d.manualMaskDurationSec, 1, 15)
    ),

    enableSilenceDetection: asBool(obj.enableSilenceDetection, d.enableSilenceDetection),
    minSilenceMs: Math.round(asClampedNum(obj.minSilenceMs, d.minSilenceMs, 200, 2000)),
    enableBadTakeDetection: asBool(obj.enableBadTakeDetection, d.enableBadTakeDetection),
    defaultSkipCutsOnPlayback: asBool(
      obj.defaultSkipCutsOnPlayback,
      d.defaultSkipCutsOnPlayback
    ),
    showSilenceHints: asBool(obj.showSilenceHints, d.showSilenceHints),

    defaultPlaybackRate: asClampedNum(obj.defaultPlaybackRate, d.defaultPlaybackRate, 0.5, 2.0),
    defaultTimelineZoom: Math.round(
      asClampedNum(obj.defaultTimelineZoom, d.defaultTimelineZoom, 32, 240)
    ),
    defaultTimelineSnap: asBool(obj.defaultTimelineSnap, d.defaultTimelineSnap),
    showTimelineWaveform: asBool(obj.showTimelineWaveform, d.showTimelineWaveform),
    showTimelinePiiPins: asBool(obj.showTimelinePiiPins, d.showTimelinePiiPins),
    showTimelineSubtitlesLane: asBool(
      obj.showTimelineSubtitlesLane,
      d.showTimelineSubtitlesLane
    ),
    showTimelineAudioLane: asBool(obj.showTimelineAudioLane, d.showTimelineAudioLane),
    showTimelinePlatesLane: asBool(obj.showTimelinePlatesLane, d.showTimelinePlatesLane),
    showTimelineFacesLane: asBool(obj.showTimelineFacesLane, d.showTimelineFacesLane),
    showTimelinePiiLane: asBool(obj.showTimelinePiiLane, d.showTimelinePiiLane),

    defaultExportFormat: asExportFormat(obj.defaultExportFormat, d.defaultExportFormat),
    defaultExportStripFillers: asBool(
      obj.defaultExportStripFillers,
      d.defaultExportStripFillers
    ),
    defaultExportIncludeSpeaker: asBool(
      obj.defaultExportIncludeSpeaker,
      d.defaultExportIncludeSpeaker
    ),
    defaultExportApplyCuts: asBool(obj.defaultExportApplyCuts, d.defaultExportApplyCuts),
    defaultExportMaxChars: Math.round(
      asClampedNum(obj.defaultExportMaxChars, d.defaultExportMaxChars, 24, 80)
    ),
    subtitleStyle: normalizeSubtitleStyle(obj.subtitleStyle, d.subtitleStyle),

    enablePreviewProxy: asBool(obj.enablePreviewProxy, d.enablePreviewProxy),
    enableWaveformExtraction: asBool(obj.enableWaveformExtraction, d.enableWaveformExtraction),
  };
}

/** Maps persisted subtitle style settings onto the Rust `SubtitleStyle` binding DTO. */
export function subtitleStyleBinding(style: SubtitleStyleSettings): SubtitleStyle {
  return {
    font_name: style.fontName,
    font_size: style.fontSize,
    primary_color: style.primaryColor,
    outline_color: style.outlineColor,
    bold: style.bold,
    outline: style.outlineWidth,
    shadow: style.shadow,
    margin_v: style.marginV,
  };
}

export function spokenPiiOptionsFromSettings(s: StudioSettings): SpokenPiiDetectOptions {
  return {
    enabled: s.enableSpokenPiiDetection,
    phone: s.piiDetectPhone,
    email: s.piiDetectEmail,
    apiKey: s.piiDetectApiKey,
    card: s.piiDetectCard,
    idNumber: s.piiDetectIdNumber,
  };
}
