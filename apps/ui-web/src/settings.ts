import type { AudioRedactMode, BlurStyle, ShieldConfig, SubtitleStyle } from "./bindings";
import type { SpokenPiiDetectOptions } from "./domainExt";

export type StageHudMode = "hover" | "always" | "hidden";
export type StudioTheme = "light" | "dark";
export type ExportFormat =
  | "srt"
  | "ass"
  | "fcpxml"
  | "premiere_xml"
  | "edl"
  | "txt"
  | "markdown"
  | "vtt"
  | "csv"
  | "json";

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
    id: "markdown",
    label: "Markdown",
    hint: "Show notes & docs bullets with speakers",
    extension: "md",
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

// ============================================================================
// Interface Text Size (accessibility: Settings → General & Workspace)
// ============================================================================

/**
 * The interface text-size steps Studio offers. Every step is a multiplier on the
 * typography tokens (`--t-*`) in `studio.css`, so a user who needs larger UI
 * text gets it everywhere at once instead of per-screen.
 */
export type UiTextScaleId = "compact" | "default" | "large" | "x-large";

export interface UiTextScaleStep {
  id: UiTextScaleId;
  /** Label on the settings segmented control. */
  label: string;
  /** Multiplier applied to every typography token. */
  multiplier: number;
  /** Percentage rendered beside the label, e.g. `115%`. */
  percent: string;
}

/** Ordered small → large. The single `multiplier: 1` row is the shipped default. */
export const UI_TEXT_SCALE_STEPS: UiTextScaleStep[] = [
  { id: "compact", label: "Compact", multiplier: 0.9, percent: "90%" },
  { id: "default", label: "Default", multiplier: 1, percent: "100%" },
  { id: "large", label: "Large", multiplier: 1.15, percent: "115%" },
  { id: "x-large", label: "Extra Large", multiplier: 1.3, percent: "130%" },
];

/** Step applied when a stored settings blob is missing or holds an unknown id. */
export const DEFAULT_UI_TEXT_SCALE: UiTextScaleId = "default";

/** Type guard for a stored / deserialized text-size id. */
export function isUiTextScaleId(value: unknown): value is UiTextScaleId {
  return UI_TEXT_SCALE_STEPS.some((step) => step.id === value);
}

/**
 * Coerces anything a persisted settings blob, a Tauri `serde_json` value, or a
 * hand-edited localStorage entry may hold into a real step. Unknown input falls
 * back to the default rather than poisoning every font size with `NaN`.
 */
export function normalizeUiTextScale(value: unknown): UiTextScaleId {
  return isUiTextScaleId(value) ? value : DEFAULT_UI_TEXT_SCALE;
}

/** The full step record for an id, tolerating an unknown id. */
export function uiTextScaleStep(id: unknown): UiTextScaleStep {
  const safe = normalizeUiTextScale(id);
  return (
    UI_TEXT_SCALE_STEPS.find((step) => step.id === safe) ?? UI_TEXT_SCALE_STEPS[1]
  );
}

/** Multiplier written to `--ui-text-scale` for an id. Always finite and > 0. */
export function uiTextScaleMultiplier(id: unknown): number {
  const m = uiTextScaleStep(id).multiplier;
  return Number.isFinite(m) && m > 0 ? m : 1;
}

/** Percentage label for an id, e.g. `115%`. */
export function uiTextScalePercent(id: unknown): string {
  return uiTextScaleStep(id).percent;
}

/**
 * Moves one step along the ordered list, clamped at both ends: `Extra Large`
 * has nowhere larger to go and `Compact` is already the densest step, so the
 * control never wraps around and never leaves the user with no way back.
 */
export function stepUiTextScale(id: unknown, dir: 1 | -1): UiTextScaleId {
  const current = normalizeUiTextScale(id);
  const at = UI_TEXT_SCALE_STEPS.findIndex((step) => step.id === current);
  const next = Math.min(
    UI_TEXT_SCALE_STEPS.length - 1,
    Math.max(0, (at < 0 ? 1 : at) + (dir > 0 ? 1 : -1))
  );
  return UI_TEXT_SCALE_STEPS[next].id;
}

/**
 * How much control *heights* grow for a given text multiplier. Heights follow
 * the type at half strength (`0.5 + 0.5 × m`) so a 130% label still clears its
 * button, while spacing, rail widths and timeline geometry stay put — scaling
 * the whole NLE layout would push panels off a laptop screen.
 */
export function uiChromeScaleFactor(textMultiplier: number): number {
  const m = Number.isFinite(textMultiplier) && textMultiplier > 0 ? textMultiplier : 1;
  const factor = 0.5 + 0.5 * m;
  return Number.isFinite(factor) && factor > 0 ? factor : 1;
}

/** Chrome-scale factor for a text-size id (what the stylesheet receives). */
export function uiChromeScaleFor(id: unknown): number {
  return uiChromeScaleFactor(uiTextScaleMultiplier(id));
}

export interface UiTextScaleChange {
  id: UiTextScaleId;
  label: string;
  percent: string;
  /** True when the step was already at the edge of the list. */
  unchanged: boolean;
}

/**
 * Steps the interface text size one notch and reports what it landed on, so a
 * toast can name the new size instead of just saying "done". Already at an edge
 * (Compact is densest, Extra Large is largest) it reports `unchanged` and leaves
 * the size alone rather than wrapping back around.
 */
export function stepUiTextScaleWithReport(
  id: unknown,
  dir: 1 | -1
): UiTextScaleChange {
  const current = normalizeUiTextScale(id);
  const next = stepUiTextScale(current, dir);
  const step = uiTextScaleStep(next);
  return {
    id: next,
    label: step.label,
    percent: step.percent,
    unchanged: next === current,
  };
}

/** The icon / state tier the transport volume control renders. */
export type PreviewVolumeTier = "muted" | "low" | "full";

/** Volume below this level renders the "low" tier icon. */
export const PREVIEW_VOLUME_LOW_TIER = 0.5;

/**
 * Maps the persisted volume + the manual mute flag to the single tier the
 * transport icon and accessible name describe: mute always wins (a muted
 * player is muted no matter where the slider sits), then a non-zero volume
 * under the low tier reads "low", and everything else reads "full".
 */
export function resolvePreviewVolumeTier(
  volume: unknown,
  muted: boolean
): PreviewVolumeTier {
  if (muted) return "muted";
  const v = typeof volume === "number" && Number.isFinite(volume) ? volume : 1;
  if (v <= 0) return "muted";
  return v < PREVIEW_VOLUME_LOW_TIER ? "low" : "full";
}

/** Whole-number percent for tooltips, toasts, and accessible names. */
export function previewVolumePercent(volume: unknown): number {
  const v = typeof volume === "number" && Number.isFinite(volume) ? volume : 1;
  return Math.round(Math.max(0, Math.min(1, v)) * 100);
}

/**
 * Nudges the preview volume by one keyboard/step notch (the slider is the
 * pointer path; this is the exact-step path), quantized to hundredths so
 * repeated nudges never drift into `0.30000000000000004`. At an edge it
 * reports `unchanged` instead of clamping silently past the boundary.
 */
export function stepPreviewVolume(
  current: unknown,
  dir: 1 | -1,
  step = 0.1
): { value: number; unchanged: boolean } {
  const v =
    typeof current === "number" && Number.isFinite(current)
      ? Math.max(0, Math.min(1, current))
      : 1;
  const next = Math.max(0, Math.min(1, Math.round((v + dir * step) * 100) / 100));
  return { value: next, unchanged: next === v };
}

export interface StudioSettings {
  // General & Workspace
  autoSaveWorkspace: boolean;
  autoSaveDelayMs: number;
  enableSingleKeyShortcuts: boolean;
  enableToastNotifications: boolean;
  showStatusBar: boolean;
  /** Interface text size (accessibility). Multiplies every typography token. */
  uiTextScale: UiTextScaleId;
  /** Reopen the project you were last editing on launch instead of the demo. */
  restoreLastSession: boolean;
  /**
   * Preview playback volume, 0..1. Persisted so the level you last mixed at
   * is the level the next session opens at. Independent of the mute toggle
   * (V) — mute silences, volume sets the level unmuted playback returns to.
   */
  previewVolume: number;
  /**
   * Most-recently-run command palette ids, newest first. Persisted so the
   * palette can offer a "Recent" section instead of making every command a
   * search away. Ids that no longer exist are ignored at read time.
   */
  recentCommandIds: string[];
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
  /**
   * Karaoke-style word highlighting in the subtitle burn-in preview overlay:
   * the word being spoken at the playhead is highlighted using the ASR word
   * timings. Lines without usable word timings (imported SRT/VTT/ASS, manual
   * retypes) render as plain text.
   */
  karaokeHighlightWords: boolean;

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
    uiTextScale: DEFAULT_UI_TEXT_SCALE,
    restoreLastSession: true,
    previewVolume: 1,
    lastProjectId: null,
    recentCommandIds: [],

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
    karaokeHighlightWords: true,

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
    v === "markdown" ||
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

// ============================================================================
// Command Palette recency (recently used commands)
// ============================================================================

/** Most command ids remembered; older runs fall off the end. */
export const MAX_RECENT_COMMAND_IDS = 12;

/** How many recent commands the palette shows in its "Recent" section. */
export const RECENT_PALETTE_ROWS = 6;

/** Ranking bonus the newest recent command gets while a query is active. */
export const RECENT_COMMAND_BOOST = 5;

/**
 * Coerces a persisted recency list into a valid command-id list: keeps only
 * plausible ids, drops duplicates and empties, and caps the list length. A
 * missing or corrupt blob simply reads as "no recency yet".
 */
export function normalizeRecentCommandIds(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  for (const v of raw) {
    if (typeof v !== "string") continue;
    const trimmed = v.trim();
    if (trimmed.length === 0 || trimmed.length > 64) continue;
    if (out.includes(trimmed)) continue;
    out.push(trimmed);
    if (out.length >= MAX_RECENT_COMMAND_IDS) break;
  }
  return out;
}

/**
 * Records one command run: newest first, deduped, capped at
 * {@link MAX_RECENT_COMMAND_IDS}. Never mutates the input list, and a blank id
 * is a no-op copy so callers can persist unconditionally.
 */
export function recordRecentCommandId(
  ids: readonly string[],
  commandId: string
): string[] {
  const trimmed = commandId.trim();
  if (trimmed.length === 0) return [...ids];
  return [trimmed, ...ids.filter((id) => id !== trimmed)].slice(
    0,
    MAX_RECENT_COMMAND_IDS
  );
}

/**
 * Ranking bonus for a recently used command while the palette has a query:
 * the newest recent command gets the full {@link RECENT_COMMAND_BOOST}, older
 * runs decay one point each, and anything not recent (or not ranked in the
 * remembered list) gets 0 so the text match still decides the order.
 */
export function paletteRecencyBoost(
  recents: readonly string[],
  commandId: string
): number {
  const rank = recents.indexOf(commandId);
  if (rank < 0) return 0;
  return Math.max(0, RECENT_COMMAND_BOOST - rank);
}

/** The fields {@link rankPaletteCommand} ranks a palette entry on. */
export interface PaletteRankFields {
  id: string;
  title: string;
  keywords: string;
  section: string;
}

/**
 * Ranks a command against a query: title prefix > title substring > keyword
 * match. Lives here (not in the component) so the ranking, including the
 * recency boost applied on top of it, is unit-testable without SolidJS.
 */
export function scorePaletteCommand(cmd: PaletteRankFields, q: string): number {
  if (!q) return 1;
  const title = cmd.title.toLowerCase();
  if (title.startsWith(q)) return 100;
  if (title.includes(q)) return 90 - Math.min(title.indexOf(q), 40);
  const words = q.split(/\s+/).filter(Boolean);
  if (words.length > 1 && words.every((w) => title.includes(w))) return 70;
  const hay = `${cmd.keywords} ${cmd.section}`.toLowerCase();
  if (words.length > 0 && words.every((w) => hay.includes(w))) return 40;
  if (hay.includes(q)) return 30;
  return 0;
}

/** Combined palette score: text match plus a decaying recency bonus. */
export function rankPaletteCommand(
  cmd: PaletteRankFields,
  q: string,
  recents: readonly string[]
): number {
  const base = scorePaletteCommand(cmd, q);
  if (base <= 0) return 0;
  return base + paletteRecencyBoost(recents, cmd.id);
}

/** Header the palette shows above the remembered commands. */
export const RECENT_PALETTE_SECTION = "Recent";

/**
 * Orders palette entries for the current query:
 * - Empty query: the remembered commands lead in a `Recent` section (newest
 *   first, stale ids skipped, capped at {@link RECENT_PALETTE_ROWS}) and every
 *   other entry keeps its definition order underneath, de-duplicated.
 * - Non-empty query: the text match decides, with a decaying bonus for recent
 *   entries, and no section override is attached.
 * The returned `section` is only the Recent-section override; the caller falls
 * back to the entry's own section otherwise.
 */
export function orderPaletteEntries<T extends PaletteRankFields>(
  all: readonly T[],
  q: string,
  recentIds: readonly string[]
): { entry: T; section?: string }[] {
  if (!q) {
    const recent: T[] = [];
    for (const id of recentIds) {
      const found = all.find((entry) => entry.id === id);
      if (found && !recent.includes(found)) recent.push(found);
      if (recent.length >= RECENT_PALETTE_ROWS) break;
    }
    const rest = all.filter((entry) => !recent.includes(entry));
    return [
      ...recent.map((entry) => ({ entry, section: RECENT_PALETTE_SECTION })),
      ...rest.map((entry) => ({ entry })),
    ];
  }
  return all
    .map((entry) => ({ entry, score: rankPaletteCommand(entry, q, recentIds) }))
    .filter((row) => row.score > 0)
    .sort((a, b) => b.score - a.score)
    .map((row) => ({ entry: row.entry }));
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
    // A missing, renamed, or hand-edited id must not blank the UI: fall back
    // to the shipped default instead of writing `NaN` into every font size.
    uiTextScale: normalizeUiTextScale(obj.uiTextScale),
    restoreLastSession: asBool(obj.restoreLastSession, d.restoreLastSession),
    // A corrupt or hand-edited volume must not silence the preview: anything
    // non-numeric falls back to full volume rather than 0.
    previewVolume: asClampedNum(obj.previewVolume, d.previewVolume, 0, 1),
    lastProjectId: asProjectPointer(obj.lastProjectId),
    recentCommandIds: normalizeRecentCommandIds(obj.recentCommandIds),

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
    karaokeHighlightWords: asBool(
      obj.karaokeHighlightWords,
      d.karaokeHighlightWords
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
