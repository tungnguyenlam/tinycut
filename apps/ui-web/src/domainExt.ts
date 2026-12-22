import type {
  AudioRedactMode,
  AudioRedactRange,
  CutReason,
  CutSpan,
  DefaultModelSpec,
  GlossaryApplyHit,
  GlossaryEntry,
  Project,
  MediaRef,
  NormalizedBox,
  ProjectWorkspaceState,
  RedactionKeyframe,
  RedactionKind,
  RedactionTrack,
  ShieldConfig,
  SpokenPiiOverride,
  SubtitleStyle,
  TelemetryErasureReceipt,
  Transcript,
  TranscriptSegment,
  WordTiming,
} from "./bindings";

function pad2(n: number): string {
  return String(Math.floor(n)).padStart(2, "0");
}

function pad3(n: number): string {
  return String(Math.floor(n)).padStart(3, "0");
}

/** Formats a whole frame number as SMPTE timecode `HH:MM:SS:FF` at `fps`. */
/**
 * Formats a frame index as SMPTE timecode `HH:MM:SS:FF`, labelling the frame
 * count at the nominal integer rate (frame 30 at 29.97 fps reads `00:00:01:00`).
 * A non-finite or non-positive rate falls back to a 30-per-second label so a
 * media ref without probed metadata can never print `NaN` frames into the
 * transport readout (parity with the Rust `safe_fps` fallback policy).
 */
function formatSmpteFromFrames(totalFrames: number, fps: number): string {
  const safeFrames = Math.max(0, Math.floor(totalFrames));
  const fpsInt = Number.isFinite(fps) && fps > 0 ? Math.max(1, Math.round(fps)) : 30;
  const frames = safeFrames % fpsInt;
  const totalSecs = Math.floor(safeFrames / fpsInt);
  const secs = totalSecs % 60;
  const mins = Math.floor(totalSecs / 60) % 60;
  const hours = Math.floor(totalSecs / 3600);
  return `${pad2(hours)}:${pad2(mins)}:${pad2(secs)}:${pad2(frames)}`;
}

/**
 * Formats milliseconds as SMPTE timecode `HH:MM:SS:FF` for the NLE transport bar.
 *
 * Counts real frames at the exact media rate (29.97, never 30) and floors to
 * the frame the playhead is inside, then labels at the nominal integer rate —
 * the same counting policy the NTSC-aware NLE exports use
 * ([`msToNearestExportFrame`]). Counting at the rounded rate instead made the
 * transport readout drift ~108 frames (~3.6 s) per hour on real NTSC footage,
 * so the on-screen timecode no longer matched the footage's timecode in an NLE
 * or in an exported EDL. The label reads the same resolved rate as the count
 * (never the raw argument), so a mistagged over-cap ref cannot count at the
 * capped rate and label at the raw one. A non-finite, non-positive, or over-cap
 * rate falls back to 30 fps (parity with the Rust `safe_fps` helper and
 * [`safeFrameRate`]).
 */
export function formatSmpte(ms: number, fps: number): string {
  const exactFps = safeFrameRate(fps);
  const totalFrames = Math.floor((Math.max(0, ms) / 1000) * exactFps);
  return formatSmpteFromFrames(totalFrames, exactFps);
}

/**
 * The rate cap the live UI trusts on a media ref — the mirror of the Rust
 * `MAX_PROBED_VIDEO_FPS` that `resolve_export_fps` re-applies at the point of
 * use. A project importer accepts any `fps > 0` verbatim, so a hand-edited or
 * mistagged ref (`fps: 90000`) reaches the UI intact; an over-cap rate is read
 * as unknown (the 30 fps fallback), never clamped to the cap — the container
 * may hold a perfectly sane rate the preview cannot probe for synchronously.
 */
const MAX_TRUSTED_UI_FPS = 240;

/**
 * The one frame-rate policy every live-UI frame↔time computation shares: a non-finite
 * (`NaN` / `±Infinity`), non-positive, or over-cap mistagged rate — the `fps: 0` /
 * `NaN` an unprobed media ref carries from an older workspace build, or the `fps: 90000`
 * a hand-edited project can smuggle past the importer's bare positive check — falls back
 * to 30 fps, the same fallback the Rust `safe_fps` helper and [`formatSmpte`] apply, and
 * the same point-of-use refusal `resolve_export_fps` makes of an over-cap ref.
 *
 * Callers must not clamp with `Math.max(1, fps)` instead: that turns a broken rate into a
 * 1 fps frame grid (30× coarser than the transport readout, the EDL, and every export path,
 * which all read a broken rate as 30 fps), and `Math.max(1, NaN)` is `NaN`, so a `NaN` rate
 * propagated `NaN` frames into timeline widths, scrub readouts, and label-correction
 * telemetry instead of falling back. Nor may they drop the cap: an uncapped live grid runs
 * the preview on a 90,000 fps clock while the export runs at the probed rate, so a
 * keyframe pinned from the preview lands at 3600× the intended exported frame — the face
 * it guards never gets redacted.
 */
export function safeFrameRate(fps: number): number {
  return Number.isFinite(fps) && fps > 0 && fps <= MAX_TRUSTED_UI_FPS
    ? fps
    : 30;
}

/**
 * Frame rate used by an export: a non-finite or non-positive rate falls back to
 * 30 fps so a media ref without probed metadata cannot emit `NaN` timecodes
 * into an NLE file (parity with the Rust `safe_fps` helper).
 */
function safeExportFps(fps: number): number {
  return safeFrameRate(fps);
}

/** A transcript cue normalized for frame-based NLE export. */
interface NleCue {
  start_ms: number;
  end_ms: number;
  text: string;
  /** Whitespace-collapsed speaker label, empty when the cue has none. */
  speaker: string;
}

/**
 * Prefixes `text` with the speaker attribution (`Speaker: text`) when the
 * label is non-blank — the same label shape as the plain-text, Markdown, CSV
 * and JSON exports (parity with the Rust `with_speaker_label` helper), so an
 * NLE metadata field and a transcript export attribute a line the same way.
 */
function withSpeakerLabel(text: string, speaker: string): string {
  return speaker.length > 0 ? `${speaker}: ${text}` : text;
}

/**
 * Normalizes a transcript into the cue list every frame-based NLE export shares
 * (parity with the Rust `ordered_frame_cues` helper): blank-text cues are
 * dropped, cues are sorted chronologically (stable, so equal start times keep
 * their original order), and each end is held at least one whole frame past its
 * start so FCP/Premiere/Resolve never receive a zero-length event they would
 * drop or reject.
 */
function orderedNleCues(transcript: Transcript, fps: number): NleCue[] {
  // The minimum cue length is one whole frame at the *safe* media rate — parity
  // with the Rust `frame_duration_ms` helper, which resolves the rate through
  // `safe_fps` and never clamps it. A `Math.max(1, fps)` clamp here (as this
  // line used to) would read a sub-1 fps VFR capture — a rate `safeFrameRate`
  // deliberately preserves — as a 1 fps grid, so a zero-length cue would be held
  // for 1000 ms instead of the true 1000/fps and the NLE would import captions
  // at a fraction of the length the Rust exporter writes.
  const frameMs = Math.max(1, Math.round(1000 / safeExportFps(fps)));
  const cues: NleCue[] = transcript.segments
    .map((seg) => ({
      start_ms: Math.max(0, Math.round(seg.start_ms)),
      end_ms: Math.max(0, Math.round(seg.end_ms)),
      text: rustTrim(seg.text),
      // Whitespace-collapsed so a multi-word name never breaks a one-line
      // metadata field (parity with the Rust `speaker_label` helper). Text and
      // speaker both use Rust's White_Space set via rustTrim/rustSplitWords,
      // not JS `\s`, which drops a leading U+FEFF BOM yet keeps a U+0085 NEL —
      // the inverse of the Rust writers this preview mirrors.
      speaker: rustSplitWords(seg.speaker ?? "").join(" "),
    }))
    .filter((cue) => cue.text.length > 0)
    .sort((a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms);
  for (const cue of cues) {
    cue.end_ms = Math.max(cue.end_ms, cue.start_ms + frameMs);
  }
  return cues;
}

/**
 * One renderable chunk of a transcript line for karaoke-style word highlighting:
 * either a word paired with its ASR word timing, or a whitespace gap preserved
 * verbatim from the line text (so line breaks and punctuation spacing survive).
 */
export interface KaraokeChunk {
  /** Raw text of the chunk exactly as it appears in the line. */
  text: string;
  /** True for word chunks; gap chunks carry `wordIndex: null`. */
  isWord: boolean;
  /** Index into `TranscriptSegment.words` for word chunks. */
  wordIndex: number | null;
}

export interface KaraokeLine {
  /** Ordered chunks covering the whole line text (words + preserved gaps). */
  chunks: KaraokeChunk[];
  /**
   * Index of the word being spoken at the playhead, or null when the playhead
   * has not reached the first timed word yet. Resolved as the word with the
   * latest `start_ms` at or before the playhead, so a merged cue whose word
   * timings are not in time order still highlights the word actually spoken.
   */
  activeWordIndex: number | null;
}

/**
 * Builds karaoke-style render chunks for a transcript line at time `ms`, so the
 * subtitle burn-in preview can highlight the word being spoken. Pairs the line's
 * whitespace-separated tokens with the segment's word timings one-to-one and
 * preserves every gap verbatim (punctuation stays attached to its word, line
 * breaks are kept as gap chunks).
 *
 * Returns `null` — the caller must fall back to plain text — when there is no
 * usable word timing: no `words`, or a token count that disagrees with the word
 * count (e.g. after an LLM rewrap or a manual retype the timings no longer map
 * onto the text word-for-word). Never throws; `ms` outside the line simply
 * resolves to no active word or the last word.
 */
export function buildKaraokeLine(
  seg: Pick<TranscriptSegment, "text" | "words">,
  ms: number
): KaraokeLine | null {
  const words = seg.words;
  if (!words || words.length === 0) return null;
  const parts = seg.text.split(/(\s+)/);
  const wordParts = parts.filter((p) => p.trim().length > 0);
  if (wordParts.length !== words.length) return null;

  const chunks: KaraokeChunk[] = [];
  let wordIndex = 0;
  for (const part of parts) {
    if (part.length === 0) continue;
    if (part.trim().length > 0) {
      chunks.push({ text: part, isWord: true, wordIndex });
      wordIndex += 1;
    } else {
      const last = chunks[chunks.length - 1];
      if (last && !last.isWord) {
        last.text += part; // merge adjacent gaps
      } else {
        chunks.push({ text: part, isWord: false, wordIndex: null });
      }
    }
  }

  // Resolve the active word as the one with the latest start at or before the
  // playhead. `words` is not guaranteed to be in time order: a merged cue
  // concatenates the contained line's word timings onto its parent's
  // (`mergeTranscriptSegments` keeps both parts' words), so breaking on the
  // first later-starting word would strand the genuinely-spoken word sitting
  // later in the array. Scanning the whole array still lands on the last
  // started word for an ordinary, time-ordered line.
  let activeWordIndex: number | null = null;
  let latestStartMs = Number.NEGATIVE_INFINITY;
  for (let i = 0; i < words.length; i++) {
    const startMs = words[i].start_ms;
    if (startMs <= ms && startMs >= latestStartMs) {
      activeWordIndex = i;
      latestStartMs = startMs;
    }
  }
  return { chunks, activeWordIndex };
}

/** Formats milliseconds for subtitle rows (`MM:SS.mmm`, or `HH:MM:SS.mmm` if >= 1 hour). */
export function formatSegTime(ms: number): string {
  const safe = Math.max(0, Math.floor(ms));
  const hours = Math.floor(safe / 3_600_000);
  let rem = safe % 3_600_000;
  const mins = Math.floor(rem / 60_000);
  rem %= 60_000;
  const secs = Math.floor(rem / 1_000);
  const millis = rem % 1_000;
  if (hours > 0) {
    return `${pad2(hours)}:${pad2(mins)}:${pad2(secs)}.${pad3(millis)}`;
  }
  return `${pad2(mins)}:${pad2(secs)}.${pad3(millis)}`;
}

/** Transport timecode display style: SMPTE frames (`HH:MM:SS:FF`) or wall clock (`HH:MM:SS.mmm`). */
export type TransportTimecodeFormat = "smpte" | "clock";

/**
 * Formats a transport timecode for the Stage readout in the user's chosen
 * style. `smpte` delegates to [`formatSmpte`] (frame-snapped `HH:MM:SS:FF`);
 * `clock` delegates to [`formatSegTime`] (millisecond `MM:SS.mmm`, or
 * `HH:MM:SS.mmm` past an hour). Clamps negatives to zero.
 */
export function formatTransportTimecode(
  ms: number,
  fps: number,
  format: TransportTimecodeFormat
): string {
  return format === "clock"
    ? formatSegTime(ms)
    : formatSmpte(ms, fps);
}

export function msToFrame(ms: number, fps: number): number {
  return Math.floor((Math.max(0, ms) / 1000) * safeFrameRate(fps));
}

/**
 * NTSC pull-down rates, matching Rust `is_ntsc_fps` within ±0.01 fps.
 *
 * The window must stay tight: the exact pull-down values probes report
 * (24000/1001, 30000/1001, 60000/1001) are ≤ 0.001 from these spellings, while
 * true 24.000/30.000/60.000 fps media is ≥ 0.024 away. The old ±0.05 window
 * swallowed genuine 24p/30p footage and stamped a 0.1%-wrong 1001 frame grid
 * (and `<ntsc>TRUE</ntsc>`) onto media that has no pull-down.
 */
const NTSC_EXPORT_RATES = [23.976, 29.97, 59.94] as const;

/** `true` when `fps` is an NTSC pull-down rate that needs 1001-semantics. */
function isNtscExportFps(fps: number): boolean {
  return NTSC_EXPORT_RATES.some((rate) => Math.abs(fps - rate) < 0.01);
}

/**
 * Milliseconds to the *nearest* frame at the exact media rate, mirroring Rust
 * `ms_to_frames_f`: NLE exports round (never truncate) and use the true rate
 * (29.97, not 30). Truncating at a rounded rate misplaces every marker on
 * real NTSC footage by up to ~3.6 s/hour and puts any IN/OUT landing past a
 * half-frame one frame earlier than the desktop export.
 */
function msToNearestExportFrame(ms: number, fps: number): number {
  return Math.round((Math.max(0, ms) / 1000) * safeFrameRate(fps));
}

export function frameToMs(frame: number, fps: number): number {
  return Math.round((Math.max(0, frame) / safeFrameRate(fps)) * 1000);
}

/** Clamps a target seek position into the playable range `[0, durationMs]`. */
export function clampSeekMs(targetMs: number, durationMs: number): number {
  const dur = Math.max(0, durationMs);
  if (!Number.isFinite(targetMs)) return 0;
  return Math.max(0, Math.min(dur, Math.round(targetMs)));
}

/**
 * End-of-timeline seek target, shared by the `End` key and the transport
 * capsule's "Jump to end" button so a click and the shortcut can never land on
 * different frames. Never returns 0: an empty or not-yet-measured project still
 * needs a seekable position, and a non-finite duration must not poison the
 * playhead with NaN.
 */
export function resolveTimelineEndMs(durationMs: number): number {
  if (!Number.isFinite(durationMs)) return 1;
  return Math.max(1, Math.round(durationMs));
}

// ---------------------------------------------------------------------------
// A/B loop review points (`{` / `}`)
// ---------------------------------------------------------------------------

/** The two review points of an A/B loop, each unset until placed. */
export interface ABLoopPoints {
  aMs: number | null;
  bMs: number | null;
}

/**
 * Shortest span an A/B region may have (100 ms, matching the minimum cue
 * length): a tighter "region" would strobe the playhead instead of looping a
 * reviewable passage, so it is refused rather than armed.
 */
export const AB_LOOP_MIN_SPAN_MS = 100;

/**
 * Places the A or B point at the playhead. A point placed across its partner
 * swaps the pair so A always stays the earlier edge — setting B before A is
 * as valid as the reverse, and neither press silently destroys the range the
 * other press defined. Points are clamped to `>= 0`; a non-finite playhead is
 * ignored so a not-yet-measured project cannot poison the region with NaN.
 */
export function setABLoopPoint(
  points: ABLoopPoints,
  playheadMs: number,
  which: "a" | "b"
): ABLoopPoints {
  if (!Number.isFinite(playheadMs)) return points;
  const ms = Math.max(0, Math.round(playheadMs));
  const next: ABLoopPoints =
    which === "a" ? { ...points, aMs: ms } : { ...points, bMs: ms };
  if (next.aMs !== null && next.bMs !== null && next.bMs < next.aMs) {
    // Crossed placement: swap so the earlier edge is always A.
    return { aMs: next.bMs, bMs: next.aMs };
  }
  return next;
}

/** Drops both A/B points (palette command, chip × button, project switch). */
export function clearABLoopPoints(): ABLoopPoints {
  return { aMs: null, bMs: null };
}

/** A resolved, playable A/B region. */
export interface ABLoopRegion {
  startMs: number;
  endMs: number;
}

/**
 * Resolves the loop points into a playable region, or `null` when no loop is
 * armed (a point missing, both at the same instant, or a span shorter than
 * [`AB_LOOP_MIN_SPAN_MS`]). The end is clamped to the media duration so a
 * region recorded against a longer cut still loops on a trimmed timeline.
 */
export function resolveABLoopRegion(
  points: ABLoopPoints,
  durationMs: number
): ABLoopRegion | null {
  if (points.aMs === null || points.bMs === null) return null;
  if (!Number.isFinite(points.aMs) || !Number.isFinite(points.bMs)) {
    return null;
  }
  const dur = Math.max(0, Math.round(durationMs));
  const startMs = Math.max(0, Math.round(points.aMs));
  const endMs = Math.min(dur, Math.round(points.bMs));
  if (endMs - startMs < AB_LOOP_MIN_SPAN_MS) return null;
  return { startMs, endMs };
}

/**
 * Wraps a playhead that ran past the loop's end back to its start — the
 * single rule both the demo RAF ticker and the real-video player apply, so a
 * looped passage sounds identical with and without a media file loaded.
 */
export function wrapPlayheadInABLoop(
  currentMs: number,
  region: ABLoopRegion | null
): number {
  if (region === null) return currentMs;
  return currentMs >= region.endMs ? region.startMs : currentMs;
}

/** Human span for toasts and the transport chip: `5.6s`, `850ms`, `1m 04s`. */
export function formatABLoopSpan(spanMs: number): string {
  const safe = Math.max(0, Math.round(spanMs));
  if (safe < 1_000) return `${safe}ms`;
  if (safe < 60_000) {
    const secs = safe / 1_000;
    return `${secs >= 10 ? Math.round(secs) : secs.toFixed(1)}s`;
  }
  const mins = Math.floor(safe / 60_000);
  const secs = Math.floor((safe % 60_000) / 1_000);
  return `${mins}m ${pad2(secs)}s`;
}

/** Label for the transport chip: `00:04.200 → 00:09.800 · 5.6s`. */
export function describeABLoopRegion(region: ABLoopRegion): string {
  const span = formatABLoopSpan(region.endMs - region.startMs);
  return `${formatSegTime(region.startMs)} \u2192 ${formatSegTime(region.endMs)} \u00b7 ${span}`;
}

/** Timeline zoom slider bounds, in px per second (shared with SettingsPage). */
export const TIMELINE_ZOOM_MIN = 32;
export const TIMELINE_ZOOM_MAX = 240;

/**
 * Resolves the zoom target for the "reset zoom" action (⌘0 / Ctrl+0 and the
 * palette command): clamps the configured default zoom back into the slider
 * range, and falls back to a sane 100 px/s when the setting is unusable.
 */
export function resolveZoomReset(configuredDefault: number): number {
  if (!Number.isFinite(configuredDefault)) return 100;
  const rounded = Math.round(configuredDefault);
  return Math.max(TIMELINE_ZOOM_MIN, Math.min(TIMELINE_ZOOM_MAX, rounded));
}

/**
 * Resolves the zoom target for the "fit timeline to view" action: the px/s
 * value at which the full media duration spans the timeline viewport width,
 * minus the fixed sticky track-header gutter, clamped back into the slider
 * range. Returns the minimum zoom when the viewport or duration is
 * unusable, so long videos simply stay at the widest possible zoom-out.
 */
export function resolveZoomToFit(input: {
  viewportWidthPx: number;
  headerWidthPx: number;
  durationMs: number;
}): number {
  const usablePx = input.viewportWidthPx - input.headerWidthPx;
  if (
    !Number.isFinite(usablePx) ||
    usablePx <= 0 ||
    !Number.isFinite(input.durationMs) ||
    input.durationMs <= 0
  ) {
    return TIMELINE_ZOOM_MIN;
  }
  const rounded = Math.round((usablePx * 1000) / input.durationMs);
  return Math.max(TIMELINE_ZOOM_MIN, Math.min(TIMELINE_ZOOM_MAX, rounded));
}

/** What a single Escape press should do, in priority order. */
export type EscapeStep =
  | "close-overlay"
  | "cancel-drawing"
  | "clear-selection"
  | "ignore";

/**
 * Resolves the effect of one Escape press in the studio, so the global
 * handler never guesses: an open sheet/palette/menu absorbs it, an active
 * mask-drawing flow cancels instead, typing in a field is left to the field
 * (blur/cancel), and only when nothing else claims the key does it release
 * the current subtitle selection — the NLE-style "deselect" that keeps
 * single-key actions (S/X/B/C/D…) from landing on a stale line.
 */
export function resolveEscapeStep(input: {
  overlayOpen: boolean;
  drawingMaskActive: boolean;
  editing: boolean;
  hasSelection: boolean;
}): EscapeStep {
  if (input.overlayOpen) return "close-overlay";
  if (input.drawingMaskActive) return "cancel-drawing";
  if (input.editing) return "ignore";
  if (input.hasSelection) return "clear-selection";
  return "ignore";
}

/** Outcome of the Ctrl/⌘+C shortcut resolution for the subtitle editor. */
export type CmdCopyDecision = "copy-selected" | "native";

/**
 * Resolves whether Ctrl/⌘+C should copy the selected subtitle line (parity
 * with the single-key `C` shortcut) or leave the key to the platform's native
 * copy behavior.
 *
 * Native copy wins while the user is editing text or has an active text
 * selection (e.g. selected inside the export preview code box); otherwise, with
 * a subtitle line selected, the shortcut copies that line's text. With nothing
 * selected the key stays native so the browser/OS keeps full control.
 */
export function resolveCmdCopyShortcut(input: {
  editing: boolean;
  hasTextSelection: boolean;
  hasSelectedSegment: boolean;
}): CmdCopyDecision {
  if (input.editing) return "native";
  if (input.hasTextSelection) return "native";
  if (input.hasSelectedSegment) return "copy-selected";
  return "native";
}

/**
 * Frame-accurate relative seek for ←/→ NLE transport shortcuts.
 * Snaps the current position to its frame boundary, moves `frames` frames
 * (negative to go backwards), and clamps to the playable range.
 *
 * The snap grid resolves through [`safeFrameRate`] — the one frame-rate policy —
 * so it is always the same grid [`frameToMs`] converts with. A raw
 * `Math.max(1, fps)` clamp here would silently split the two clocks apart:
 * sub-1 fps media (a VFR capture tagged `1/2`, say) would snap on a 1 fps grid
 * while the conversion below runs at the true rate, so one keypress would step
 * two or three frames instead of one; and a broken rate (`0` / `NaN` from an
 * unprobed ref) would either walk a 30×-too-coarse grid or poison the playhead
 * with `NaN` instead of falling back to the shared 30 fps.
 */
export function stepFrameSeek(
  currentMs: number,
  frames: number,
  fps: number,
  durationMs: number
): number {
  // Snap to the *nearest* frame boundary (not floor), so repeated steps from a
  // rounded millisecond position never stall on the same frame.
  const snapped = Math.round((clampSeekMs(currentMs, durationMs) / 1000) * safeFrameRate(fps));
  const next = Math.max(0, snapped + Math.trunc(frames));
  return clampSeekMs(frameToMs(next, fps), durationMs);
}

/**
 * Page transport seek for the PageUp / PageDown NLE shortcuts.
 * Moves the playhead by `stepMs` (default: 5% of the timeline duration, with
 * a 1s floor so tiny clips still step), then clamps to the playable range.
 */
export function pageSeekMs(
  currentMs: number,
  direction: 1 | -1,
  durationMs: number,
  stepMs?: number
): number {
  const dur = Math.max(1, durationMs);
  const step = Math.max(1_000, Math.round(stepMs ?? dur / 20));
  return clampSeekMs(currentMs + direction * step, dur);
}

/**
 * Advances the demo/preview playhead by `deltaMs`, honoring loop playback:
 * without `loop` the playhead parks at the end; with `loop` it wraps around,
 * keeping the overshoot so seamless loops do not lose a frame.
 */
export function advancePlayheadMs(
  currentMs: number,
  deltaMs: number,
  durationMs: number,
  loop: boolean
): number {
  const dur = Math.max(1, durationMs);
  const next = Math.round(currentMs + Math.max(0, deltaMs));
  if (next < dur) return next;
  return loop ? next % dur : dur;
}

/**
 * Width (px) of the timeline's sticky-left track header column, which overlaps
 * the start of the visible scroll band (mirrors `.tc-tl-headers` in CSS).
 */
export const TIMELINE_HEADER_WIDTH_PX = 156;

/**
 * Playhead-follow scrolling for the timeline body during playback.
 *
 * `contentX` is the playhead's x position in scroll-content coordinates
 * (timeline pixels measured from the start of the sticky header column).
 * The playhead is comfortable while it sits inside the visible band
 * `[scrollLeft + leftInsetPx, scrollLeft + clientWidth - rightMarginPx]`.
 *
 * - Playhead scrolled off the left edge (under the sticky headers): realign
 *   exactly so it reappears just past the headers.
 * - Playhead approaching/past the right edge: scroll forward in one larger
 *   step (~60% of the unobstructed width) so long playback does not stutter.
 *
 * Returns `null` when no scroll is needed, otherwise the next `scrollLeft`
 * (always clamped to >= 0).
 */
export function computeFollowScrollLeft(
  scrollLeft: number,
  clientWidth: number,
  contentX: number,
  leftInsetPx: number = TIMELINE_HEADER_WIDTH_PX,
  rightMarginPx: number = 80
): number | null {
  if (!Number.isFinite(clientWidth) || clientWidth <= leftInsetPx + 1) return null;
  if (!Number.isFinite(scrollLeft) || !Number.isFinite(contentX)) return null;
  const margin = Math.max(0, Math.min(rightMarginPx, clientWidth - leftInsetPx - 1));
  let next = scrollLeft;
  if (contentX < scrollLeft + leftInsetPx) {
    next = contentX - leftInsetPx;
  } else if (contentX > scrollLeft + clientWidth - margin) {
    next = scrollLeft + Math.max(margin, Math.round((clientWidth - leftInsetPx) * 0.6));
  }
  next = Math.max(0, next);
  return Math.abs(next - scrollLeft) < 0.5 ? null : next;
}

/**
 * One-shot "reveal the playhead" scrolling for a discrete seek.
 *
 * `computeFollowScrollLeft` eases the viewport forward in ~60% strides so long
 * playback never stutters, which is the wrong shape for a jump: clicking a cue
 * ten minutes in should not crawl across the timeline. This resolves the scroll
 * in a single step — the minimum movement that brings `contentX` back inside
 * the visible band `[scrollLeft + leftInsetPx, scrollLeft + clientWidth - rightMarginPx]`:
 *
 * - Playhead already inside the band: `null` (no scroll, no jitter).
 * - Scrolled off the left (under the sticky headers): align just past them.
 * - Past the right edge: align to the right-margin boundary.
 *
 * Returns `null` when no scroll is needed, otherwise the next `scrollLeft`
 * (always clamped to >= 0).
 */
export function computeSeekRevealScrollLeft(
  scrollLeft: number,
  clientWidth: number,
  contentX: number,
  leftInsetPx: number = TIMELINE_HEADER_WIDTH_PX,
  rightMarginPx: number = 80
): number | null {
  if (!Number.isFinite(clientWidth) || clientWidth <= leftInsetPx + 1) return null;
  if (!Number.isFinite(scrollLeft) || !Number.isFinite(contentX)) return null;
  const margin = Math.max(0, Math.min(rightMarginPx, clientWidth - leftInsetPx - 1));
  const bandStart = scrollLeft + leftInsetPx;
  const bandEnd = scrollLeft + clientWidth - margin;
  let next = scrollLeft;
  if (contentX < bandStart) {
    next = contentX - leftInsetPx;
  } else if (contentX > bandEnd) {
    next = contentX - (clientWidth - margin);
  }
  next = Math.max(0, next);
  return Math.abs(next - scrollLeft) < 0.5 ? null : next;
}

// ============================================================================
// Aspect-Ratio-Aware Video Content Rect (object-fit: contain geometry)
// ============================================================================

export interface VideoContentRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

/**
 * Computes the rendered video frame rectangle inside an `object-fit: contain` container.
 * Ensures redaction overlays, hit-testing, and manual drawing stay pixel-aligned on
 * 9:16 vertical videos, 4:3, 1:1, and ultrawide 21:9 footage.
 */
export function computeVideoContentRect(
  containerW: number,
  containerH: number,
  videoW: number,
  videoH: number
): VideoContentRect {
  if (
    containerW <= 0 ||
    containerH <= 0 ||
    videoW <= 0 ||
    videoH <= 0 ||
    !Number.isFinite(videoW) ||
    !Number.isFinite(videoH)
  ) {
    return { x: 0, y: 0, w: Math.max(0, containerW), h: Math.max(0, containerH) };
  }

  const containerAspect = containerW / containerH;
  const videoAspect = videoW / videoH;

  if (Math.abs(videoAspect - containerAspect) < 1e-4) {
    return { x: 0, y: 0, w: containerW, h: containerH };
  }

  if (videoAspect > containerAspect) {
    // Letterboxed top/bottom (e.g. 21:9 inside 16:9)
    const w = containerW;
    const h = containerW / videoAspect;
    return { x: 0, y: (containerH - h) * 0.5, w, h };
  }

  // Pillarboxed left/right (e.g. 9:16 vertical or 4:3 inside 16:9)
  const h = containerH;
  const w = containerH * videoAspect;
  return { x: (containerW - w) * 0.5, y: 0, w, h };
}

// ============================================================================
// Smart Auto-Cut Span Hygiene (mirrors tinycut-ai-audio)
// ============================================================================

/**
 * How far apart two enabled cut spans may be and still count as one run when playback
 * *skips* over cuts. Deliberately wider than {@link mergeEnabledCutSpans}' `0`, so a pair of
 * back-to-back cuts is jumped in a single seek instead of landing in the 8 ms sliver between
 * them. This is a playback affordance only — it never feeds the exported keep ranges.
 */
export const CUT_SKIP_BRIDGE_MS = 20;

/** Provenance order when a tidy pass folds overlapping spans into one: a hand-painted cut
 * outranks a detected one, mirroring `tinycut_ai_audio::cut_reason_rank`. */
function cutReasonRank(reason: CutReason): number {
  switch (reason) {
    case "silence":
      return 0;
    case "repeated_take":
      return 1;
    case "manual":
      return 2;
  }
}

function isUsableCut(c: CutSpan): boolean {
  return (
    Number.isFinite(c.start_ms) &&
    Number.isFinite(c.end_ms) &&
    c.enabled &&
    c.end_ms > c.start_ms
  );
}

/**
 * Merges enabled [`CutSpan`]s into sorted, non-overlapping `(start_ms, end_ms)` runs, clamped to
 * `[0, durationMs]` when a duration is given. Mirrors `tinycut_ai_audio::normalize_enabled_cuts`
 * so every duration readout in the Studio agrees with what the exporter really removes.
 *
 * `bridgeMs` widens the merge rule (default `0`: touching spans merge, matching Rust) for the
 * playback cut-skip, which wants neighbouring cuts jumped in one seek.
 */
export function mergeEnabledCutSpans(
  cuts: CutSpan[],
  opts?: { durationMs?: number; bridgeMs?: number }
): [number, number][] {
  const durationMs = opts?.durationMs;
  const bridge = Math.max(0, opts?.bridgeMs ?? 0);
  const active: [number, number][] = [];
  for (const c of cuts) {
    if (!isUsableCut(c)) continue;
    let start = c.start_ms;
    let end = c.end_ms;
    if (durationMs !== undefined) {
      const limit = Math.max(0, durationMs);
      start = Math.min(start, limit);
      end = Math.min(end, limit);
    }
    if (end > start) active.push([start, end]);
  }
  if (active.length === 0) return [];
  active.sort((a, b) => a[0] - b[0] || a[1] - b[1]);

  const merged: [number, number][] = [];
  for (const [start, end] of active) {
    const last = merged[merged.length - 1];
    if (last && start <= last[1] + bridge) {
      last[1] = Math.max(last[1], end);
    } else {
      merged.push([start, end]);
    }
  }
  return merged;
}

/**
 * Timeline duration an enabled cut list actually removes, counting a region covered by two
 * overlapping spans only once. Summing `end_ms - start_ms` per span double-counts the overlap
 * where a detected silence and a bad take (or a hand-painted cut) cover the same milliseconds,
 * so the Skip Cuts readout would advertise more saved time than the export removes.
 */
export function totalEnabledCutMs(
  cuts: CutSpan[],
  durationMs?: number
): number {
  return mergeEnabledCutSpans(cuts, { durationMs }).reduce(
    (acc, [start, end]) => acc + (end - start),
    0
  );
}

/**
 * How much **new** cut time `added` contributes on top of `existing` — the union of both lists
 * minus the union `existing` already covered. Re-running a detector over media that already has
 * cuts therefore never inflates the reported savings.
 */
export function netNewCutMs(
  existing: CutSpan[],
  added: CutSpan[],
  durationMs?: number
): number {
  const base = totalEnabledCutMs(existing, durationMs);
  const combined = totalEnabledCutMs([...existing, ...added], durationMs);
  return Math.max(0, combined - base);
}

/** Result of {@link tidyCutSpans}. */
export interface CutTidyResult {
  /** Sorted by `(start_ms, end_ms)`; disabled and non-overlapping spans are unchanged. */
  spans: CutSpan[];
  /** How many spans disappeared into a wider merged span. */
  collapsed: number;
}

/**
 * Folds every run of overlapping or touching **enabled** cut spans into one span, so the timeline
 * shows a single chip per region the exporter actually removes. Mirrors
 * `tinycut_ai_audio::tidy_cut_spans`.
 *
 * A merged span keeps the strongest provenance in the run (`manual` over `repeated_take` over
 * `silence`), so a cut the creator painted by hand is never relabelled as machine-detected.
 * Disabled and degenerate spans are copied through verbatim — the pass is strictly non-destructive.
 */
export function tidyCutSpans(cuts: CutSpan[]): CutTidyResult {
  const enabled = cuts
    .filter(isUsableCut)
    .sort((a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms);

  const merged: CutSpan[] = [];
  let collapsed = 0;
  for (const c of enabled) {
    const last = merged[merged.length - 1];
    if (last && c.start_ms <= last.end_ms) {
      last.end_ms = Math.max(last.end_ms, c.end_ms);
      if (cutReasonRank(c.reason) > cutReasonRank(last.reason)) {
        last.reason = c.reason;
      }
      collapsed += 1;
    } else {
      merged.push({ ...c });
    }
  }

  const spans = [
    ...merged,
    ...cuts.filter((c) => !c.enabled || c.end_ms <= c.start_ms).map((c) => ({ ...c })),
  ].sort((a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms);

  return { spans, collapsed };
}

/** Whether a tidy pass would actually change anything (drives the toolbar button's visibility). */
export function hasOverlappingCutSpans(cuts: CutSpan[]): boolean {
  return tidyCutSpans(cuts).collapsed > 0;
}

/**
 * Replaces the cut at `index` with `next`, re-sorts the list, and resolves the **new** index of
 * that same span. Editing a cut's In/Out point moves it in the sorted list, so keeping the old
 * index left the Auto-Cut strip showing (and about to edit) a different span's timings.
 */
export function replaceCutSpan(
  cuts: CutSpan[],
  index: number,
  next: CutSpan
): { spans: CutSpan[]; selectedIndex: number | null } {
  if (index < 0 || index >= cuts.length) {
    return { spans: cuts, selectedIndex: null };
  }
  const spans = cuts.map((c, i) => (i === index ? next : c));
  spans.sort((a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms);
  const at = spans.indexOf(next);
  return { spans, selectedIndex: at >= 0 ? at : null };
}

// ============================================================================
// Smart Auto-Cut Transcript Timing Remapper (mirrors tinycut-ai-audio)
// ============================================================================

function cutTimeBefore(tsMs: number, mergedCuts: [number, number][]): number {
  let removed = 0;
  for (const [start, end] of mergedCuts) {
    if (end <= tsMs) {
      removed += end - start;
    } else if (start < tsMs) {
      removed += tsMs - start;
      break;
    } else {
      break;
    }
  }
  return removed;
}

function cutOverlapMs(
  startMs: number,
  endMs: number,
  mergedCuts: [number, number][]
): number {
  let overlap = 0;
  for (const [cs, ce] of mergedCuts) {
    if (ce <= startMs) continue;
    if (cs >= endMs) break;
    const lo = Math.max(startMs, cs);
    const hi = Math.min(endMs, ce);
    if (hi > lo) overlap += hi - lo;
  }
  return overlap;
}

/**
 * Remaps a `Transcript` onto the compacted post-cut timeline defined by enabled `CutSpan`s.
 * Mirrors `tinycut_ai_audio::remap_transcript_for_cuts` so Export Drawer live preview and
 * clipboard copy match the Rust exporter exactly: segments at least 80% covered by cuts are
 * dropped, and so are their words — a word whose span is at least 80% inside removed time (or
 * a zero-length word sitting inside a cut) exists only on deleted frames and never resurfaces
 * in the preview. Surviving words are shifted by the removed time before them and clamped into
 * their segment's remapped `[start_ms, end_ms]`, with `end_ms > start_ms` guaranteed; a word
 * whose compressed sliver cannot fit that window is dropped with the removed frames.
 */
export function remapTranscriptForCuts(
  transcript: Transcript,
  cuts: CutSpan[]
): Transcript {
  const merged = mergeEnabledCutSpans(cuts);
  if (merged.length === 0) return transcript;

  const segments = [];
  for (const seg of transcript.segments) {
    const segDur = Math.max(0, seg.end_ms - seg.start_ms);
    if (segDur > 0) {
      const covered = cutOverlapMs(seg.start_ms, seg.end_ms, merged);
      if (covered * 100 >= segDur * 80) {
        continue;
      }
    } else if (merged.some(([cs, ce]) => seg.start_ms >= cs && seg.start_ms < ce)) {
      continue;
    }

    const newStart = Math.max(0, seg.start_ms - cutTimeBefore(seg.start_ms, merged));
    const newEnd = Math.max(
      newStart + 1,
      seg.end_ms - cutTimeBefore(seg.end_ms, merged)
    );
    const words = [];
    for (const w of seg.words) {
      const wDur = Math.max(0, w.end_ms - w.start_ms);
      if (wDur > 0) {
        if (cutOverlapMs(w.start_ms, w.end_ms, merged) * 100 >= wDur * 80) continue;
      } else if (merged.some(([cs, ce]) => w.start_ms >= cs && w.start_ms < ce)) {
        continue;
      }
      const remappedStart = Math.max(0, w.start_ms - cutTimeBefore(w.start_ms, merged));
      const ws = Math.max(newStart, Math.min(newEnd, remappedStart));
      const we = Math.min(newEnd, Math.max(ws + 1, w.end_ms - cutTimeBefore(w.end_ms, merged)));
      if (we <= ws) {
        // The word's surviving sliver does not fit inside the segment's compressed window
        // (a cut-straddling word past the segment's surviving content): it only exists on
        // removed frames, so it is dropped instead of resurfacing as a zero-length timing.
        continue;
      }
      words.push({ ...w, start_ms: ws, end_ms: we });
    }

    segments.push({
      ...seg,
      start_ms: newStart,
      end_ms: newEnd,
      words,
    });
  }

  return { ...transcript, segments };
}

// ============================================================================
// Subtitle Line Split & Merge (shared by timeline buttons and keyboard shortcuts)
// ============================================================================

export interface SplitSegmentResult {
  left: TranscriptSegment;
  right: TranscriptSegment;
}

/**
 * Splits a subtitle segment at its word midpoint, mirroring the Raw-ASR word split,
 * word-timing redistribution, and midpoint timing used by the inspector's Split button.
 * Returns `null` when the line has fewer than two words (nothing to split).
 */
export function splitTranscriptSegment(
  seg: TranscriptSegment,
  rightId: string
): SplitSegmentResult | null {
  const words = seg.text.trim().split(/\s+/).filter(Boolean);
  if (words.length < 2) return null;
  const mid = Math.floor(words.length / 2);
  const leftTxt = words.slice(0, mid).join(" ");
  const rightTxt = words.slice(mid).join(" ");
  const rawWords = seg.raw_asr.trim().split(/\s+/).filter(Boolean);
  const rawMid = Math.floor(rawWords.length / 2);
  const leftRaw =
    rawWords.length >= 2 ? rawWords.slice(0, rawMid).join(" ") : seg.raw_asr;
  const rightRaw =
    rawWords.length >= 2 ? rawWords.slice(rawMid).join(" ") : "";
  const midMs =
    seg.start_ms +
    Math.floor(Math.max(0, seg.end_ms - seg.start_ms) / 2);
  const leftWords = seg.words.filter((w) => w.start_ms < midMs);
  const rightWords = seg.words.filter((w) => w.start_ms >= midMs);
  return {
    left: {
      ...seg,
      end_ms: midMs,
      raw_asr: leftRaw,
      text: leftTxt,
      words: leftWords,
    },
    right: {
      id: rightId,
      start_ms: midMs,
      end_ms: seg.end_ms,
      raw_asr: rightRaw,
      llm_draft: null,
      text: rightTxt,
      speaker: seg.speaker,
      words: rightWords,
    },
  };
}

/**
 * NLE-style "split at playhead": cuts a subtitle cue at the word boundary closest to the
 * playhead. The cue must strictly contain the playhead, and the split lands on the first
 * word starting at-or-after it, so words to the left of the playhead stay on the left.
 * Returns `null` (fall back to the midpoint split) when the playhead is outside the cue,
 * the line has fewer than two words, there is no usable word timing, or the chosen
 * boundary is not strictly interior — so callers can always try this before
 * [`splitTranscriptSegment`].
 */
export function splitTranscriptSegmentAtMs(
  seg: TranscriptSegment,
  rightId: string,
  splitMs: number
): SplitSegmentResult | null {
  if (!Number.isFinite(splitMs)) return null;
  if (splitMs <= seg.start_ms || splitMs >= seg.end_ms) return null;
  const words = seg.text.trim().split(/\s+/).filter(Boolean);
  if (words.length < 2) return null;
  if (seg.words.length < 2) return null;
  // Words to the left of the playhead stay left; the cut lands on the next word's start.
  const cutIndex = seg.words.filter((w) => w.start_ms < splitMs).length;
  if (cutIndex < 1 || cutIndex > Math.min(seg.words.length, words.length) - 1) return null;
  const cutMs = seg.words[cutIndex].start_ms;
  if (cutMs <= seg.start_ms || cutMs >= seg.end_ms) return null;
  const rawWords = seg.raw_asr.trim().split(/\s+/).filter(Boolean);
  const rawCut = Math.min(Math.max(cutIndex, 1), rawWords.length - 1);
  const leftRaw = rawWords.length >= 2 ? rawWords.slice(0, rawCut).join(" ") : seg.raw_asr;
  const rightRaw = rawWords.length >= 2 ? rawWords.slice(rawCut).join(" ") : "";
  const leftTextWords = words.slice(0, cutIndex);
  const rightTextWords = words.slice(cutIndex);
  return {
    left: {
      ...seg,
      end_ms: cutMs,
      raw_asr: leftRaw,
      text: leftTextWords.join(" "),
      words: seg.words.filter((w) => w.start_ms < cutMs),
    },
    right: {
      id: rightId,
      start_ms: cutMs,
      end_ms: seg.end_ms,
      raw_asr: rightRaw,
      llm_draft: null,
      text: rightTextWords.join(" "),
      speaker: seg.speaker,
      words: seg.words.filter((w) => w.start_ms >= cutMs),
    },
  };
}

/**
 * Merges `next` into `cur`, mirroring the inspector's Merge button: the merged line keeps
 * `cur`'s id and speaker, spans to the *later* of the two ends, joins text/raw-ASR/word
 * timings, and only preserves an LLM draft when one of the two lines has one.
 */
export function mergeTranscriptSegments(
  cur: TranscriptSegment,
  next: TranscriptSegment
): TranscriptSegment {
  const mergedDraft =
    cur.llm_draft || next.llm_draft
      ? `${(cur.llm_draft ?? cur.text).trim()} ${(next.llm_draft ?? next.text).trim()}`.trim()
      : null;
  return {
    ...cur,
    // The merged cue must span BOTH parts, so its end is the LATER of the two
    // ends — not blindly `next.end_ms`. List-adjacent lines do not have to end
    // later: ASR overlaps, hand edge-trims (`[` / `]`), chip drags, and
    // Alt+↑/↓ reorders can leave `next` temporally *contained* in `cur` (e.g.
    // cur [0, 5000], next [1000, 3000]). Taking `next.end_ms` verbatim then
    // regressed the merged cue's end to the contained line's — the cue's tail
    // silently vanished from the subtitle display and every export, while the
    // merged cue's own joined word timings (which keep their absolute stamps)
    // ran past its claimed end, leaving karaoke highlight and beep-window
    // narrowing reading timings the cue no longer covers. `Math.max` keeps
    // every seam/overlap merge byte-identical (the following line always ends
    // later there) and only changes the contained case, which never grows.
    end_ms: Math.max(cur.end_ms, next.end_ms),
    text: `${cur.text.trim()} ${next.text.trim()}`.trim(),
    raw_asr: `${cur.raw_asr.trim()} ${next.raw_asr.trim()}`.trim(),
    llm_draft: mergedDraft,
    words: [...cur.words, ...next.words],
  };
}

export interface DeleteSegmentResult {
  transcript: Transcript;
  deleted: TranscriptSegment;
  /** The segment to select next: the one after the deleted line, or the one before it. */
  nextSelectedId: string | null;
}

/**
 * Removes a subtitle line from the transcript (Delete key / inspector "Delete segment"
 * button). Selection moves to the following line when one exists, otherwise to the
 * previous line, so the user can keep pressing Delete to sweep the timeline.
 */
export function deleteTranscriptSegment(
  transcript: Transcript,
  segmentId: string
): DeleteSegmentResult | null {
  const at = transcript.segments.findIndex((s) => s.id === segmentId);
  if (at < 0) return null;
  const deleted = transcript.segments[at];
  const nextSelectedId =
    transcript.segments[at + 1]?.id ?? transcript.segments[at - 1]?.id ?? null;
  return {
    transcript: {
      ...transcript,
      segments: transcript.segments.filter((s) => s.id !== segmentId),
    },
    deleted,
    nextSelectedId,
  };
}

export interface DuplicateSegmentResult {
  transcript: Transcript;
  duplicated: TranscriptSegment;
  /** The id of the freshly inserted copy, selected right after duplication. */
  newSelectedId: string;
}

/**
 * Inserts a copy of a subtitle line directly below the original (⌘D in the
 * global shortcuts and the inspector's Duplicate button). The copy gets a
 * brand-new id and deep-copied word timings; text, raw ASR, LLM draft, and
 * speaker are carried over verbatim.
 */
export function duplicateTranscriptSegment(
  transcript: Transcript,
  segmentId: string,
  newId: string
): DuplicateSegmentResult | null {
  const at = transcript.segments.findIndex((s) => s.id === segmentId);
  if (at < 0) return null;
  const src = transcript.segments[at];
  const copy: TranscriptSegment = {
    ...src,
    id: newId,
    words: src.words.map((w) => ({ ...w })),
  };
  const nextList = [...transcript.segments];
  nextList.splice(at + 1, 0, copy);
  return {
    transcript: { ...transcript, segments: nextList },
    duplicated: copy,
    newSelectedId: newId,
  };
}

export interface InsertCueResult {
  transcript: Transcript;
  /** The freshly created, still-empty cue. */
  inserted: TranscriptSegment;
  /** The id of the fresh cue — selection moves to it so the user can type. */
  newSelectedId: string;
}

/** Default duration for a hand-inserted subtitle cue, before clamping. */
export const DEFAULT_INSERT_CUE_DURATION_MS = 2_000;

/**
 * Inserts a brand-new (empty) subtitle cue at the playhead — the "I" key and
 * the command palette's "Insert New Subtitle Line". ASR sometimes drops a
 * phrase entirely, and split/duplicate can't recover words that were never
 * transcribed, so this creates a fresh cue the user can type into.
 *
 * Placement rules (the transcript must stay overlap-free). The clamping cues
 * are the temporal neighbours — selected by timing, never by list position,
 * because Alt+↑/↓ reordering decouples the two orders:
 * - When the playhead sits in a gap between cues, the new cue starts there and
 *   is clamped so it never crosses the following cue's start.
 * - When the playhead sits *inside* a cue, the new cue is placed directly after
 *   that cue (at its end), so no existing line is ever overlapped.
 * - When appending after the last cue, the cue keeps the default duration.
 *
 * Returns `null` when the available room is shorter than
 * `MIN_SUBTITLE_TRIM_DURATION_MS` — the caller should tell the user there is
 * no space for a new line at the playhead.
 */
export function insertSubtitleCueAtMs(
  transcript: Transcript,
  playheadMs: number,
  newId: string,
  defaultDurationMs: number = DEFAULT_INSERT_CUE_DURATION_MS
): InsertCueResult | null {
  const segs = transcript.segments;
  const ms = Math.max(0, Math.floor(playheadMs));

  // Temporal neighbours are selected by timing, not by list position:
  // Alt+↑/↓ (moveTranscriptSegment) swaps whole lines, so the array order is
  // the subtitle list's display order and can disagree with time order.
  // Clamping against array neighbours could drop the new cue on top of a line
  // that is not actually next to it in time. On a time-sorted transcript this
  // picks exactly the cues the old boundary scan picked.
  let prev: TranscriptSegment | undefined;
  let prevIdx = -1;
  let next: TranscriptSegment | undefined;
  for (let i = 0; i < segs.length; i++) {
    const seg = segs[i];
    if (seg.start_ms <= ms) {
      // The latest-starting cue at or before the playhead; ties keep the
      // later list position, matching "last cue before the boundary" on a
      // sorted transcript.
      if (!prev || seg.start_ms >= prev.start_ms) {
        prev = seg;
        prevIdx = i;
      }
    } else if (!next || seg.start_ms < next.start_ms) {
      next = seg;
    }
  }

  // If the playhead sits inside the temporally preceding cue, start the new
  // cue at that cue's end instead of overlapping it.
  let start = ms;
  if (prev && ms < prev.end_ms) {
    start = prev.end_ms;
  }

  // Clamp against the temporally following cue (or keep the default duration
  // when there is none, i.e. appending after the last line).
  let end = start + Math.max(1, Math.floor(defaultDurationMs));
  if (next) end = Math.min(end, next.start_ms);
  if (end - start < MIN_SUBTITLE_TRIM_DURATION_MS) return null;

  const inserted: TranscriptSegment = {
    id: newId,
    start_ms: start,
    end_ms: end,
    raw_asr: "",
    llm_draft: null,
    text: "",
    speaker: null,
    words: [],
  };
  const nextList = [...segs];
  // The fresh line lands directly after its temporal predecessor in the list
  // (or at the very top when it precedes every line), so the list keeps
  // reading in playback order around the new cue.
  nextList.splice(prevIdx + 1, 0, inserted);
  return {
    transcript: { ...transcript, segments: nextList },
    inserted,
    newSelectedId: newId,
  };
}

/** The only mouse button that may drop a new cue on the timeline lane. */
export const TIMELINE_INSERT_PRIMARY_BUTTON = 0;

export interface TimelineInsertClickInput {
  /** `MouseEvent.button` — 0 is the primary (left) button. */
  button: number;
  /** True when the double-click landed on an existing timeline cue chip. */
  onCueChip: boolean;
  /** Timeline time under the cursor in ms (already snapped/clamped by the caller). */
  clickMs: number;
  /** Total media duration in ms. */
  durationMs: number;
}

/**
 * Why a timeline double-click did *not* create a new subtitle line.
 * - `ignore-cue-chip`: the cue chip owns the click (it selects/retimes itself).
 * - `ignore-button`: middle/right button belongs to pan or context menus.
 * - `ignore-out-of-range`: no usable timeline position (NaN, negative, past end).
 */
export type TimelineInsertClickDecision =
  | "insert"
  | "ignore-cue-chip"
  | "ignore-button"
  | "ignore-out-of-range";

/**
 * Decides whether a double-click on the timeline's subtitle lane should drop a
 * brand-new cue right there — the pointer analogue of the `I` key, for the gap
 * the creator is actually looking at.
 *
 * Rules: only the primary button, never a double-click that landed on an
 * existing cue chip (that cue keeps its select/retime behaviour), and only at a
 * finite time inside `[0, durationMs]`.
 */
export function resolveTimelineInsertClick(
  input: TimelineInsertClickInput
): TimelineInsertClickDecision {
  if (input.button !== TIMELINE_INSERT_PRIMARY_BUTTON) return "ignore-button";
  if (input.onCueChip) return "ignore-cue-chip";
  const { clickMs, durationMs } = input;
  if (
    !Number.isFinite(clickMs) ||
    clickMs < 0 ||
    !Number.isFinite(durationMs) ||
    clickMs > durationMs
  ) {
    return "ignore-out-of-range";
  }
  return "insert";
}

export interface MoveSegmentResult {
  transcript: Transcript;
  /** The line that was moved, now sitting at its new position. */
  moved: TranscriptSegment;
  /** The id of the line that swapped places with the moved one. */
  swappedWithId: string;
}

/**
 * Moves a subtitle line up or down past its neighbour (Alt+↑ / Alt+↓ in the
 * global shortcuts and the command palette). The whole line — text, timing,
 * and word timestamps — swaps places with the adjacent one, so the line keeps
 * its own timings while changing its position in the subtitle list. List
 * order and time order are therefore independent after a move, and anything
 * that reasons about temporal neighbours (cue insertion, split-line merge
 * planning) must select them by timing instead of array adjacency. Returns
 * null when the line is already at the edge of the list or the id no longer
 * exists.
 */
export function moveTranscriptSegment(
  transcript: Transcript,
  segmentId: string,
  direction: -1 | 1
): MoveSegmentResult | null {
  if (direction !== -1 && direction !== 1) return null;
  const at = transcript.segments.findIndex((s) => s.id === segmentId);
  const neighbor = at + direction;
  if (at < 0 || neighbor < 0 || neighbor >= transcript.segments.length) {
    return null;
  }
  const nextList = [...transcript.segments];
  const moved = nextList[at];
  const neighborSeg = nextList[neighbor];
  nextList[at] = neighborSeg;
  nextList[neighbor] = moved;
  return {
    transcript: { ...transcript, segments: nextList },
    moved,
    swappedWithId: neighborSeg.id,
  };
}

/**
 * Shifts a subtitle line's timing by `deltaMs` (the `,` / `.` nudge shortcuts),
 * moving start, end, and every word timing together so duration is preserved.
 * The line never crosses t=0: when the shift would push `start_ms` negative, the
 * line is clamped flush against the start of the timeline instead.
 */
export function shiftTranscriptSegment(
  seg: TranscriptSegment,
  deltaMs: number
): TranscriptSegment {
  if (deltaMs === 0) return { ...seg, words: seg.words.map((w) => ({ ...w })) };
  const rawStart = seg.start_ms + deltaMs;
  const start = Math.max(0, rawStart);
  const applied = start - seg.start_ms;
  const end = Math.max(start + 1, seg.end_ms + applied);
  return {
    ...seg,
    start_ms: start,
    end_ms: end,
    words: seg.words.map((w) => ({
      ...w,
      start_ms: Math.max(0, w.start_ms + applied),
      end_ms: Math.max(0, w.end_ms + applied),
    })),
  };
}

// ============================================================================
// Timeline Clip Drag-to-Retime (pointer drag on a timeline subtitle clip)
// ============================================================================

/** Pixels of pointer travel before a press on a timeline clip counts as a drag
 *  instead of a click-to-select, so tiny hand tremor never retimes a cue. */
export const SUBTITLE_CLIP_DRAG_THRESHOLD_PX = 4;

export interface DragTranscriptSegmentResult {
  /** The retimed segment (the source segment is never mutated). */
  segment: TranscriptSegment;
  /** Offset actually applied in ms — smaller than requested when clamped. */
  appliedDeltaMs: number;
  /** True when the drag stopped early at t=0 or at the end of the media. */
  clamped: boolean;
  /** False when the cue could not move at all (zero delta or no room left). */
  changed: boolean;
}

/**
 * Slides a subtitle cue along the timeline by `deltaMs` while dragging its clip
 * on the timeline — start, end, and every word timing move together, so the cue
 * keeps its duration and its reading speed. The cue is stopped at t=0 and at the
 * end of the media (`durationMs`), so a clip can never be dragged off either end
 * of the timeline; `appliedDeltaMs` / `clamped` report what actually happened so
 * the drag can tell the editor it hit the edge. Overlaps with neighbouring cues
 * are deliberately allowed — the inspector's "Dups/Overlap" fix trims those in
 * one undoable step. Returns the segment untouched for a non-finite delta.
 */
export function dragTranscriptSegment(
  seg: TranscriptSegment,
  deltaMs: number,
  durationMs: number
): DragTranscriptSegmentResult {
  if (!Number.isFinite(deltaMs) || deltaMs === 0) {
    return {
      segment: { ...seg, words: seg.words.map((w) => ({ ...w })) },
      appliedDeltaMs: 0,
      clamped: false,
      changed: false,
    };
  }
  const spanMs = Math.max(1, Math.floor(seg.end_ms - seg.start_ms));
  const duration = Number.isFinite(durationMs) ? Math.floor(durationMs) : 0;
  // A cue longer than the media (or a zero-length timeline) pins to t=0 instead
  // of being allowed a negative start.
  const latestStart = duration > 0 ? Math.max(0, duration - spanMs) : 0;
  const rawStart = seg.start_ms + deltaMs;
  const start = Math.max(0, Math.min(rawStart, latestStart));
  const clamped = start !== rawStart;
  const appliedDeltaMs = start - seg.start_ms;
  if (appliedDeltaMs === 0) {
    return {
      segment: { ...seg, words: seg.words.map((w) => ({ ...w })) },
      appliedDeltaMs: 0,
      clamped,
      changed: false,
    };
  }
  return {
    segment: shiftTranscriptSegment(seg, appliedDeltaMs),
    appliedDeltaMs,
    clamped,
    changed: true,
  };
}

// ============================================================================
// Subtitle Edge Trim at Playhead (`[` / `]` shortcuts)
// ============================================================================

/** Which edge of a subtitle cue the playhead trims (`[` = in, `]` = out). */
export type SubtitleTrimEdge = "in" | "out";

export interface TrimSubtitleToPlayheadResult {
  /** The trimmed segment (the original is never mutated). */
  segment: TranscriptSegment;
  /** False when the edge already sits at the playhead (or is pinned there). */
  changed: boolean;
  /** True when the playhead overshot and the trim stopped at the minimum cue length. */
  clamped: boolean;
}

/**
 * Minimum cue duration kept after an edge trim, so `[` / `]` can never collapse
 * a subtitle line to zero (or negative) length.
 */
export const MIN_SUBTITLE_TRIM_DURATION_MS = 100;

/**
 * Trims the selected edge of a subtitle line to the playhead — the classic NLE
 * "Set In / Set Out" move: park the playhead where the speech starts and press
 * `[` to pull the cue's in-point onto it (or `]` at the spoken end for the
 * out-point). The playhead never overshoots `minDurationMs` from the opposite
 * edge (`clamped` reports that), and word timings are re-clamped inside the
 * new cue window so downstream reading-speed and beep logic stay consistent.
 */
export function trimTranscriptSegmentEdge(
  seg: TranscriptSegment,
  playheadMs: number,
  edge: SubtitleTrimEdge,
  minDurationMs: number = MIN_SUBTITLE_TRIM_DURATION_MS
): TrimSubtitleToPlayheadResult {
  const minMs = Math.max(1, Math.floor(minDurationMs));
  const ms = Math.max(0, Math.floor(playheadMs));
  let start = seg.start_ms;
  let end = seg.end_ms;
  let clamped = false;
  if (edge === "in") {
    const floorMs = seg.end_ms - minMs;
    clamped = ms > floorMs;
    start = Math.max(0, Math.min(ms, floorMs));
  } else {
    const ceilMs = seg.start_ms + minMs;
    clamped = ms < ceilMs;
    end = Math.max(ceilMs, ms);
  }
  const nextStart = start;
  const nextEnd = Math.max(nextStart + 1, end);
  const changed = nextStart !== seg.start_ms || nextEnd !== seg.end_ms;
  return {
    segment: changed
      ? {
          ...seg,
          start_ms: nextStart,
          end_ms: nextEnd,
          words: clampWordsToCueWindow(seg.words, nextStart, nextEnd),
        }
      : { ...seg },
    changed,
    clamped,
  };
}

/**
 * Re-clamps word timestamps into a cue window after an edge move, so a trimmed
 * cue never reports a word starting before its own in-point (or ending after
 * its out-point). Shared by the `[` / `]` playhead trim and the timeline's
 * drag-to-resize handles so both agree on what "inside the cue" means.
 */
function clampWordsToCueWindow(
  words: WordTiming[],
  startMs: number,
  endMs: number
): WordTiming[] {
  const clampWord = (v: number): number =>
    Math.min(endMs, Math.max(startMs, v));
  return words.map((w) => {
    const wStart = clampWord(w.start_ms);
    return {
      ...w,
      start_ms: wStart,
      end_ms: Math.max(wStart, clampWord(w.end_ms)),
    };
  });
}

// ============================================================================
// Subtitle Clip Edge Resize (drag a cue's in / out handle on the timeline)
// ============================================================================

/** Which edge of a timeline subtitle clip the pointer drags (`in` = start). */
export type SubtitleClipEdge = "in" | "out";

/**
 * What stopped a clip-edge drag short of the pointer, so the toast can say why
 * the cue did not follow the cursor:
 * - `start` / `end`: the start of the timeline / the end of the media.
 * - `neighbor`: the adjacent cue's edge (captions never stack on each other).
 * - `min-duration`: the opposite edge is at the minimum cue length.
 */
export type SubtitleClipClamp = "start" | "end" | "neighbor" | "min-duration";

export interface ResizeSubtitleClipInput {
  /** The cue exactly as it was when the drag began (never mutated). */
  segment: TranscriptSegment;
  /** Which edge the pointer is pulling. */
  edge: SubtitleClipEdge;
  /** Signed timeline delta (ms) the pointer applied to that edge. */
  deltaMs: number;
  /** Timeline start bound (t=0 by default). */
  minStartMs?: number;
  /** Timeline end bound — the media duration, so no caption hangs off the end. */
  maxEndMs?: number;
  /** Hard cue-length floor; defaults to `MIN_SUBTITLE_TRIM_DURATION_MS`. */
  minDurationMs?: number;
  /** Previous cue's end: an in-point may never slide past it. */
  prevEndMs?: number | null;
  /** Next cue's start: an out-point may never slide past it. */
  nextStartMs?: number | null;
}

export interface ResizeSubtitleClipResult {
  /** The resized cue (the source segment is never mutated). */
  segment: TranscriptSegment;
  /** False when the edge is already pinned where the pointer asked for it. */
  changed: boolean;
  /** Signed ms the dragged edge actually moved (negative = earlier). */
  appliedDeltaMs: number;
  /** Why the drag stopped short, or null when it landed where asked. */
  clamp: SubtitleClipClamp | null;
}

/**
 * Chronological neighbours of one cue, used to keep a resize from stacking two
 * captions on top of each other. Sorts by `(start_ms, end_ms)` first, so an
 * out-of-order or overlapping transcript still yields the visually adjacent
 * clips rather than the array neighbours.
 */
export function subtitleClipNeighbors(
  segments: TranscriptSegment[],
  segmentId: string
): { prevEndMs: number | null; nextStartMs: number | null } {
  const ordered = [...segments].sort(
    (a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms
  );
  const idx = ordered.findIndex((s) => s.id === segmentId);
  if (idx < 0) return { prevEndMs: null, nextStartMs: null };
  return {
    prevEndMs: idx > 0 ? ordered[idx - 1]?.end_ms ?? null : null,
    nextStartMs: ordered[idx + 1]?.start_ms ?? null,
  };
}

/**
 * Resizes one edge of a timeline subtitle clip by the dragged delta — the
 * pointer sibling of the `[` / `]` playhead trim, aimed at the edge the creator
 * is looking at instead of wherever the playhead happens to be.
 *
 * The dragged edge may never cross t=0, the end of the media, the neighbouring
 * cue's edge, or the opposite edge minus `minDurationMs`; `clamp` reports which
 * of those stopped it. Word timings are re-clamped inside the new window so
 * reading-speed, auto-beep, and export logic stay consistent.
 */
export function resizeSubtitleClipEdge(
  input: ResizeSubtitleClipInput
): ResizeSubtitleClipResult {
  const seg = input.segment;
  const minMs = Math.max(
    1,
    Math.floor(
      Number.isFinite(input.minDurationMs)
        ? (input.minDurationMs as number)
        : MIN_SUBTITLE_TRIM_DURATION_MS
    )
  );
  const delta = Number.isFinite(input.deltaMs) ? Math.round(input.deltaMs) : 0;
  const timelineStart = Number.isFinite(input.minStartMs)
    ? Math.max(0, Math.floor(input.minStartMs as number))
    : 0;
  const mediaEnd = Number.isFinite(input.maxEndMs)
    ? Math.floor(input.maxEndMs as number)
    : Number.POSITIVE_INFINITY;

  let start = seg.start_ms;
  let end = seg.end_ms;
  let clamp: SubtitleClipClamp | null = null;

  if (input.edge === "in") {
    const neighborEnd = Number.isFinite(input.prevEndMs)
      ? Math.floor(input.prevEndMs as number)
      : Number.NEGATIVE_INFINITY;
    // Never earlier than t=0 nor past the previous cue's end.
    const floorMs = Math.max(timelineStart, neighborEnd);
    // Never so late that the cue drops below the minimum readable length.
    let ceilMs = seg.end_ms - minMs;
    let neighborBound = false;
    if (ceilMs < floorMs) {
      ceilMs = floorMs;
      neighborBound = true;
    }
    const raw = seg.start_ms + delta;
    start = Math.max(floorMs, Math.min(raw, ceilMs));
    if (start !== raw) {
      clamp =
        raw < floorMs
          ? floorMs > timelineStart
            ? "neighbor"
            : "start"
          : neighborBound
            ? "neighbor"
            : "min-duration";
    }
  } else {
    const neighborStart = Number.isFinite(input.nextStartMs)
      ? Math.floor(input.nextStartMs as number)
      : Number.POSITIVE_INFINITY;
    // Never later than the end of the media nor past the next cue's start.
    const ceilMs = Math.min(mediaEnd, neighborStart);
    // Never so early that the cue drops below the minimum readable length.
    let floorMs = seg.start_ms + minMs;
    let neighborBound = false;
    if (floorMs > ceilMs) {
      floorMs = ceilMs;
      neighborBound = true;
    }
    const raw = seg.end_ms + delta;
    end = Math.max(floorMs, Math.min(raw, ceilMs));
    if (end !== raw) {
      clamp =
        raw < floorMs
          ? neighborBound
            ? "neighbor"
            : "min-duration"
          : ceilMs === neighborStart && neighborStart < mediaEnd
            ? "neighbor"
            : "end";
    }
  }

  const changed = start !== seg.start_ms || end !== seg.end_ms;
  const appliedDeltaMs =
    input.edge === "in" ? start - seg.start_ms : end - seg.end_ms;
  return {
    segment: changed
      ? {
          ...seg,
          start_ms: start,
          end_ms: end,
          words: clampWordsToCueWindow(seg.words, start, end),
        }
      : { ...seg, words: seg.words.map((w) => ({ ...w })) },
    changed,
    appliedDeltaMs,
    clamp,
  };
}

// ============================================================================
// Global Subtitle Retime (sync-offset correction)
// ============================================================================

export interface ShiftAllResult {
  /** The retimed transcript (the original is never mutated). */
  transcript: Transcript;
  /** The offset actually applied in ms — may be smaller than requested when clamped. */
  appliedDeltaMs: number;
  /** True when a negative shift was clamped so no line starts before t=0. */
  clamped: boolean;
}

/**
 * Shifts every subtitle line — start, end, and word timings — by the same
 * offset, the classic fix for a globally drifted ASR pass (audio/video offset
 * the editor corrects once for the whole transcript). Uniformity preserves
 * durations, gaps, and order; no line is clamped individually, because that
 * would collapse gaps between lines. Instead, a negative shift larger than the
 * first line's start is reduced to exactly that start (flush against t=0), and
 * `clamped` reports what happened. Returns null for a non-finite offset or an
 * empty transcript.
 */
export function shiftAllTranscriptTimes(
  transcript: Transcript,
  deltaMs: number
): ShiftAllResult | null {
  if (!Number.isFinite(deltaMs)) return null;
  if (transcript.segments.length === 0) return null;
  if (deltaMs === 0) {
    return { transcript: { ...transcript }, appliedDeltaMs: 0, clamped: false };
  }
  let appliedDeltaMs = deltaMs;
  let clamped = false;
  if (deltaMs < 0) {
    let minStart = Infinity;
    for (const seg of transcript.segments) {
      if (seg.start_ms < minStart) minStart = seg.start_ms;
    }
    if (-deltaMs > minStart) {
      appliedDeltaMs = -minStart;
      clamped = true;
    }
  }
  const segments = transcript.segments.map((seg) => {
    const start = Math.max(0, seg.start_ms + appliedDeltaMs);
    const applied = start - seg.start_ms;
    const end = Math.max(start + 1, seg.end_ms + applied);
    return {
      ...seg,
      start_ms: start,
      end_ms: end,
      words: seg.words.map((w) => ({
        ...w,
        start_ms: Math.max(0, w.start_ms + applied),
        end_ms: Math.max(0, w.end_ms + applied),
      })),
    };
  });
  return { transcript: { ...transcript, segments }, appliedDeltaMs, clamped };
}

// ============================================================================
// Consecutive Duplicate Subtitle Cleanup
// ============================================================================

export interface DedupeSegmentsResult {
  /** The cleaned segment list (original array never mutated). */
  segments: TranscriptSegment[];
  /** Ids of the duplicate lines that were removed, in timeline order. */
  removedIds: string[];
}

/**
 * Normalizes a subtitle line for duplicate comparison: trimmed, case-folded,
 * and with runs of whitespace collapsed, so "Hello  world." and "hello world"
 * style near-duplicates from ASR stutter are compared fairly.
 */
export function normalizeSubtitleText(text: string): string {
  return text.trim().toLowerCase().replace(/\s+/g, " ");
}

/**
 * Removes subtitle lines whose normalized text repeats the previous kept line
 * (ASR stutter such as back-to-back "yeah. yeah." takes). The first occurrence
 * of a repeated line is always kept; only later consecutive duplicates go.
 * Empty/whitespace-only lines are never removed, never match each other, and
 * break the duplicate chain, so manual placeholder rows survive cleanup and a
 * blank gap between two repeats keeps both. Identical lines that are NOT
 * adjacent are left alone — they may be intentional refrains.
 */
export function dedupeTranscriptSegments(
  segments: TranscriptSegment[]
): DedupeSegmentsResult {
  const kept: TranscriptSegment[] = [];
  const removedIds: string[] = [];
  let lastKeptNorm: string | null = null;
  for (const seg of segments) {
    const norm = normalizeSubtitleText(seg.text);
    if (norm.length > 0 && lastKeptNorm !== null && norm === lastKeptNorm) {
      removedIds.push(seg.id);
      continue;
    }
    kept.push(seg);
    // Any kept line resets the baseline; blank lines clear it so a blank gap
    // between two repeats keeps both lines instead of silently merging them.
    lastKeptNorm = norm.length > 0 ? norm : null;
  }
  return { segments: kept, removedIds };
}

/**
 * Counts how many consecutive duplicate lines `dedupeTranscriptSegments`
 * would remove — powers the inspector's "Dups (n)" toolbar badge.
 */
export function countConsecutiveDuplicateLines(
  segments: TranscriptSegment[]
): number {
  return dedupeTranscriptSegments(segments).removedIds.length;
}

// ============================================================================
// One-Click Cleanup: Merge Lines Split Mid-Sentence
// ============================================================================

/**
 * Largest gap (ms) between two cues that still counts as "the same breath":
 * ASR window seams land within a few hundred milliseconds of each other, while
 * a real pause between sentences is usually longer. Merges never bridge a gap
 * wider than this.
 */
export const SPLIT_MERGE_MAX_GAP_MS = 250;

/** One merge the planner wants to perform: `nextId` folds into `keptId`. */
export interface SplitLineMerge {
  /** Id of the surviving (earlier) cue, which grows to span the pair. */
  keptId: string;
  /** Id of the cue that disappears into `keptId`. */
  removedId: string;
}

export interface SplitLineMergePlan {
  /** Transcript with every planned merge applied, in timeline order. */
  segments: TranscriptSegment[];
  /** The merges, in timeline order. */
  merges: SplitLineMerge[];
  /** Ids removed by the merges (each one folded into a kept cue). */
  removedIds: string[];
}

/**
 * True when a line reads as a finished sentence: it ends with `.`, `!`, `?`,
 * or `…`, optionally followed by closing quotes or brackets (`word."`,
 * `word!)`). A line ending with a comma, colon, or nothing at all is a
 * continuation, so it never blocks a merge.
 */
function endsWithSentencePunctuation(text: string): boolean {
  let trimmed = text.trim();
  while (trimmed.length > 0 && /["'”’)\]]$/.test(trimmed)) {
    trimmed = trimmed.slice(0, -1);
  }
  return /[.!?…]$/u.test(trimmed);
}

/** Speaker compatibility for a merge: both unset, or the same name (case-insensitive). */
function speakersCompatible(a: string | null, b: string | null): boolean {
  const na = (a ?? "").trim().toLowerCase();
  const nb = (b ?? "").trim().toLowerCase();
  return na === nb;
}

/**
 * Plans the one-click "merge split lines" cleanup: adjacent cue pairs that are
 * really one sentence the ASR pass cut in half get folded back together, the
 * way a person would read them. A pair merges when ALL of these hold:
 *
 *  - both lines carry non-blank text (blank placeholder rows break the chain
 *    and are never absorbed),
 *  - the gap from the earlier cue's end to the next cue's start is at most
 *    `SPLIT_MERGE_MAX_GAP_MS` (negative/overlapping gaps count as adjacent),
 *  - the pair runs forwards in time (the later list line does not start before
 *    the earlier one): Alt+↑/↓ reordering can leave list-adjacent lines
 *    time-reversed, and their gap reads as negative — merging such a pair
 *    would fold the transcript into an inverted cue with the two texts glued
 *    in playback-wrong order,
 *  - the speakers match (both unset, or the same name case-insensitively), and
 *  - the earlier line does not already end a sentence with `.`, `!`, `?`, or
 *    `…` — a completed sentence is a boundary, not a split.
 *
 * Merges are greedy and chain left to right: `A + B + C` in one breath becomes
 * one cue via the existing `mergeTranscriptSegments` rules (the surviving cue
 * keeps its id, speaker, and llm-draft policy; text, raw ASR, and word
 * timings are joined). The source array is never mutated and untouched lines
 * keep object identity.
 */
export function planSplitLineMerges(
  segments: TranscriptSegment[]
): SplitLineMergePlan {
  const out: TranscriptSegment[] = [];
  const merges: SplitLineMerge[] = [];
  for (const seg of segments) {
    const prev = out[out.length - 1];
    const curText = seg.text.trim();
    const prevText = prev?.text.trim() ?? "";
    const gapOk =
      prev !== undefined && seg.start_ms - prev.end_ms <= SPLIT_MERGE_MAX_GAP_MS;
    const canMerge =
      prev !== undefined &&
      curText.length > 0 &&
      prevText.length > 0 &&
      gapOk &&
      // The merge keeps prev's start, takes seg's end, and joins
      // prev.text + seg.text — so the pair must run forwards in time. A
      // time-reversed list neighbour (possible after an Alt+↑/↓ move) would
      // otherwise fold into an inverted cue with the texts in the wrong order.
      seg.start_ms >= prev.start_ms &&
      speakersCompatible(prev.speaker, seg.speaker) &&
      !endsWithSentencePunctuation(prev.text);
    if (canMerge && prev !== undefined) {
      out[out.length - 1] = mergeTranscriptSegments(prev, seg);
      merges.push({ keptId: prev.id, removedId: seg.id });
    } else {
      out.push(seg);
    }
  }
  return {
    segments: out,
    merges,
    removedIds: merges.map((m) => m.removedId),
  };
}

/**
 * Counts the merges `planSplitLineMerges` would perform — powers the
 * inspector's "Splits (n)" toolbar badge.
 */
export function countSplitLineMerges(
  segments: TranscriptSegment[]
): number {
  return planSplitLineMerges(segments).merges.length;
}

// ============================================================================
// One-Click Case Cleanup: Capitalize Subtitle Lines
// ============================================================================

/**
 * A character that can *open* a word: any Unicode letter. Everything else the
 * scan skips over (quotes, dashes, brackets, whitespace, emoji, symbols)
 * cannot start a word, so the first letter it meets is the line's true first
 * letter — the same target the Rust subtitle fixer capitalizes
 * (`first.to_uppercase()` in `tinycut-ai-audio`).
 */
const WORD_START_LETTER_RE = /\p{L}/u;

/**
 * Capitalizes the first letter of a subtitle line, leaving everything else
 * untouched. Leading quotes, dashes, and bracketed cues (`"hello…`,
 * `— hello…`, `[music]`) get their first real letter capitalized too, while
 * lines that already start with a capital letter, that open with a digit or
 * number unit (`1080p footage`, `5k clip`), or that carry no letter at all
 * (emoji-only, `...`) are returned unchanged. A line whose first real letter
 * is a non-ASCII letter (`éclair`, `über`, `đi`) has *that* letter
 * capitalized — the same `to_uppercase` the Rust fixer applies — instead of
 * hunting for the first ASCII letter and capitalizing it mid-word (`"éclair"`
 * used to become `"éClair"`); caseless scripts (CJK) uppercase to themselves
 * and come back byte-identical. camelCase brand spellings (`iPhone`, `eBay`)
 * are recognized and preserved. Mid-line proper nouns and acronyms are never
 * touched — only the very first letter is adjusted, so the pass is always
 * safe on hand-edited text.
 */
export function capitalizeLineText(text: string): string {
  // Code-point-wise scan: a line can open with an astral letter (Deseret 𐐀,
  // mathematical 𝐚 — `\p{L}` covers them) or an emoji, and `text[i]` would
  // split a surrogate pair in half and hand the halves to the case checks.
  const chars = Array.from(text);
  for (let i = 0; i < chars.length; i += 1) {
    const ch = chars[i] as string;
    if (ch >= "a" && ch <= "z") {
      // camelCase acronym spelling (iPhone, eBay): the second letter
      // being uppercase marks a brand name — leave the line alone.
      const next = chars[i + 1];
      if (next !== undefined && next >= "A" && next <= "Z") return text;
      return (
        chars.slice(0, i).join("") +
        ch.toUpperCase() +
        chars.slice(i + 1).join("")
      );
    }
    if ((ch >= "A" && ch <= "Z") || (ch >= "0" && ch <= "9")) {
      return text; // already capitalized, or number/measure first (1080p, 5k)
    }
    if (WORD_START_LETTER_RE.test(ch)) {
      // The line's first real letter is a non-ASCII letter: capitalize it at
      // its true position, exactly like the Rust fixer's `first.to_uppercase()`
      // (`"éclair"` → `"Éclair"`, `"đi"` → `"Đi"`). Caseless letters (CJK)
      // uppercase to themselves, so those lines come back byte-identical.
      return (
        chars.slice(0, i).join("") +
        ch.toUpperCase() +
        chars.slice(i + 1).join("")
      );
    }
    // Quotes, dashes, brackets, whitespace, emoji, symbols: not a word start,
    // keep scanning for the first real letter.
  }
  return text; // no letter at all
}

export interface CapitalizeSegmentsResult {
  segments: TranscriptSegment[];
  /** Ids of the lines whose text actually changed, in timeline order. */
  changedIds: string[];
}

/**
 * Returns a transcript with every subtitle line's first letter capitalized,
 * reporting which lines changed. Untouched lines keep object identity so
 * downstream memos (and open textareas) don't churn. The source array is
 * never mutated.
 */
export function capitalizeTranscriptSegments(
  segments: TranscriptSegment[]
): CapitalizeSegmentsResult {
  const out: TranscriptSegment[] = [];
  const changedIds: string[] = [];
  for (const seg of segments) {
    const next = capitalizeLineText(seg.text);
    if (next !== seg.text) {
      changedIds.push(seg.id);
      out.push({ ...seg, text: next });
    } else {
      out.push(seg);
    }
  }
  return { segments: out, changedIds };
}

/**
 * Counts how many lines `capitalizeTranscriptSegments` would change — powers
 * the inspector's "Capitalize (n)" toolbar badge.
 */
export function countCapitalizableLines(
  segments: TranscriptSegment[]
): number {
  return capitalizeTranscriptSegments(segments).changedIds.length;
}

// ============================================================================
// Subtitle Readability: Characters-Per-Second (CPS) Assessment
// ============================================================================

/**
 * Recommended maximum reading speed for subtitle lines, in characters per
 * second — the widely used ~17 cps guideline (Netflix timapped-text style).
 * Lines above it are flagged in the inspector so creators can retime or
 * reword before exporting.
 */
export const RECOMMENDED_MAX_CPS = 17;

/**
 * Reading speed of one subtitle line in characters per second. Whitespace is
 * collapsed (a run counts as one character) and the text trimmed, matching
 * how viewers actually read the line. Returns 0 for empty/whitespace text or
 * degenerate timing (`end_ms <= start_ms`) so the badge never shows on blank
 * placeholder rows or malformed cues.
 */
export function computeSubtitleCps(
  text: string,
  startMs: number,
  endMs: number
): number {
  const readable = text.trim().replace(/\s+/g, " ");
  const durationSec = (endMs - startMs) / 1000;
  if (readable.length === 0 || durationSec <= 0) return 0;
  return readable.length / durationSec;
}

/**
 * Resolves the inspector's "too fast to read" badge for one subtitle line:
 * true when its CPS strictly exceeds `thresholdCps` (default the recommended
 * 17 cps) and the line actually has readable text on a valid time window.
 */
export function resolveCpsTooFast(
  text: string,
  startMs: number,
  endMs: number,
  thresholdCps: number = RECOMMENDED_MAX_CPS
): boolean {
  return computeSubtitleCps(text, startMs, endMs) > thresholdCps;
}

// ============================================================================
// Subtitle Overlap Detection + One-Click Timing Resolution
// ============================================================================

export interface OverlappingSubtitlePair {
  /** Cue whose end spills into the next one (the cue that gets trimmed). */
  earlierId: string;
  /** Cue whose start the earlier cue spills over. */
  laterId: string;
}

export interface ResolveOverlapsResult {
  /** All segments, chronological scan order preserved, overlaps trimmed. */
  segments: TranscriptSegment[];
  /** Ids of segments whose `end_ms` changed, in input order. */
  trimmedIds: string[];
  /** How many overlapping cue pairs were detected (badge count). */
  overlapCount: number;
  /**
   * How many detected pairs share the same start time and therefore cannot be
   * separated by trimming — collapsing one cue onto the other would create a
   * zero-length flash cue, so both are left untouched for a manual retime.
   * `overlapCount - unresolvedCount` pairs were auto-trimmed.
   */
  unresolvedCount: number;
}

/**
 * Chronologically sorts cues by `(start_ms, end_ms)` and lists every adjacent
 * pair where the earlier cue's window `[start_ms, end_ms)` spills past the
 * later cue's start — the classic ASR/manual-edit overlap that makes players
 * double-render or drop lines. Ids are reported for the spill-over cue so the
 * UI can point at exactly which lines collide.
 */
export function findOverlappingSubtitlePairs(
  segments: TranscriptSegment[]
): OverlappingSubtitlePair[] {
  const ordered = [...segments].sort(
    (a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms
  );
  const pairs: OverlappingSubtitlePair[] = [];
  for (let i = 0; i + 1 < ordered.length; i++) {
    const cur = ordered[i];
    const next = ordered[i + 1];
    if (next && next.start_ms < cur.end_ms) {
      pairs.push({ earlierId: cur.id, laterId: next.id });
    }
  }
  return pairs;
}

/**
 * Counts how many subtitle cues overlap in time — powers the inspector's
 * "Overlaps (n)" toolbar badge. See `findOverlappingSubtitlePairs`.
 */
export function countOverlappingSubtitles(
  segments: TranscriptSegment[]
): number {
  return findOverlappingSubtitlePairs(segments).length;
}

/**
 * Resolves overlapping subtitle timings in one undoable step: every earlier
 * cue that spills into a later cue gets its `end_ms` trimmed flush to the
 * later cue's start, so the transcript becomes non-overlapping wherever
 * trimming can fix it and every player/renderer agrees on what is on screen.
 * A trim always leaves the earlier cue strictly longer than t=0 — a pair whose
 * two cues share the same start time can only be separated by collapsing one
 * cue to zero length (an invisible flash cue that exporters pad to 1 ms and
 * the too-short cleanup can never rescue), so such pairs are left untouched
 * and counted in `unresolvedCount` for a manual retime. Later cues, text, and
 * ids are never touched, the input array is not mutated, and segments come
 * back in their original input order.
 */
export function resolveOverlappingSubtitles(
  segments: TranscriptSegment[]
): ResolveOverlapsResult {
  const ordered = [...segments].sort(
    (a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms
  );
  const trimmedEnds = new Map<string, number>();
  let overlapCount = 0;
  let unresolvedCount = 0;
  for (let i = 0; i + 1 < ordered.length; i++) {
    const cur = ordered[i];
    const next = ordered[i + 1];
    if (!cur || !next || next.start_ms >= cur.end_ms) continue;
    overlapCount++;
    // Identical starts: trimming flush would zero the earlier cue's length,
    // so leave both cues alone and report the pair as unresolved.
    if (next.start_ms <= cur.start_ms) {
      unresolvedCount++;
      continue;
    }
    // Trim flush to the next cue's start so no overlap can survive.
    const currentEnd = trimmedEnds.get(cur.id) ?? cur.end_ms;
    trimmedEnds.set(cur.id, Math.min(currentEnd, next.start_ms));
  }
  const result: TranscriptSegment[] = [];
  const trimmedIds: string[] = [];
  for (const seg of segments) {
    const newEnd = trimmedEnds.get(seg.id);
    if (newEnd !== undefined && newEnd !== seg.end_ms) {
      trimmedIds.push(seg.id);
      result.push({ ...seg, end_ms: newEnd });
    } else {
      result.push(seg);
    }
  }
  return { segments: result, trimmedIds, overlapCount, unresolvedCount };
}

// ============================================================================
// Reading Speed: Too-Fast Detection + One-Click Duration Extension
// ============================================================================

export interface ResolveTooFastDurationsResult {
  /** All segments, original input order preserved, too-fast cues extended. */
  segments: TranscriptSegment[];
  /** Ids of segments whose `end_ms` changed, in input order. */
  extendedIds: string[];
  /** How many cues read above `thresholdCps` before the fix (badge count). */
  tooFastCount: number;
}

/**
 * Counts subtitle cues whose reading speed exceeds `thresholdCps` (default the
 * recommended 17 cps) — powers the inspector's "Fast" toolbar badge. Degenerate
 * timing or blank text never counts.
 */
export function countTooFastSubtitles(
  segments: TranscriptSegment[],
  thresholdCps: number = RECOMMENDED_MAX_CPS
): number {
  return segments.reduce(
    (acc, seg) =>
      acc + (resolveCpsTooFast(seg.text, seg.start_ms, seg.end_ms, thresholdCps) ? 1 : 0),
    0
  );
}

/**
 * Extends too-fast subtitle cues in one undoable step: each cue reading above
 * `thresholdCps` gets its `end_ms` stretched to the shortest duration that
 * reads comfortably, capped at the next cue's start so no new overlap can
 * appear. Cues with no breathing room (the next cue already starts at or
 * before the cue's current end) are left untouched, and a cue is never
 * shortened.
 * Starts, text, ids, and the input array are never mutated; segments come
 * back in their original input order.
 */
export function resolveTooFastSubtitleDurations(
  segments: TranscriptSegment[],
  thresholdCps: number = RECOMMENDED_MAX_CPS
): ResolveTooFastDurationsResult {
  const ordered = [...segments].sort(
    (a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms
  );
  const newEnds = new Map<string, number>();
  let tooFastCount = 0;
  for (let i = 0; i < ordered.length; i++) {
    const cur = ordered[i];
    if (!cur) continue;
    if (!resolveCpsTooFast(cur.text, cur.start_ms, cur.end_ms, thresholdCps)) continue;
    tooFastCount++;
    const readable = cur.text.trim().replace(/\s+/g, " ").length;
    const safeDurationMs = Math.ceil((readable / thresholdCps) * 1000);
    let candidateEnd = cur.start_ms + safeDurationMs;
    // Never spill into the next cue's start, so extensions can't create overlaps.
    const nextStart = ordered[i + 1]?.start_ms;
    if (nextStart !== undefined) candidateEnd = Math.min(candidateEnd, nextStart);
    const currentEnd = newEnds.get(cur.id) ?? cur.end_ms;
    // No room to grow (the next cue already starts at/before this cue's end)
    // — leave the cue for a manual reword/retime. When the safe duration
    // exceeds the gap, extending flush to the next start is still a strict
    // improvement (shorter flash) and re-running this fix is then a no-op.
    if (candidateEnd <= currentEnd) continue;
    newEnds.set(cur.id, candidateEnd);
  }
  const result: TranscriptSegment[] = [];
  const extendedIds: string[] = [];
  for (const seg of segments) {
    const newEnd = newEnds.get(seg.id);
    if (newEnd !== undefined && newEnd !== seg.end_ms) {
      extendedIds.push(seg.id);
      result.push({ ...seg, end_ms: newEnd });
    } else {
      result.push(seg);
    }
  }
  return { segments: result, extendedIds, tooFastCount };
}

// ============================================================================
// Minimum On-Screen Duration: Flash-Cue Detection + One-Click Extension
// ============================================================================

/**
 * Recommended minimum on-screen duration for a subtitle cue, in milliseconds.
 * A cue shorter than half a second flashes past faster than a viewer can
 * fixate on it — even when its reading speed is comfortably under
 * `RECOMMENDED_MAX_CPS` (a 4-character "Yeah." over 300 ms reads at ~13 cps
 * yet still vanishes). This is the duration sibling of the cps guideline, so
 * the inspector can flag flash-short cues and one click can hold every line on
 * screen long enough to read.
 */
export const RECOMMENDED_MIN_CUE_DURATION_MS = 500;

export interface ResolveTooShortDurationsResult {
  /** All segments, original input order preserved, flash-short cues extended. */
  segments: TranscriptSegment[];
  /** Ids of segments whose `end_ms` changed, in input order. */
  extendedIds: string[];
  /** How many cues were shorter than `minDurationMs` before the fix (badge count). */
  tooShortCount: number;
}

/**
 * True when a cue with readable text stays on screen for less than
 * `minDurationMs`. Blank/whitespace-only placeholder rows are never flagged —
 * there is nothing to read yet. The requested floor is raised to
 * `MIN_SUBTITLE_TRIM_DURATION_MS` so a manual `[` / `]` trim can never disagree
 * with the QC rule about how short a cue may get.
 */
export function isCueTooShort(
  text: string,
  startMs: number,
  endMs: number,
  minDurationMs: number = RECOMMENDED_MIN_CUE_DURATION_MS
): boolean {
  const readable = text.trim().replace(/\s+/g, " ").length;
  if (readable === 0) return false;
  return endMs - startMs < resolveMinCueFloor(minDurationMs);
}

/** Clamps a requested minimum cue duration to the hard cue-length floor. */
function resolveMinCueFloor(minDurationMs: number): number {
  return Math.max(MIN_SUBTITLE_TRIM_DURATION_MS, Math.floor(minDurationMs));
}

/**
 * Counts subtitle cues that flash by in under `minDurationMs` — powers the
 * inspector's "Short" toolbar badge. See `isCueTooShort`.
 */
export function countTooShortSubtitles(
  segments: TranscriptSegment[],
  minDurationMs: number = RECOMMENDED_MIN_CUE_DURATION_MS
): number {
  return segments.reduce(
    (acc, seg) =>
      acc +
      (isCueTooShort(seg.text, seg.start_ms, seg.end_ms, minDurationMs) ? 1 : 0),
    0
  );
}

/**
 * Holds flash-short subtitle cues on screen in one undoable step: every cue
 * shorter than `minDurationMs` gets its `end_ms` stretched to the full minimum
 * window, capped at the next cue's start so no new overlap can appear. Cues
 * with no breathing room (the next cue already starts at or before the minimum
 * window) are left untouched for a manual retime, and a cue is never shortened.
 *
 * Starts, text, ids, and the input array are never mutated; segments come back
 * in their original input order.
 */
export function resolveTooShortSubtitleDurations(
  segments: TranscriptSegment[],
  minDurationMs: number = RECOMMENDED_MIN_CUE_DURATION_MS
): ResolveTooShortDurationsResult {
  const ordered = [...segments].sort(
    (a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms
  );
  const floor = resolveMinCueFloor(minDurationMs);
  const newEnds = new Map<string, number>();
  let tooShortCount = 0;
  for (let i = 0; i < ordered.length; i++) {
    const cur = ordered[i];
    if (!cur) continue;
    if (!isCueTooShort(cur.text, cur.start_ms, cur.end_ms, floor)) continue;
    tooShortCount++;
    const targetEnd = cur.start_ms + floor;
    const nextStart = ordered[i + 1]?.start_ms;
    // Never spill into the next cue's start, so extensions can't create overlaps.
    const candidateEnd =
      nextStart !== undefined ? Math.min(targetEnd, nextStart) : targetEnd;
    const currentEnd = newEnds.get(cur.id) ?? cur.end_ms;
    // No room to grow (the next cue already starts inside the minimum window)
    // — leave the cue for a manual retime instead of stacking overlaps.
    if (candidateEnd <= currentEnd) continue;
    newEnds.set(cur.id, candidateEnd);
  }
  const result: TranscriptSegment[] = [];
  const extendedIds: string[] = [];
  for (const seg of segments) {
    const newEnd = newEnds.get(seg.id);
    if (newEnd !== undefined && newEnd !== seg.end_ms) {
      extendedIds.push(seg.id);
      result.push({ ...seg, end_ms: newEnd });
    } else {
      result.push(seg);
    }
  }
  return { segments: result, extendedIds, tooShortCount };
}

// ============================================================================
// New-Cue Sizing: Reading-Speed-Aware Default Duration for Inserted Cues
// ============================================================================

/**
 * Picks the default duration (ms) for a brand-new inserted subtitle cue based
 * on what the user is about to type (`plannedText`): long enough to read at
 * the recommended ~17 cps (with a small trailing hold), never shorter than the
 * minimum cue duration, and capped so typing more than a few words doesn't
 * reserve a huge gap the user then has to retime away.
 *
 * Empty/blank plans fall back to `defaultDurationMs` (the classic 2 s gap).
 */
export function computePlannedCueDurationMs(
  plannedText: string,
  defaultDurationMs: number = DEFAULT_INSERT_CUE_DURATION_MS
): number {
  const readable = plannedText.trim().replace(/\s+/g, " ").length;
  if (readable === 0) return Math.max(MIN_SUBTITLE_TRIM_DURATION_MS, Math.floor(defaultDurationMs));
  // ~350 ms trailing hold so the line doesn't flash off the instant speech ends.
  const readingMs = Math.ceil((readable / RECOMMENDED_MAX_CPS) * 1000) + 350;
  const clamped = Math.min(Math.max(readingMs, MIN_SUBTITLE_TRIM_DURATION_MS), 6_000);
  return Math.round(clamped);
}

/**
 * Resizes one existing cue to match what its text reads at — the inverse of
 * `computePlannedCueDurationMs`, so a re-typed line is offered the same
 * reading-speed duration the insert flow would have given it.
 *
 * The cue is never shortened (that could cut speech mid-word); instead it is
 * stretched, capped at `maxEndMs` (typically the next cue's start) so no new
 * overlap appears. Returns `null` when there is nothing to do — no change,
 * blank text, or no room to grow — so callers can skip the undo step.
 */
export function resizeSegmentToReadingSpeed(
  segment: TranscriptSegment,
  maxEndMs: number
): { segment: TranscriptSegment; newEndMs: number } | null {
  const readable = segment.text.trim().replace(/\s+/g, " ").length;
  if (readable === 0) return null;
  const targetEnd =
    segment.start_ms +
    Math.min(
      Math.max(
        Math.ceil((readable / RECOMMENDED_MAX_CPS) * 1000) + 350,
        MIN_SUBTITLE_TRIM_DURATION_MS
      ),
      6_000
    );
  const capped = Math.min(targetEnd, maxEndMs);
  if (capped <= segment.end_ms) return null;
  return { segment: { ...segment, end_ms: capped }, newEndMs: capped };
}

// ============================================================================
// Long Lines: Over-Length Detection + One-Click Word Re-Wrap
// ============================================================================

/**
 * Recommended maximum characters per subtitle line — the widely used ~42
 * characters-per-line broadcast caption guideline. Lines above it wrap badly
 * (or run off-screen) in players, so the inspector flags them for a one-click
 * word-boundary re-wrap.
 */
export const RECOMMENDED_MAX_LINE_CHARS = 42;

export interface ResolveLongLinesResult {
  /** All segments, original input order preserved, long lines re-wrapped. */
  segments: TranscriptSegment[];
  /** Ids of segments whose `text` changed, in input order. */
  rewrappedIds: string[];
  /** How many cues had over-long wrappable lines before the fix (badge count). */
  longCount: number;
}

/**
 * True when a cue has a physical line longer than `maxChars` that contains at
 * least one whitespace — meaning it can actually be re-wrapped at a word
 * boundary. An over-long line with no space (a URL or long identifier) is
 * left alone, so the badge never promises a fix that can't happen.
 */
export function resolveLineTooLong(
  text: string,
  maxChars: number = RECOMMENDED_MAX_LINE_CHARS
): boolean {
  return text.split("\n").some((line) => {
    const trimmed = line.trim();
    return trimmed.length > maxChars && trimmed.includes(" ");
  });
}

/**
 * Word-wraps one subtitle line to `maxChars` characters: words are packed
 * greedily up to the limit and joined with a single "\n" between wrapped
 * chunks. Lines already within the limit are returned trimmed but unchanged,
 * and a single over-long word (no space to break at) is returned as-is.
 */
export function wrapSubtitleLine(
  line: string,
  maxChars: number = RECOMMENDED_MAX_LINE_CHARS
): string {
  const trimmed = line.trim();
  if (trimmed.length <= maxChars) return trimmed;
  const words = trimmed.split(/\s+/);
  if (words.length < 2) return trimmed;
  const outLines: string[] = [];
  let current = words[0] ?? "";
  for (let i = 1; i < words.length; i++) {
    const w = words[i];
    if (!w) continue;
    if (current.length + 1 + w.length <= maxChars) {
      current = `${current} ${w}`;
    } else {
      outLines.push(current);
      current = w;
    }
  }
  outLines.push(current);
  return outLines.join("\n");
}

/**
 * Counts subtitle cues with an over-long wrappable line — powers the
 * inspector's "Long" toolbar badge. See `resolveLineTooLong`.
 */
export function countLongSubtitleLines(
  segments: TranscriptSegment[],
  maxChars: number = RECOMMENDED_MAX_LINE_CHARS
): number {
  return segments.reduce(
    (acc, seg) => acc + (resolveLineTooLong(seg.text, maxChars) ? 1 : 0),
    0
  );
}

/**
 * Re-wraps over-long subtitle lines in one undoable step: every physical line
 * longer than `maxChars` that has a space to break at is packed greedily into
 * multiple lines at word boundaries. Timings, ids, and every other cue are
 * never touched, the input array is not mutated, and segments come back in
 * their original input order.
 */
export function resolveLongSubtitleLines(
  segments: TranscriptSegment[],
  maxChars: number = RECOMMENDED_MAX_LINE_CHARS
): ResolveLongLinesResult {
  const result: TranscriptSegment[] = [];
  const rewrappedIds: string[] = [];
  let longCount = 0;
  for (const seg of segments) {
    if (!resolveLineTooLong(seg.text, maxChars)) {
      result.push(seg);
      continue;
    }
    longCount++;
    const newText = seg.text
      .split("\n")
      .map((line) => wrapSubtitleLine(line, maxChars))
      .join("\n");
    if (newText === seg.text) {
      // Nothing breakable changed the text — don't inflate the badge or churn.
      longCount--;
      result.push(seg);
      continue;
    }
    rewrappedIds.push(seg.id);
    result.push({ ...seg, text: newText });
  }
  return { segments: result, rewrappedIds, longCount };
}

// ============================================================================
// Readability Splitting: long cues become consecutive readable captions
// ============================================================================

/**
 * Recommended maximum number of physical lines per subtitle cue for the
 * readability pass behind every caption-format export. Mirrors Rust
 * `RECOMMENDED_MAX_CUE_LINES` in `tinycut-export-engine`.
 */
export const RECOMMENDED_MAX_CUE_LINES = 2;

/** One caption cue as emitted by the readability pass. */
export interface ReadableCue {
  start_ms: number;
  end_ms: number;
  /** Never more than `maxLinesPerCue` lines once the source cue split. */
  lines: string[];
  /** Index of the transcript segment the cue was cut from. */
  sourceIdx: number;
}

const cpLen = (s: string): number => [...s].length;

/**
 * Character class mirroring Rust's `char::is_whitespace` (the Unicode
 * White_Space property) exactly, which is what the exporter's
 * `split_whitespace` and `str::trim` run on. JS' `\s`/`trim` differ in **both**
 * directions: `\s` misses U+0085 (NEL) that Rust splits on, and `\s`
 * additionally treats U+FEFF as whitespace that Rust keeps inside a token.
 * Without this exact class the web preview's caption exports diverge from the
 * SRT/VTT/ASS files the Rust exporter writes for any transcript carrying those
 * code points — different token counts change the wrap, the split decision,
 * and every part timing downstream.
 */
const RUST_WS_CLASS =
  "\\u0009-\\u000d\\u0020\\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000";

/** `str::trim` parity: trims exactly the Rust `White_Space` set from both ends. */
function rustTrim(text: string): string {
  return text
    .replace(new RegExp(`^[${RUST_WS_CLASS}]+`), "")
    .replace(new RegExp(`[${RUST_WS_CLASS}]+$`), "");
}

/** `split_whitespace` parity: splits on runs of the Rust `White_Space` set. */
function rustSplitWords(text: string): string[] {
  return text
    .split(new RegExp(`[${RUST_WS_CLASS}]+`, "g"))
    .filter((t) => t.length > 0);
}

/** Greedy word-wrap of one cue's tokens; mirrors Rust `greedy_wrap_lines`. */
function wrapTokensWithRanges(
  tokens: string[],
  maxChars: number
): Array<{ text: string; tokenStart: number; tokenEnd: number }> {
  const lines: Array<{ text: string; tokenStart: number; tokenEnd: number }> = [];
  let current: string[] = [];
  let currentLen = 0;
  let currentStart = 0;
  tokens.forEach((token, idx) => {
    const tlen = cpLen(token);
    if (current.length === 0) {
      current = [token];
      currentLen = tlen;
      currentStart = idx;
    } else if (currentLen + 1 + tlen <= maxChars) {
      current.push(token);
      currentLen += 1 + tlen;
    } else {
      lines.push({ text: current.join(" "), tokenStart: currentStart, tokenEnd: idx });
      current = [token];
      currentLen = tlen;
      currentStart = idx;
    }
  });
  if (current.length > 0) {
    lines.push({ text: current.join(" "), tokenStart: currentStart, tokenEnd: tokens.length });
  }
  return lines;
}

/**
 * Strictly increasing 0..durationMs boundaries split by character weight.
 * Callers must guarantee `durationMs >= weights.length` so every part can hold
 * at least 1 ms. Exported for the parity test suite; the proportional fallback
 * of `splitCuesForReadability` uses it.
 */
export function proportionalBoundaries(weights: number[], durationMs: number): number[] {
  const total = weights.reduce((a, b) => a + b, 0) || 1;
  const n = weights.length;
  const bounds = new Array<number>(n + 1).fill(0);
  let cum = 0;
  for (let i = 0; i < n; i += 1) {
    cum += weights[i];
    bounds[i + 1] = Math.floor((cum * durationMs) / total);
  }
  bounds[n] = durationMs;
  // Reserve at least 1 ms for every part after `i` before enforcing strict
  // increase (parity with Rust `proportional_boundaries`): a skewed weight
  // split would otherwise let the `bounds[i - 1] + 1` chain march the final
  // boundary past `durationMs`, so the last split cue overran the source
  // segment. The backward pass this replaces could never pull the chain back
  // down — it is always a no-op after the forward pass.
  for (let i = 1; i < n; i += 1) bounds[i] = Math.min(bounds[i], durationMs - (n - i));
  for (let i = 1; i <= n; i += 1) bounds[i] = Math.max(bounds[i], bounds[i - 1] + 1);
  bounds[n] = durationMs;
  return bounds;
}

/**
 * The readability pass behind every caption-format export (SRT, WebVTT, ASS),
 * mirroring Rust `split_cues_for_readability` in `tinycut-export-engine`:
 * cues that already fit the cap pass through **unchanged** — manual line
 * breaks are never reflowed — while a taller cue is re-wrapped at word
 * boundaries and split into consecutive cues of at most `maxLinesPerCue`
 * lines. Split parts get honest timings: the segment's ASR word timings when
 * they map one-to-one onto its words, proportional character-weight division
 * otherwise. A cue too short to give every part at least 1 ms stays whole.
 */
export function splitCuesForReadability(
  transcript: Transcript,
  maxCharsPerLine: number = RECOMMENDED_MAX_LINE_CHARS,
  maxLinesPerCue: number = RECOMMENDED_MAX_CUE_LINES
): ReadableCue[] {
  const maxChars = Math.max(1, Math.floor(maxCharsPerLine) || RECOMMENDED_MAX_LINE_CHARS);
  const maxLines = Math.max(1, Math.floor(maxLinesPerCue) || RECOMMENDED_MAX_CUE_LINES);
  const cues: ReadableCue[] = [];
  transcript.segments.forEach((seg, sourceIdx) => {
    const lines = seg.text
      .replace(/\r\n?/g, "\n")
      .split("\n")
      .map((l) => rustTrim(l))
      .filter((l) => l.length > 0);
    if (lines.length === 0) return;
    const startMs = Math.max(0, Math.floor(seg.start_ms));
    const endMs = Math.max(0, Math.floor(seg.end_ms));
    const tokens = rustSplitWords(lines.join(" "));
    if (tokens.length === 0) {
      cues.push({ start_ms: startMs, end_ms: endMs, lines, sourceIdx });
      return;
    }
    const wrapped = wrapTokensWithRanges(tokens, maxChars);
    if (wrapped.length <= maxLines) {
      // Fits the cap as it stands: never reflow a hand-broken caption.
      cues.push({ start_ms: startMs, end_ms: endMs, lines, sourceIdx });
      return;
    }
    const duration = endMs > startMs ? endMs - startMs : 0;
    // Pack wrapped lines into chunks of at most `maxLines` lines.
    const groups: number[][] = [];
    wrapped.forEach((_, lineIdx) => {
      const last = groups[groups.length - 1];
      if (last && last.length < maxLines) last.push(lineIdx);
      else groups.push([lineIdx]);
    });
    if (groups.length < 2 || duration < groups.length) {
      // Too few parts, or too short to hand every part 1 ms — keep it whole.
      cues.push({ start_ms: startMs, end_ms: endMs, lines, sourceIdx });
      return;
    }
    // Timing: ASR word timings when they map one-to-one, else proportional.
    const words = seg.words ?? [];
    let spans: Array<[number, number]> | null = null;
    if (words.length === tokens.length) {
      const candidate: Array<[number, number]> = [];
      let ok = true;
      let prevEnd = startMs;
      for (let gi = 0; gi < groups.length; gi += 1) {
        const group = groups[gi];
        const a = wrapped[group[0]].tokenStart;
        const b = wrapped[group[group.length - 1]].tokenEnd;
        for (let i = a; i < b; i += 1) {
          if (rustTrim(words[i]?.word ?? "") !== tokens[i]) {
            ok = false;
            break;
          }
        }
        if (!ok) break;
        // This part and every later one must still hold at least 1 ms inside
        // the cue (parity with Rust `part_spans_from_words`), so its start can
        // never reach `endMs - (parts left)`. The check used to be missing: a
        // word timing that overshoots the segment end clamped the previous
        // part's end onto `endMs`, and every later part became a 1 ms sliver
        // marching past it, overlapping the next cue. The honest tiling no
        // longer fits, so refuse it and fall back to proportional timing.
        const latestStart = endMs - (groups.length - gi);
        const s = Math.min(Math.max(words[a].start_ms, startMs), endMs);
        const start = Math.max(Math.min(s, endMs), prevEnd);
        if (start > latestStart) {
          ok = false;
          break;
        }
        const end = Math.max(Math.min(Math.max(words[b - 1].end_ms, startMs), endMs), start + 1);
        candidate.push([start, end]);
        prevEnd = end;
      }
      if (ok) spans = candidate;
    }
    if (spans === null) {
      const weights = groups.map((group) =>
        group.reduce((acc, i) => acc + cpLen(wrapped[i].text), 0)
      );
      const bounds = proportionalBoundaries(weights, duration);
      spans = groups.map((_, i) => [startMs + bounds[i], startMs + bounds[i + 1]]);
    }
    groups.forEach((group, i) => {
      cues.push({
        start_ms: spans![i][0],
        end_ms: spans![i][1],
        lines: group.map((li) => wrapped[li].text),
        sourceIdx,
      });
    });
  });
  // Stable chronological sort, like every other caption export.
  return cues
    .map((c, i) => ({ c, i }))
    .sort((a, b) => a.c.start_ms - b.c.start_ms || a.c.end_ms - b.c.end_ms || a.i - b.i)
    .map(({ c }) => c);
}

// ============================================================================
// Subtitle Search: Match Ranges + Next/Prev Match Navigation
// ============================================================================

export interface SearchMatchRange {
  start: number;
  end: number;
}

/** A case-folded search haystack paired with its index map back into the original string. */
export interface SearchFold {
  /** The lowercased haystack matches are found in. */
  hay: string;
  /** `origStart[i]` — first original code unit the hay code unit `i` was folded from. */
  origStart: number[];
  /** `origEnd[i]` — one past the last original code unit the hay code unit `i` was folded from. */
  origEnd: number[];
}

/**
 * Case-folds `text` for search while keeping the offsets honest.
 *
 * `String.prototype.toLowerCase` is **not length-preserving**: one UTF-16
 * code unit can fold into two — the Turkish dotted capital İ (`U+0130`)
 * folds into `i` + combining dot above (`U+0307`) — so every match offset
 * found inside a plain `text.toLowerCase()` haystack drifts by the number of
 * expansions before it. Offsets drifted that way, read back against the
 * original string, highlight the wrong characters and make "Replace all"
 * splice the wrong ranges: searching `the` in `İstanbul theater` used to
 * shred the word instead of replacing it.
 *
 * `foldForSearch` folds exactly like `toLowerCase` (simple, per-code-point,
 * context-free mapping — so the haystack is identical for every string
 * without a length-changing fold) but records, per hay code unit, the
 * original code-unit range it was folded from. A hay match `[s, e)` maps to
 * the original range `[origStart[s], origEnd[e - 1])`, which is always a
 * whole-code-unit range and always covers a length-changing character in
 * full — a match on the fold of `İ` highlights and replaces the `İ` itself.
 */
export function foldForSearch(text: string): SearchFold {
  let hay = "";
  const origStart: number[] = [];
  const origEnd: number[] = [];
  let unit = 0;
  for (const ch of text) {
    const step = ch.length;
    const lower = ch.toLowerCase();
    for (let i = 0; i < lower.length; i += 1) {
      hay += lower.charAt(i);
      origStart.push(unit);
      origEnd.push(unit + step);
    }
    unit += step;
  }
  return { hay, origStart, origEnd };
}

/**
 * Finds all case-insensitive, non-overlapping occurrences of `query` in
 * `text` as [start, end) character ranges (UTF-16 code units, matching how
 * `<mark>` highlighting slices the string). An empty/whitespace-only query
 * matches nothing so the editor never "highlights" every character. The scan
 * runs over the length-safe fold from [`foldForSearch`] and maps every match
 * back onto the original string, so a length-changing case fold (e.g. `İ`)
 * can never shift a range onto its neighbours.
 */
export function findSearchMatches(
  text: string,
  query: string
): SearchMatchRange[] {
  const q = query.trim().toLowerCase();
  if (!q || text.length === 0) return [];
  const { hay, origStart, origEnd } = foldForSearch(text);
  const ranges: SearchMatchRange[] = [];
  let from = 0;
  while (from <= hay.length - q.length) {
    const at = hay.indexOf(q, from);
    if (at === -1) break;
    const end = at + q.length;
    ranges.push({ start: origStart[at], end: origEnd[end - 1] });
    from = end; // non-overlapping scan
  }
  return ranges;
}

/**
 * Counts the non-overlapping, case-insensitive occurrences of `query` in
 * `text`. Mirrors `findSearchMatches` exactly, so the number shown on a
 * "Replace all" button always equals the `<mark>` highlights on screen.
 */
export function countSearchMatches(text: string, query: string): number {
  return findSearchMatches(text, query).length;
}

/**
 * Replaces every non-overlapping, case-insensitive occurrence of the
 * already-trimmed/lowercased query `q` in `text`, returning the new text and
 * the number of occurrences swapped. The scan runs over the length-safe fold
 * from [`foldForSearch`] while splicing the *original* text through its index
 * map, so a replacement that re-contains the query (`"a" → "ab"`) is never
 * re-replaced, UTF-16 offsets stay aligned with the `<mark>` highlighting,
 * and a length-changing case fold (`İ`) can neither highlight nor replace the
 * wrong characters.
 */
export function replaceSearchTermInText(
  text: string,
  q: string,
  replacement: string
): { text: string; count: number } {
  if (!q) return { text, count: 0 };
  const { hay, origStart, origEnd } = foldForSearch(text);
  let out = "";
  let from = 0;
  let count = 0;
  let cursor = 0; // code-unit cursor into the *original* string
  for (;;) {
    const at = hay.indexOf(q, from);
    if (at === -1) break;
    const end = at + q.length;
    const start = origStart[at];
    const stop = origEnd[end - 1];
    out += text.slice(cursor, start) + replacement;
    cursor = stop;
    from = end;
    count += 1;
  }
  out += text.slice(cursor);
  return { text: out, count };
}

export interface SubtitleSearchReplacement {
  /** The rewritten transcript (new object; untouched segments keep identity). */
  transcript: Transcript;
  /** Occurrences replaced in the visible `text` of the scoped lines. */
  replacements: number;
  /** Scoped lines whose text actually changed. */
  linesChanged: number;
}

/**
 * Plans a find & replace over subtitle lines: every case-insensitive
 * occurrence of `query` inside `text` is swapped for `replacement` (an empty
 * replacement deletes the term). The LLM draft is updated in lockstep when it
 * contains the term, so the inline diff view stays consistent, while
 * `raw_asr` and word-level timestamps are left untouched — they are the ASR
 * record, exactly like the glossary re-apply path.
 *
 * `segmentIds` scopes the pass to the rows the search box currently shows;
 * `null` means the whole transcript. Returns `null` when the query is empty
 * or nothing matched, so callers can skip pushing an empty undo step.
 */
export function planSubtitleSearchReplacement(
  transcript: Transcript,
  segmentIds: string[] | null,
  query: string,
  replacement: string
): SubtitleSearchReplacement | null {
  const q = query.trim().toLowerCase();
  if (!q) return null;
  const scope = segmentIds ? new Set(segmentIds) : null;
  let replacements = 0;
  let linesChanged = 0;
  let touched = false;
  const segments = transcript.segments.map((seg) => {
    if (scope && !scope.has(seg.id)) return seg;
    const inText = replaceSearchTermInText(seg.text, q, replacement);
    let llmDraft = seg.llm_draft;
    if (llmDraft !== null) {
      const inDraft = replaceSearchTermInText(llmDraft, q, replacement);
      if (inDraft.count > 0) llmDraft = inDraft.text;
    }
    if (inText.count === 0) return seg;
    touched = true;
    replacements += inText.count;
    linesChanged += 1;
    return { ...seg, text: inText.text, llm_draft: llmDraft };
  });
  if (!touched) return null;
  return {
    transcript: { ...transcript, segments },
    replacements,
    linesChanged,
  };
}

/**
 * The named undo step for a find & replace, e.g.
 * `Replace "uh" with ""` — the empty replacement reads as `(delete)` so the
 * history panel never shows a blank target.
 */
export function subtitleReplaceUndoLabel(
  query: string,
  replacement: string
): string {
  const q = query.trim();
  const r = replacement.trim();
  return `Replace "${q}" with ${r ? `"${r}"` : "(delete)"}`;
}

/**
 * The toast quoted after a "Replace all": how many occurrences went away, on
 * how many lines, and how to take it back.
 */
export function formatReplaceAllToast(
  query: string,
  plan: { replacements: number; linesChanged: number }
): string {
  const q = query.trim();
  const occ = `${plan.replacements} occurrence${plan.replacements === 1 ? "" : "s"}`;
  const lines = `${plan.linesChanged} line${plan.linesChanged === 1 ? "" : "s"}`;
  return `Replaced ${occ} of "${q}" across ${lines} — Ctrl/⌘+Z to undo`;
}

/**
 * Steps a match cursor over `total` matches with wrap-around, used by
 * Enter / Shift+Enter "next / previous search match" navigation.
 * Returns -1 when there are no matches at all.
 */
export function stepMatchCursor(
  cursor: number,
  total: number,
  direction: 1 | -1
): number {
  if (total <= 0) return -1;
  // Sentinel -1 means "no current match": forward lands on the first, backward on the last.
  if (cursor < 0) return direction === 1 ? 0 : total - 1;
  return (cursor + direction + total) % total;
}

/**
 * Resolves the [start, end] window for NLE-style segment preview playback
 * (Enter on the selected subtitle line). Returns null when no line is
 * selected or the id no longer exists in the transcript.
 */
export function resolveSegmentPreview(
  segments: Array<{ id: string; start_ms: number; end_ms: number }>,
  segmentId: string | null
): { startMs: number; endMs: number } | null {
  if (!segmentId) return null;
  const seg = segments.find((s) => s.id === segmentId);
  if (!seg) return null;
  return { startMs: seg.start_ms, endMs: seg.end_ms };
}

// ============================================================================
// 3-Way Word Diff (Raw ASR -> LLM Draft -> User Final) + Glossary Candidates
// ============================================================================

export type DiffOrigin =
  | "unchanged"
  | "deleted_asr"
  | "inserted_llm"
  | "inserted_user";

export interface DiffToken {
  text: string;
  origin: DiffOrigin;
  is_filler: boolean;
}

export interface GlossaryCandidate {
  spoken_variant: string;
  preferred_term: string;
}

/**
 * Multi-word spoken filler phrases the one-click cleanup removes verbatim.
 * Single-word fillers live in `FILLER_WORDS` instead so that punctuation glued
 * to them (`Um.` / `(uh)`) is recognised too. Kept in sync with the
 * deterministic Rust fixer in `crates/ai-audio`.
 */
const FILLER_PHRASES = ["kiểu như", "thì là"];

/**
 * Single-word spoken filler TinyCut strips — the `uh`/`um`/`er` set advertised
 * by the command palette plus the Vietnamese pack. Matching is
 * punctuation-tolerant (see `isFillerToken`), so bare entries are enough.
 */
const FILLER_WORDS = new Set(["ờ", "à", "ừm", "ừ", "uh", "um", "er"]);

/**
 * True when `tok` is a spoken filler word, ignoring punctuation wrapped around
 * it so `Um.`, `(uh)` and `ừm…` all count as fillers.
 */
export function isFillerToken(tok: string): boolean {
  const core = normalizeWord(tok);
  return core.length > 0 && FILLER_WORDS.has(core);
}

export function countFillersInText(text: string): number {
  const lower = text.toLowerCase();
  let count = 0;
  for (const phrase of FILLER_PHRASES) {
    // Same boundary the remover uses, so the "Fillers (n)" badge never counts a
    // phrase the one-click cleanup would leave on the line.
    const re = new RegExp(`${escapeRegExp(phrase)}(?=\\s|$)`, "gi");
    count += lower.match(re)?.length ?? 0;
  }
  for (const word of lower.split(/\s+/)) {
    if (isFillerToken(word)) {
      count += 1;
    }
  }
  return count;
}

function escapeRegExp(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** Sentence-ending marks a removed terminal filler may have been carrying. */
const SENTENCE_TAIL_RE = /[.!?…]+$/u;

/**
 * Removes every filler word and phrase from one subtitle line, collapsing the
 * whitespace the removals leave behind, handing a cue's sentence punctuation
 * back when the filler that carried it was last, and re-capitalizing the first
 * letter. Returns an empty string when nothing but fillers remained, which
 * callers treat as "leave the cue alone" so a line never vanishes from the
 * timeline. See `planFillerCleanup` for the transcript-wide pass.
 */
export function stripFillersText(text: string): string {
  let out = text;
  for (const phrase of FILLER_PHRASES) {
    // Collapse the phrase to a single space; the token pass below re-joins. The
    // lookahead keeps `"…kiểu như."` (punctuation, not a space, after it) out of
    // the way so a phrase glued to full stop is never half-removed.
    out = out.replace(new RegExp(`${escapeRegExp(phrase)}(?=\\s|$)`, "gi"), " ");
  }
  const rawTokens = out.split(/\s+/).filter((w) => w.length > 0);
  const kept = rawTokens.filter((w) => !isFillerToken(w));
  // A cue made only of fillers collapses to "" so callers keep the original cue.
  if (kept.length === 0) return "";
  // A cue ending in a filler ("We shipped it, um.") would lose the full stop
  // that rode along on the removed token, so hand it back to the line — and
  // drop the comma that then dangles in front of it.
  const lastToken = rawTokens[rawTokens.length - 1] ?? "";
  const tail = isFillerToken(lastToken)
    ? (lastToken.match(SENTENCE_TAIL_RE)?.[0] ?? "")
    : "";
  const body = kept.join(" ");
  const joined = (tail ? body.replace(/[,;:]+$/u, "") : body) + tail;
  if (!joined.trim()) return "";
  // Same capitalization rule the one-click "Capitalize" fix uses, so a cleaned
  // line never downgrades `iPhone` or skips a cue that opens with an em dash.
  return capitalizeLineText(joined);
}

export interface FillerCleanupChange {
  id: string;
  text: string;
}

export interface FillerCleanupPlan {
  /** Fillers the plan really removes (cues it leaves intact are not counted). */
  count: number;
  /** Cues whose text changes, in transcript order. */
  changes: FillerCleanupChange[];
}

/**
 * Plans the one-click "Clean fillers" pass: how many fillers it removes and
 * which cue texts change. A cue made only of fillers (`"Um."`) is left exactly
 * as-is so the cue never disappears from the timeline, and its filler is
 * therefore excluded from `count` — the confirmation toast never claims more
 * than it cleaned.
 */
export function planFillerCleanup(
  segments: readonly { id: string; text: string }[]
): FillerCleanupPlan {
  let count = 0;
  const changes: FillerCleanupChange[] = [];
  for (const seg of segments) {
    const stripped = stripFillersText(seg.text);
    if (stripped.trim().length === 0 || stripped === seg.text) continue;
    count += countFillersInText(seg.text);
    changes.push({ id: seg.id, text: stripped });
  }
  return { count, changes };
}

function normalizeWord(w: string): string {
  return w.replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, "").toLowerCase();
}

function trimEdgePunct(w: string): string {
  return w.replace(/^[,.\-!?]+|[,.\-!?]+$/g, "");
}

/** Computes a Unicode-aware LCS word diff between `rawAsr`, optional `llmDraft`, and `userFinal`. */
export function computeThreeWayDiff(
  rawAsr: string,
  llmDraft: string | null,
  userFinal: string
): { tokens: DiffToken[]; candidates: GlossaryCandidate[] } {
  const rawWords = rawAsr.trim() ? rawAsr.trim().split(/\s+/) : [];
  const finalWords = userFinal.trim() ? userFinal.trim().split(/\s+/) : [];
  const llmSet = new Set(
    (llmDraft ?? "")
      .trim()
      .split(/\s+/)
      .filter(Boolean)
      .map(normalizeWord)
      // A standalone punctuation token (the ` . ` / ` - ` pause tokens
      // punctuation-restoring ASR emits) normalizes to the empty string. It
      // must never enter the set: `Set.has("")` would then misattribute every
      // punctuation-only insertion in the user's edit to the LLM draft.
      .filter((norm) => norm.length > 0)
  );

  const n = rawWords.length;
  const m = finalWords.length;
  const dp: number[][] = Array.from({ length: n + 1 }, () =>
    new Array<number>(m + 1).fill(0)
  );

  for (let i = n - 1; i >= 0; i--) {
    const rw = normalizeWord(rawWords[i]);
    for (let j = m - 1; j >= 0; j--) {
      if (rw && rw === normalizeWord(finalWords[j])) {
        dp[i][j] = dp[i + 1][j + 1] + 1;
      } else {
        dp[i][j] = Math.max(dp[i + 1][j], dp[i][j + 1]);
      }
    }
  }

  const tokens: DiffToken[] = [];
  const candidates: GlossaryCandidate[] = [];
  let i = 0;
  let j = 0;

  while (i < n || j < m) {
    if (
      i < n &&
      j < m &&
      normalizeWord(rawWords[i]) !== "" &&
      normalizeWord(rawWords[i]) === normalizeWord(finalWords[j])
    ) {
      const text = finalWords[j];
      tokens.push({
        text,
        origin: "unchanged",
        is_filler: isFillerToken(text),
      });
      i++;
      j++;
    } else {
      const delSpan: string[] = [];
      const insSpan: string[] = [];

      while (i < n || j < m) {
        if (
          i < n &&
          j < m &&
          normalizeWord(rawWords[i]) !== "" &&
          normalizeWord(rawWords[i]) === normalizeWord(finalWords[j])
        ) {
          break;
        }
        if (i < n && (j === m || dp[i + 1][j] >= dp[i][j + 1])) {
          const w = rawWords[i];
          const filler = isFillerToken(w);
          if (!filler) {
            // A standalone punctuation token trims to the empty string: it is
            // part of the diff display, but it is not something the user
            // *said*, so it must never join the spoken variant — an empty
            // entry would `join(" ")` into a leading-space-polluted glossary
            // candidate (" big" instead of "big"), which the web-side save
            // stores untrimmed while the Tauri store trims, desyncing the
            // pill's saved state from the glossary.
            const spokenWord = trimEdgePunct(w);
            if (spokenWord.length > 0) {
              delSpan.push(spokenWord);
            }
          }
          tokens.push({
            text: w,
            origin: "deleted_asr",
            is_filler: filler,
          });
          i++;
        } else if (j < m) {
          const w = finalWords[j];
          const norm = normalizeWord(w);
          const inLlm = llmDraft !== null && llmSet.has(norm);
          const filler = isFillerToken(w);
          // Same rule on the insertion side: a punctuation-only insertion is
          // not a term worth suggesting, and it must not pad the preferred
          // term with leading/trailing spaces either.
          const preferredWord = trimEdgePunct(w);
          if (preferredWord.length > 0) {
            insSpan.push(preferredWord);
          }
          tokens.push({
            text: w,
            origin: inLlm ? "inserted_llm" : "inserted_user",
            is_filler: filler,
          });
          j++;
        }
      }

      if (
        delSpan.length > 0 &&
        insSpan.length > 0 &&
        delSpan.length <= 3 &&
        insSpan.length <= 3
      ) {
        const spoken = delSpan.join(" ");
        const preferred = insSpan.join(" ");
        if (
          spoken &&
          preferred &&
          spoken.toLowerCase() !== preferred.toLowerCase()
        ) {
          candidates.push({
            spoken_variant: spoken,
            preferred_term: preferred,
          });
        }
      }
    }
  }

  return { tokens, candidates };
}

// ============================================================================
// Spoken PII Detection (phone numbers, emails, API keys, secret leaks, card & ID numbers)
// ============================================================================

export interface SpokenPiiDetectOptions {
  enabled?: boolean;
  phone?: boolean;
  email?: boolean;
  apiKey?: boolean;
  card?: boolean;
  idNumber?: boolean;
}

/**
 * Luhn mod-10 checksum, the standard validity test printed on every payment
 * card. A digit span that passes it at card length (13-19 digits) is a real
 * PAN candidate; a random spoken 16-digit span fails it ~90% of the time, so
 * the check keeps `Card #` labels precise instead of over-flagging.
 */
function luhnValid(digits: string): boolean {
  let sum = 0;
  let double = false;
  for (let i = digits.length - 1; i >= 0; i -= 1) {
    let n = digits.charCodeAt(i) - 48;
    if (double) {
      n *= 2;
      if (n > 9) {
        n -= 9;
      }
    }
    sum += n;
    double = !double;
  }
  return sum % 10 === 0;
}

/**
 * Payment-card PAN shape: 13-19 digits passing the Luhn checksum (Visa 16,
 * Mastercard 16, Amex 15, Discover 16). Only checked on spans without a
 * leading `+`, since card numbers are never dialled internationally.
 */
function isCardNumber(digits: string, international: boolean): boolean {
  return (
    !international &&
    digits.length >= 13 &&
    digits.length <= 19 &&
    luhnValid(digits)
  );
}

/**
 * NANP subscriber numbers (US, Canada, and the other NANP countries): the
 * `NXX-NXX-XXXX` shape where both the area code and the exchange start with
 * 2-9. Matches `415 555 0132` and toll-free `800 555 0132`, but rejects
 * trunk-prefixed identifiers such as `012 345 6789`.
 */
function isNanpNumber(national: string): boolean {
  return /^[2-9]\d{2}[2-9]\d{6}$/.test(national);
}

/**
 * Trunk-prefixed national numbers: a leading `0` STD code followed by 8-10
 * digits. Covers the original Vietnamese pack (`09x`, `08x`, `03x`, `05x`,
 * `07x`, `02x`) and the Phase-1 English rollout shapes — UK `07946 012345` /
 * `020 7946 0123`, Australia `0412 345 678`, New Zealand `021 234 5678`.
 * 12-digit identifiers (VN CCCD, long card numbers) stay out of this shape.
 */
function isTrunkPrefixedNumber(national: string): boolean {
  return /^0[1-9]\d{7,9}$/.test(national);
}

/**
 * International dialling prefixes TinyCut recognizes. A `+`-prefixed span with
 * one of these codes is a phone number as soon as the digits left over look
 * like a national significant number (8-10 digits), which keeps `+1 (415)
 * 555-0132`, `+44 20 7946 0123`, `+61 412 345 678`, and `+84 90 123 4567`
 * labeled `Phone #` instead of the vaguer `ID / Number`.
 */
const INTERNATIONAL_PHONE_CODES: readonly string[] = ["1", "44", "61", "64", "84"];

/**
 * Classifies one contiguous numeric span. `international` is true when the
 * spoken span carried a leading `+`, so a known country code can be stripped
 * before the national-shape tests run. Luhn-valid 13-19 digit spans are
 * payment cards; everything else that is not a recognizable phone number falls
 * back to `"id"` once it is long enough to be an identifier (CCCD, bank
 * account).
 */
function classifyNumericSpan(
  digits: string,
  international: boolean
): "phone" | "card" | "id" {
  if (digits.length < 9) {
    return "id";
  }
  // Card numbers are 13-19 digits, so the Luhn check never competes with the
  // 9-12 digit phone shapes below — yet it does catch card PANs whose leading
  // digits would otherwise look like a country code (e.g. an `84...` card).
  if (isCardNumber(digits, international)) {
    return "card";
  }
  // Spoken exactly like a Vietnamese number: trunk `0` pack, or the `+84` code.
  if (
    digits.startsWith("09") ||
    digits.startsWith("08") ||
    digits.startsWith("03") ||
    digits.startsWith("07") ||
    digits.startsWith("05") ||
    digits.startsWith("84")
  ) {
    return "phone";
  }
  if (international) {
    const code = INTERNATIONAL_PHONE_CODES.find((c) => digits.startsWith(c));
    if (code !== undefined) {
      const rest = digits.slice(code.length);
      if (rest.length >= 8 && rest.length <= 10) {
        return "phone";
      }
      return "id";
    }
    return "id";
  }
  // NANP written with the country code but no `+` (toll-free `1-800-555-0134`).
  const nanp =
    digits.startsWith("1") && digits.length === 11
      ? digits.slice(1)
      : digits;
  if (isNanpNumber(nanp) || isTrunkPrefixedNumber(digits)) {
    return "phone";
  }
  return "id";
}


/**
 * Written phone / card / identifier shape: a leading `+`, then a digit, then
 * 7+ digits, spaces, dots, hyphens, or parentheses, ending in a digit. Shared
 * by the label authority (`detectSpokenPii`) and the span narrowing
 * (`detectSpokenPiiSpans`) so the two can never disagree about *where* a
 * written number is.
 */
const WRITTEN_NUMERIC_SPAN_RE = /\+?\d[\d\s.\-()]{7,}\d/g;

/** One written numeric PII match with its character range in the source text. */
interface WrittenNumericSpan {
  span: string;
  charStart: number;
  charEnd: number;
}

/**
 * Finds every written numeric PII candidate in `text` with positions, refusing
 * spans **embedded in a longer alphanumeric token**: when the character just
 * before the match or just after it is a letter or digit (`SKU9876543210123`,
 * `REF4155550132`, `4155550132x`) the run is part of an order number, part
 * number, or similar identifier rather than a number a person spoke, so it is
 * not offered for beeping — the same false-positive stance the known-TLD email
 * guard and the NANP exchange-code rule take. Whitespace, punctuation, and
 * underscores around a span stay fine (`call (415) 555-0132.`, `+1-415-555-0132`),
 * and a `+`-prefixed dial-in counts its `+` as part of the match, so
 * `x+14155550132` is refused as embedded.
 */
function findWrittenNumericSpans(text: string): WrittenNumericSpan[] {
  const found: WrittenNumericSpan[] = [];
  for (const m of text.matchAll(WRITTEN_NUMERIC_SPAN_RE)) {
    const charStart = m.index;
    const charEnd = charStart + m[0].length;
    const before = charStart > 0 ? text[charStart - 1] : undefined;
    const after = charEnd < text.length ? text[charEnd] : undefined;
    const isAlnum = (ch: string | undefined) =>
      ch !== undefined && /[A-Za-z0-9]/.test(ch);
    if (isAlnum(before) || isAlnum(after)) {
      continue;
    }
    found.push({ span: m[0], charStart, charEnd });
  }
  return found;
}

/**
 * Known top-level domains a spoken address ends with. Requiring a real TLD
 * keeps ordinary sentences out: "dropped at five dot five dollars" or "meet
 * at the office" never matches, while "at tinycut dot dev" does.
 */
const EMAIL_TLD_ALTERNATIVES =
  "com|net|org|edu|gov|mil|int|io|dev|app|ai|co|me|tv|fm|info|biz|xyz|online|site|space|tech|store|cloud|vn|uk|us|ca|au|nz|de|fr|jp|cn|in|sg";

/**
 * Spoken email shape: `<local parts joined by "dot"> at <domain labels joined
 * by "dot"> <TLD>`, e.g. "john dot doe at gmail dot com". The local part may
 * also arrive underscore-joined from some ASR engines ("john_doe"), and the
 * domain may arrive already written with literal dots ("john dot doe at
 * gmail.com") — both forms must be caught or the address leaks.
 */
const SPOKEN_EMAIL_RE = new RegExp(
  String.raw`\b[A-Za-z0-9._%+-]+(?:\s+dot\s+[A-Za-z0-9._%+-]+)*\s+at\s+(?:[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?(?:\s+dot\s+(?:${EMAIL_TLD_ALTERNATIVES}))+|[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?)*\.(?:${EMAIL_TLD_ALTERNATIVES})(?![.][A-Za-z0-9]))\b`,
  "i"
);

/**
 * Detects email addresses spoken out word by word — the way ASR transcribes
 * them when the speaker reads the address aloud ("reach me john dot doe at
 * gmail dot com") — including underscore-joined token runs
 * ("john_doe_at_gmail_dot_com") that some engines emit. The written
 * `user@domain` form is already covered by the plain-email regex; this fills
 * the spoken gap so a read-aloud address is still offered for beeping.
 */
/**
 * Offset-preserving split of `_+(at|dot)_+` runs: every underscore becomes a
 * space of the same length around the keyword, so a match found in the result
 * still addresses the same characters of the source text and converts to a
 * span directly. (The scrubber's ` word ` normalizer is not
 * length-preserving — its padding shifts every later offset.)
 */
function normalizeSpokenEmailOffsets(input: string): string {
  return input.replace(
    /(_+)(at|dot)(_+)/gi,
    (_match, lead: string, word: string, trail: string) =>
      " ".repeat(lead.length) + word + " ".repeat(trail.length)
  );
}

function detectSpokenEmail(text: string): boolean {
  return SPOKEN_EMAIL_RE.test(normalizeSpokenEmailOffsets(text));
}

/**
 * Every spoken email in `text` as a character span. Sweeps both the raw text
 * and the offset-preserving underscore split — the same input
 * [`detectSpokenEmail`], the label authority, tests — so every address the
 * authority can label is also spanned and word-level beep narrowing can
 * never beep around a detected match. Duplicate and overlapping spans are
 * harmless: narrowing takes the union of span timings.
 */
function findSpokenEmailSpans(
  text: string
): Array<{ charStart: number; charEnd: number }> {
  const spans: Array<{ charStart: number; charEnd: number }> = [];
  const seen = new Set<string>();
  for (const source of [normalizeSpokenEmailOffsets(text), text]) {
    const re = new RegExp(SPOKEN_EMAIL_RE.source, "gi");
    for (const m of source.matchAll(re)) {
      const charStart = m.index ?? 0;
      const charEnd = charStart + m[0].length;
      const key = `${charStart}:${charEnd}`;
      if (seen.has(key)) continue;
      seen.add(key);
      spans.push({ charStart, charEnd });
    }
  }
  return spans;
}

/**
 * Single spoken digits, including the "oh" / "o" readings ASR transcribes for
 * zero in phone and card dictation. "ten" is deliberately absent: it is not a
 * single digit, so it always breaks a dictation run.
 */
const SPOKEN_DIGIT_WORDS: Record<string, string> = {
  zero: "0",
  oh: "0",
  o: "0",
  one: "1",
  two: "2",
  three: "3",
  four: "4",
  five: "5",
  six: "6",
  seven: "7",
  eight: "8",
  nine: "9",
};

/** "double nine" → 99, "triple four" → 444, the way people dictate numbers. */
const SPOKEN_DIGIT_REPETITIONS: Record<string, number> = {
  double: 2,
  triple: 3,
};

/**
 * Words that may sit inside a dictation run without breaking it: written
 * separators spoken aloud, or underscores some ASR engines emit between
 * digits (normalized to spaces before tokenizing).
 */
const SPOKEN_RUN_SEPARATORS: ReadonlySet<string> = new Set([
  "dash",
  "hyphen",
  "separator",
  "pause",
]);

/** Minimum collapsed length before a spoken-digit run counts as an identifier. */
const SPOKEN_DIGIT_RUN_MIN_DIGITS = 9;

/** Trims surrounding sentence punctuation from a whitespace token, as the scrubbers do. */
const TOKEN_DELIMITER_RE = /^[,.;:)("'`<>[\]{}!?]+|[,.;:)("'`<>[\]{}!?]+$/g;
function trimTokenDelimiters(token: string): string {
  return token.replace(TOKEN_DELIMITER_RE, "");
}

/**
 * Scans a run of spoken digit words starting at `tokens[start]` — "zero nine
 * one two triple four five six seven eight nine", "double oh", "plus one four
 * one five …" — returning the index just past the run and the digits it
 * collapses to. A leading "plus" marks an international dial-in; "double" /
 * "triple" repeat the next digit; a spoken separator does not break the run.
 * Tokens are matched delimiter-trimmed and case-insensitively so raw sentence
 * tokens work as well as pre-normalized ones. Returns `null` when the run
 * collapses to fewer than `SPOKEN_DIGIT_RUN_MIN_DIGITS` digits.
 *
 * Shared by the detection path (`collapseAllSpokenDigitRuns`) and the local PII
 * scrubber (`scrubPiiLocal`), mirroring `scan_spoken_digit_run` in
 * `tinycut_sync_client`.
 */
function scanSpokenDigitRun(
  tokens: readonly string[],
  start: number
): { end: number; digits: string; international: boolean } | null {
  const word = (token: string) => trimTokenDelimiters(token).toLowerCase();
  const digitOf = (token: string) => SPOKEN_DIGIT_WORDS[word(token)];
  const repetitionOf = (token: string) =>
    SPOKEN_DIGIT_REPETITIONS[word(token)];
  const isSeparator = (token: string) =>
    SPOKEN_RUN_SEPARATORS.has(word(token));

  let i = start;
  let digits = "";
  let international = false;
  let pendingRepetition = 0;
  let active = false;
  while (i < tokens.length) {
    const token = tokens[i] as string;
    if (pendingRepetition > 0) {
      const digit = digitOf(token);
      if (digit !== undefined) {
        digits += digit.repeat(pendingRepetition);
        pendingRepetition = 0;
        i += 1;
        continue;
      }
      break;
    }
    if (!active) {
      if (word(token) === "plus") {
        active = true;
        international = true;
        i += 1;
        continue;
      }
      if (
        digitOf(token) !== undefined ||
        repetitionOf(token) !== undefined ||
        isSeparator(token)
      ) {
        // Start the run on this token; the active branch consumes it.
        active = true;
        continue;
      }
      break;
    }
    const digit = digitOf(token);
    if (digit !== undefined) {
      digits += digit;
      i += 1;
      continue;
    }
    const repetition = repetitionOf(token);
    if (repetition !== undefined) {
      pendingRepetition = repetition;
      i += 1;
      continue;
    }
    if (isSeparator(token)) {
      i += 1;
      continue;
    }
    break;
  }
  if (digits.length >= SPOKEN_DIGIT_RUN_MIN_DIGITS && i > start) {
    return { end: i, digits, international };
  }
  return null;
}

/**
 * Collapses every spoken-digit run in `text` — "zero nine one two triple four
 * five six seven eight nine", "double oh", "plus one four one five …" — into
 * the digit string each dictates, longest run first (ties keep transcript
 * order). Only runs of at least `SPOKEN_DIGIT_RUN_MIN_DIGITS` collapsed digits
 * count, so ordinary sentences like "I counted one two three items" are never
 * flagged. Any token that is not a digit word, repetition, or separator ends a
 * run.
 *
 * Every run is returned, not just the longest one: `detectSpokenPii` skips a
 * run whose kind falls under a disabled detection category and keeps looking,
 * exactly like the written-span loop, so a disabled category can never mask a
 * *different* spoken number sharing the same cue.
 */
function collapseAllSpokenDigitRuns(
  text: string
): { digits: string; international: boolean }[] {
  const normalized = text.toLowerCase().replace(/_+/g, " ");
  const tokens = normalized.match(/[a-z0-9]+/g) ?? [];
  const runs: { digits: string; international: boolean }[] = [];
  let i = 0;
  while (i < tokens.length) {
    const run = scanSpokenDigitRun(tokens, i);
    if (run !== null) {
      runs.push({ digits: run.digits, international: run.international });
      i = run.end;
    } else {
      i += 1;
    }
  }
  // Longest run first, transcript order within equal lengths (`Array#sort` is
  // stable), preserving the old "the longest run in the text wins" preference
  // whenever every category is enabled.
  runs.sort((a, b) => b.digits.length - a.digits.length);
  return runs;
}

/**
 * Maps a spoken-digit run's kind to its Spoken PII label, honoring the same
 * per-category disable options as the written-digit path: a disabled category
 * never falls through to `ID / Number` for its own span.
 */
function labelSpokenNumber(
  digits: string,
  international: boolean,
  options?: SpokenPiiDetectOptions
): string | null {
  const kind = classifyNumericSpan(digits, international);
  if (kind === "card") {
    return options?.card !== false ? "Card #" : null;
  }
  if (kind === "phone") {
    return options?.phone !== false ? "Phone #" : null;
  }
  return options?.idNumber !== false ? "ID / Number" : null;
}

/**
 * True when a PEM private-key block opens in `text`: a `-----BEGIN` marker
 * whose label carries "private", including a clipped `-----BEGIN` paste with
 * no closing marker. Certificates and public keys (no "private" in the label)
 * never match. Mirrors the armored-block scan in `redactArmoredPrivateKeys`.
 */
function hasPrivateArmorBlock(text: string): boolean {
  const lower = lowerAscii(text);
  let cursor = 0;
  for (;;) {
    const rel = lower.indexOf(ARMOR_BEGIN, cursor);
    if (rel < 0) return false;
    const labelAt = rel + ARMOR_BEGIN.length;
    const closeRel = lower.indexOf(ARMOR_MARK, labelAt);
    const label =
      closeRel < 0
        ? lower.slice(labelAt)
        : lower.slice(labelAt, closeRel);
    if (label.includes("private")) return true;
    cursor = closeRel < 0 ? lower.length : closeRel + ARMOR_MARK.length;
  }
}

/**
 * True when a whitespace token pairs a credential key with a real (non-masked,
 * non-redacted) secret value — `password: hunter2`, `api_key = abc123…` — the
 * same pairing rule the local scrubber applies before it redacts.
 */
function hasPlaintextCredential(tokens: readonly string[], start: number): boolean {
  const raw = (tokens[start] as string).replace(/\s+$/, "");
  const carriesSeparator = raw.endsWith(":") || raw.endsWith("=");
  let valueAt = start + 1;
  if (!carriesSeparator && tokens[valueAt] !== "=") return false;
  if (tokens[valueAt] === "=") valueAt += 1;
  const value = tokens[valueAt];
  if (value === undefined) return false;
  return isPlaintextSecretValue(value);
}

/** `true` when a token holds a real (non-masked, non-redacted) secret value. */
function isPlaintextSecretValue(value: string): boolean {
  // The scrubber's own markers (`[REDACTED_KEY]`, …) are checked raw too:
  // delimiter trimming would strip the brackets and expose `REDACTED_KEY`.
  if (value.trim().startsWith("[REDACTED")) return false;
  const trimmedValue = trimTokenDelimiters(value);
  return (
    [...trimmedValue].length >= 4 &&
    !isMaskedPlaceholder(trimmedValue)
  );
}

/**
 * Detects text-level secret leaks a spoken-number scan cannot see: compact
 * JWT tokens, PEM private-key blocks, plaintext credential assignments
 * (`password=…`, `api_key: …`), and connection strings carrying `user:pass@`
 * userinfo — the same categories the on-device scrubber (`scrubPiiLocal`) and
 * the screen classifier treat as secrets, so a pasted secret in a transcript
 * line is offered for beeping instead of only being scrubbed from telemetry.
 * JWTs are access tokens and label `API Key`; keys, credentials, and
 * connection strings label `Sensitive`.
 */
/**
 * Well-known provider secret prefixes, in parity with the on-device scrubber
 * (`scrub_pii` in `tinycut-sync-client`) and the screen classifier
 * (`tinycut-vision-shield::image_ops`): OpenAI/Anthropic-style `sk-`, Stripe
 * `sk_live_`/`rk_live_`/`pk_live_`, GitHub `ghp_`/`gho_`/`ghu_`/`ghs_`/`ghr_`/
 * `github_pat_`, Google `AIza`, AWS `AKIA`, Slack `xox*`/`xapp-`, and real-length
 * Hugging Face tokens. Three prefixes only count with a token-length floor — the
 * exact floors `has_secret_token`, `scrub_pii`, and `scrubPiiLocal` also use — so
 * the detector never offers for beeping a token that every scrubber and the
 * screen classifier treat as ordinary: `sk-` needs 9+ characters after the prefix
 * (12+ total, so a short `sk-` code or hyphenated word stays ordinary while a real
 * OpenAI/Anthropic key is `sk-` plus far more); `AIza`/`AKIA` need 12+ (16+ total
 * — they collide with ordinary words like the surname "Aizawa", and a real AWS
 * access key id is 20 characters); and `hf_` needs 17+ (20+ total — it is too
 * common in identifiers like `hf_model_checkpoint`, 19 total, while a real HF
 * token is 37 characters).
 */
const PROVIDER_SECRET_PREFIX_PATTERN =
  "(?:sk-\\S{9,}|sk_live_|rk_live_|pk_live_|ghp_|gho_|ghu_|ghs_|ghr_|github_pat_|AIza\\S{12,}|AKIA\\S{12,}|xox[baprs]-|xapp-|hf_\\S{17,})";

function detectSecretLeak(text: string): "API Key" | "Sensitive" | null {
  const tokens = text.split(/\s+/);
  for (const token of tokens) {
    if (isJwtToken(trimTokenDelimiters(token))) {
      return "API Key";
    }
  }
  if (hasPrivateArmorBlock(text)) {
    return "Sensitive";
  }
  for (let i = 0; i < tokens.length; i += 1) {
    const token = tokens[i] as string;
    const trimmed = trimTokenDelimiters(token);
    if (trimmed.includes("://") && hasUrlUserinfoPassword(lowerAscii(trimmed))) {
      return "Sensitive";
    }
    const bare = lowerAscii(trimmed);
    if (CREDENTIAL_KEYS.includes(bare) && hasPlaintextCredential(tokens, i)) {
      return "Sensitive";
    }
    // Single-token `password=hunter2` / `api_key=abc123…` pairs, split on the
    // first `=` like the scrubber does (URLs are left to the userinfo check).
    const eqIdx = !lowerAscii(trimmed).startsWith("http") ? trimmed.indexOf("=") : -1;
    if (eqIdx > 0) {
      const lhsKey = lowerAscii(trimTokenDelimiters(trimmed.slice(0, eqIdx)));
      if (
        CREDENTIAL_KEYS.includes(lhsKey) &&
        isPlaintextSecretValue(trimmed.slice(eqIdx + 1))
      ) {
        return "Sensitive";
      }
    }
    // The glued-colon single-token pair (`password:hunter2`, `api_key:sk-…`) is
    // the shape a log line or config paste carries and the on-screen classifier
    // flags it too, so the detector must label it as well (tokens with `://`
    // are connection strings — the userinfo check above already owns them).
    const colonIdx =
      !lowerAscii(trimmed).startsWith("http") && !trimmed.includes("://")
        ? trimmed.indexOf(":")
        : -1;
    if (colonIdx > 0) {
      const lhsKey = lowerAscii(trimTokenDelimiters(trimmed.slice(0, colonIdx)));
      if (
        CREDENTIAL_KEYS.includes(lhsKey) &&
        isPlaintextSecretValue(trimmed.slice(colonIdx + 1))
      ) {
        return "Sensitive";
      }
    }
  }
  // Bearer credentials: the on-screen classifier (`has_secret_token` in
  // vision-shield) judges every `bearer ` occurrence on its own — a
  // non-alphanumeric boundary (or the start of the line) before it, and at
  // least 8 characters left on the line after it. Spoken and pasted text must
  // flag the same shape, or a bearer token the shield blurs on screen would
  // ride through the auto-beep path unlabelled. The scan mirrors the
  // classifier exactly, including the one-character search advance that keeps
  // a mid-word `xbearer` or a too-short first occurrence from masking a real
  // `Bearer <token>` later on the same line.
  const lowerAll = lowerAscii(text);
  let bearerSearchFrom = 0;
  for (;;) {
    // `indexOf` with a start offset returns an ABSOLUTE match index — unlike
    // the Rust classifier's sliced `find` (whose `rel` is relative to
    // `search_from..`), so there is no offset to add here. The search still
    // resumes one character past this occurrence's start, so every occurrence
    // is judged on its own.
    const idx = lowerAll.indexOf("bearer ", bearerSearchFrom);
    if (idx < 0) break;
    bearerSearchFrom = idx + 1;
    const beforeOk = idx === 0 || !/[A-Za-z0-9]/.test(lowerAll.charAt(idx - 1));
    // `rustTrim` is the `str::trim` parity helper; the floor counts the
    // trimmed remainder like the classifier's `after.len() >= 8` — byte vs
    // UTF-16 units, identical for the ASCII alphabet real credentials use.
    const after = rustTrim(text.slice(idx + 7));
    if (beforeOk && after.length >= 8) {
      return "API Key";
    }
  }
  return null;
}

export function detectSpokenPii(
  text: string,
  options?: SpokenPiiDetectOptions
): string | null {
  if (options?.enabled === false) {
    return null;
  }
  // Secret leaks are checked before email: a credential-bearing connection
  // string (`postgres://user:pass@host/db`) also matches the email shape, and
  // the leak is the more specific — and more urgent — label for it.
  if (options?.apiKey !== false) {
    if (new RegExp(`\\b${PROVIDER_SECRET_PREFIX_PATTERN}`, "i").test(text)) {
      return "API Key";
    }
    const secretLeak = detectSecretLeak(text);
    if (secretLeak !== null) {
      return secretLeak;
    }
  }
  if (
    options?.email !== false &&
    (/\S+@\S+\.\S+/.test(text) || detectSpokenEmail(text))
  ) {
    return "Email";
  }
  if (
    options?.phone === false &&
    options?.card === false &&
    options?.idNumber === false
  ) {
    return null;
  }
  // Match contiguous phone / card / CCCD / bank number spans (digits separated only by
  // spaces, hyphens, dots, parentheses, or leading '+') to avoid false positives from
  // unrelated small numbers scattered across a sentence; spans embedded in a longer
  // alphanumeric token (order numbers, SKUs) are refused by the shared finder.
  for (const { span } of findWrittenNumericSpans(text)) {
    const digitsOnly = span.replace(/\D/g, "");
    if (digitsOnly.length < 9) {
      continue;
    }
    const international = span.trimStart().startsWith("+");
    const kind = classifyNumericSpan(digitsOnly, international);
    if (kind === "card") {
      if (options?.card !== false) {
        return "Card #";
      }
      continue;
    }
    if (kind === "phone") {
      if (options?.phone !== false) {
        return "Phone #";
      }
      continue;
    }
    if (options?.idNumber !== false) {
      return "ID / Number";
    }
  }
  // No written digits left: try numbers dictated digit by digit ("zero nine
  // one two …", "double oh", "plus one four one five …"), which ASR writes as
  // plain words rather than numerals. Longest run first, and a run whose kind
  // belongs to a disabled category is skipped rather than ending the scan —
  // the same per-category fall-through the written-span loop above applies.
  // Stopping at the longest run instead let a disabled category hide a
  // *different* spoken number in the same cue (an enabled `ID / Number`
  // dictation shadowed by a longer `Phone #` one): the label authority would
  // say "no PII" while `detectSpokenPiiSpans` still spanned the run, and the
  // cue's audio would export un-beeped.
  for (const run of collapseAllSpokenDigitRuns(text)) {
    const label = labelSpokenNumber(run.digits, run.international, options);
    if (label !== null) {
      return label;
    }
  }
  return null;
}

export const SPOKEN_PII_CATEGORIES: string[] = [
  "Phone #",
  "Email",
  "API Key",
  "Card #",
  "ID / Number",
  "Address / Name",
  "Sensitive",
];

// ============================================================================
// Spoken-PII Spans & Word-Level Beep Window Narrowing
// ============================================================================

/**
 * One span of a transcript line's text that matches spoken PII: the
 * character range `[charStart, charEnd)` plus the same kind label
 * [`detectSpokenPii`] would give it. Spans let an export beep or mute only
 * the words the sensitive number or address actually occupies instead of the
 * whole cue.
 */
export interface SpokenPiiSpan {
  /** Kind label, one of `SPOKEN_PII_CATEGORIES`. */
  kind: string;
  /** Inclusive character offset into the segment text. */
  charStart: number;
  /** Exclusive character offset into the segment text. */
  charEnd: number;
}

/**
 * Collects every PII match in `text` as a character span, honouring the same
 * per-category disable options and detection priority as `detectSpokenPii`
 * (API keys and secret leaks first, then email, then written numeric spans,
 * then spoken digit dictation). Spoken word-by-word emails are spanned too,
 * from the same regex the label authority runs, so narrowing can never beep
 * around a match `detectSpokenPii` would have labelled.
 *
 * Returns spans in detection-priority order (numeric spans in text order
 * within their category). An empty array means "nothing spannable found",
 * which callers must read as *widen to the whole cue*, never as "no PII" —
 * `detectSpokenPii` stays the label authority.
 */
export function detectSpokenPiiSpans(
  text: string,
  options?: SpokenPiiDetectOptions
): SpokenPiiSpan[] {
  if (options?.enabled === false) {
    return [];
  }
  const spans: SpokenPiiSpan[] = [];

  if (options?.apiKey !== false) {
    // Key-prefix tokens (`sk-…`, `ghp_…`, …): span the whole token.
    for (const m of text.matchAll(new RegExp(`\\b${PROVIDER_SECRET_PREFIX_PATTERN}\\S*`, "gi"))) {
      spans.push({
        kind: "API Key",
        charStart: m.index,
        charEnd: m.index + m[0].length,
      });
    }
    spans.push(...detectSecretLeakSpans(text));
  }

  if (options?.email !== false) {
    // Written `user@domain` tokens, then spoken word-by-word addresses
    // ("john dot doe at gmail dot com", including underscore-joined runs).
    // The label authority matches the same regexes over the same text, so a
    // mixed cue ("ping me at john at tinycut dot dev or dial 4155550132")
    // beeps the address *and* the number instead of narrowing the window
    // away from the one match kind that used to have no spans.
    for (const m of text.matchAll(/\S+@\S+\.\S+/g)) {
      spans.push({
        kind: "Email",
        charStart: m.index,
        charEnd: m.index + m[0].length,
      });
    }
    for (const { charStart, charEnd } of findSpokenEmailSpans(text)) {
      spans.push({ kind: "Email", charStart, charEnd });
    }
  }

  if (
    options?.phone !== false ||
    options?.card !== false ||
    options?.idNumber !== false
  ) {
    // Written numeric spans, same shape, embedded-token guard, and per-kind
    // gating as detectSpokenPii.
    for (const { span, charStart, charEnd } of findWrittenNumericSpans(text)) {
      const digitsOnly = span.replace(/\D/g, "");
      if (digitsOnly.length < 9) {
        continue;
      }
      const international = span.trimStart().startsWith("+");
      const kind = classifyNumericSpan(digitsOnly, international);
      if (kind === "card") {
        if (options?.card !== false) {
          spans.push({ kind: "Card #", charStart, charEnd });
        }
        continue;
      }
      if (kind === "phone") {
        if (options?.phone !== false) {
          spans.push({ kind: "Phone #", charStart, charEnd });
        }
        continue;
      }
      if (options?.idNumber !== false) {
        spans.push({ kind: "ID / Number", charStart, charEnd });
      }
    }

    // Spoken digit dictation ("zero nine one two …"): the run's tokens map
    // one-to-one onto /[a-z0-9]+/ matches in the original text, because the
    // detector's `_+` → space normalisation only replaces separator
    // characters that are not alphanumeric anyway. Every dictation run in the
    // text gets a span — the censor-window pipeline beeps whatever spans come
    // back, and keeping only the longest run (as `detectSpokenPii`'s single
    // label may) would let a second spoken number in the same cue leak into
    // the export unbeeped.
    const runTokens = [...text.matchAll(/[a-z0-9]+/gi)];
    const runWords = runTokens.map((m) => m[0]);
    let i = 0;
    while (i < runTokens.length) {
      const run = scanSpokenDigitRun(runWords, i);
      if (run !== null) {
        const first = runTokens[i];
        const last = runTokens[run.end - 1];
        const label = labelSpokenNumber(run.digits, run.international, options);
        if (label !== null && first !== undefined && last !== undefined) {
          spans.push({
            kind: label,
            charStart: first.index,
            charEnd: last.index + last[0].length,
          });
        }
        i = run.end;
      } else {
        i += 1;
      }
    }
  }

  return spans;
}

/**
 * Span-collecting twin of `detectSecretLeak`: every credential-shaped token
 * in `text` with its character range — JWTs (`API Key`), PEM private-key
 * blocks, plaintext credential assignments, and connection strings with
 * `user:pass@` userinfo (`Sensitive`). Same detection rules, positions kept.
 * Unlike [`detectSecretLeak`], which returns the first kind it finds, every
 * matching shape gets a span: beep narrowing takes the union of spans, so a
 * secret shape without one (`password=…` trailing a pasted JWT) would leak
 * into the export next to a spanned match.
 */
function detectSecretLeakSpans(text: string): SpokenPiiSpan[] {
  const spans: SpokenPiiSpan[] = [];
  // Plain {start, text} pairs: `RegExpMatchArray.index` is optional by type
  // but always set for `matchAll`, so normalise it once here.
  const tokens = [...text.matchAll(/\S+/g)].map((m) => ({
    start: m.index ?? 0,
    text: m[0],
  }));

  for (const token of tokens) {
    if (isJwtToken(trimTokenDelimiters(token.text))) {
      spans.push({
        kind: "API Key",
        charStart: token.start,
        charEnd: token.start + token.text.length,
      });
    }
  }

  // PEM private-key block(s): span every `-----BEGIN` marker whose label
  // carries "private" — the same all-markers sweep `hasPrivateArmorBlock`
  // (and the scrubber's `redactArmoredPrivateKeys`) runs. Checking only the
  // first marker would leave a private key that follows a certificate or
  // public-key block unspanned, so a cue labelled `Sensitive` could narrow
  // its beep window away from the key and export it unbeeped.
  const lower = lowerAscii(text);
  let armorCursor = 0;
  for (;;) {
    const beginRel = lower.indexOf(ARMOR_BEGIN, armorCursor);
    if (beginRel < 0) break;
    const labelAt = beginRel + ARMOR_BEGIN.length;
    const closeRel = lower.indexOf(ARMOR_MARK, labelAt);
    const label =
      closeRel < 0 ? lower.slice(labelAt) : lower.slice(labelAt, closeRel);
    if (label.includes("private")) {
      const end = closeRel < 0 ? text.length : closeRel + ARMOR_MARK.length;
      spans.push({ kind: "Sensitive", charStart: beginRel, charEnd: end });
    }
    armorCursor = closeRel < 0 ? lower.length : closeRel + ARMOR_MARK.length;
  }

  const plainTokens = tokens.map((t) => t.text);
  for (let i = 0; i < tokens.length; i += 1) {
    const token = tokens[i] as { start: number; text: string };
    const trimmed = trimTokenDelimiters(token.text);
    if (trimmed.includes("://") && hasUrlUserinfoPassword(lowerAscii(trimmed))) {
      spans.push({
        kind: "Sensitive",
        charStart: token.start,
        charEnd: token.start + token.text.length,
      });
      continue;
    }
    const bare = lowerAscii(trimmed);
    if (CREDENTIAL_KEYS.includes(bare) && hasPlaintextCredential(plainTokens, i)) {
      // Span the key through the secret value, which may be its own token.
      const raw = token.text.replace(/\s+$/, "");
      const carriesSeparator = raw.endsWith(":") || raw.endsWith("=");
      let valueAt = i + 1;
      if (!carriesSeparator && plainTokens[valueAt] === "=") valueAt += 1;
      const valueToken = tokens[valueAt];
      const end =
        valueToken !== undefined
          ? valueToken.start + valueToken.text.length
          : token.start + token.text.length;
      spans.push({ kind: "Sensitive", charStart: token.start, charEnd: end });
      continue;
    }
    // Single-token `password=hunter2` / `api_key=abc123…` pairs.
    const eqIdx = !lowerAscii(trimmed).startsWith("http") ? trimmed.indexOf("=") : -1;
    if (eqIdx > 0) {
      const lhsKey = lowerAscii(trimTokenDelimiters(trimmed.slice(0, eqIdx)));
      if (
        CREDENTIAL_KEYS.includes(lhsKey) &&
        isPlaintextSecretValue(trimmed.slice(eqIdx + 1))
      ) {
        spans.push({
          kind: "Sensitive",
          charStart: token.start,
          charEnd: token.start + token.text.length,
        });
      }
    }
    // The glued-colon pair (`password:hunter2`, `api_key:sk-…`), same rule as
    // `detectSecretLeak`; `://` tokens belong to the userinfo check above.
    const colonIdx =
      !lowerAscii(trimmed).startsWith("http") && !trimmed.includes("://")
        ? trimmed.indexOf(":")
        : -1;
    if (colonIdx > 0) {
      const lhsKey = lowerAscii(trimTokenDelimiters(trimmed.slice(0, colonIdx)));
      if (
        CREDENTIAL_KEYS.includes(lhsKey) &&
        isPlaintextSecretValue(trimmed.slice(colonIdx + 1))
      ) {
        spans.push({
          kind: "Sensitive",
          charStart: token.start,
          charEnd: token.start + token.text.length,
        });
      }
    }
  }
  // Bearer credentials: span every `bearer ` occurrence the on-screen
  // classifier would flag — same boundary check, same rest-of-line floor, and
  // same one-character search advance as `has_secret_token` — from the
  // credential word through the value token that follows it. Spanning *every*
  // passing occurrence (an earlier one whose "value" is only line residue
  // included) keeps word-level narrowing from ever beeping around the real
  // token: over-beep is the safe direction, narrowing away from a credential
  // is the leak direction.
  const lowerAll = lowerAscii(text);
  let bearerSearchFrom = 0;
  for (;;) {
    // `indexOf` with a start offset returns an ABSOLUTE match index (the Rust
    // classifier's sliced `find` returns a slice-relative offset) — no offset
    // to add here.
    const idx = lowerAll.indexOf("bearer ", bearerSearchFrom);
    if (idx < 0) break;
    bearerSearchFrom = idx + 1;
    const beforeOk = idx === 0 || !/[A-Za-z0-9]/.test(lowerAll.charAt(idx - 1));
    const after = rustTrim(text.slice(idx + 7));
    if (!beforeOk || after.length < 8) continue;
    // The value token runs to the next Rust `White_Space` character — the same
    // class `rustSplitWords` splits on. A flagged occurrence always has one
    // (the floor guarantees non-whitespace in the remainder); the fallback
    // spans to the end of the text rather than risk a zero-width span.
    const valueMatch = new RegExp(
      `^[${RUST_WS_CLASS}]*[^${RUST_WS_CLASS}]+`
    ).exec(text.slice(idx + 7));
    const valueEnd = valueMatch ? idx + 7 + valueMatch[0].length : text.length;
    spans.push({ kind: "API Key", charStart: idx, charEnd: valueEnd });
  }
  return spans;
}

/** A narrowed beep/mute window in cue-relative milliseconds. */
export interface NarrowedBeepWindow {
  start_ms: number;
  end_ms: number;
}

/**
 * Narrows an armed cue's censor window to the words its PII actually occupies,
 * using the segment's ASR word timings: the union of the timings of every word
 * a [`detectSpokenPiiSpans`] span touches, clamped to the cue bounds.
 *
 * Returns `null` — the caller must fall back to the whole cue — when there is
 * nothing to narrow to or no trustworthy timing map: no spans, no word
 * timings, a token count that disagrees with the word count (an LLM rewrap or
 * manual retype), or a window that collapses to zero length. A word that a
 * span touches whose own timing cannot be trusted (missing, non-finite, or
 * zero/negative length — a degenerate ASR word or an edited/restored
 * workspace JSON) also voids the map: skipping just that word would narrow
 * the beep window *around* the sensitive word and export its audio un-beeped,
 * so the whole cue is beeped instead. So does a touched token whose text no
 * longer matches the word its slot describes (compared case-insensitively):
 * an edit that both drops a token and adds one elsewhere in the cue can
 * restore the token count while shifting every token between the two edit
 * points, and the count gate alone would then pair the PII span with a
 * neighbour's timing. The `±150 ms` zero-leak padding still
 * grows whatever window comes back at the FFmpeg choke point, so a narrowed
 * window never leaks a leading or trailing phoneme either.
 */
export function narrowBeepWindowToPiiWords(
  seg: Pick<TranscriptSegment, "start_ms" | "end_ms" | "text" | "words">,
  spans: readonly SpokenPiiSpan[]
): NarrowedBeepWindow | null {
  if (spans.length === 0) return null;
  const words = seg.words;
  if (!words || words.length === 0) return null;

  // Whitespace-delimited tokens paired one-to-one with the word timings —
  // the same gate `buildKaraokeLine` applies before trusting the mapping.
  // `matchAll` always sets `index`; normalise the optional type once here.
  // The count gate is necessary but not sufficient: an edit that both drops
  // a token and adds one elsewhere in the cue (clean a filler, then replace
  // one word with two) restores the count while shifting every token between
  // the two edit points, so the per-token content check below re-validates
  // each touched pairing before its timing is trusted.
  const tokens = [...seg.text.matchAll(/\S+/g)].map((m) => ({
    start: m.index ?? 0,
    text: m[0],
  }));
  if (tokens.length !== words.length) return null;

  let startMs: number | null = null;
  let endMs: number | null = null;
  for (const span of spans) {
    const charStart = Math.max(0, span.charStart);
    const charEnd = Math.min(seg.text.length, span.charEnd);
    if (charEnd <= charStart) continue;
    for (let i = 0; i < tokens.length; i += 1) {
      const token = tokens[i] as { start: number; text: string };
      const tokStart = token.start;
      const tokEnd = token.start + token.text.length;
      if (tokStart >= charEnd || tokEnd <= charStart) continue;
      const w = words[i];
      if (
        !w ||
        !Number.isFinite(w.start_ms) ||
        !Number.isFinite(w.end_ms) ||
        w.end_ms <= w.start_ms
      ) {
        // This word is part of a PII span, so its audio must be beeped — but
        // its timing cannot say *where* that audio is. Skipping the word
        // would narrow the window around the sensitive word and export its
        // audio un-beeped; the zero-leak bias voids the whole map instead.
        return null;
      }
      // The touched token must still be the word this timing describes.
      // Compared case-insensitively so a capitalized line (the "Capitalize"
      // cleanup rewrites text in place and keeps the ASR word record) keeps
      // narrowing; a different word at this slot means the text was edited
      // after transcription in a way the count gate cannot see, and this
      // slot's timing belongs to some other speech.
      if (token.text.toLowerCase() !== (w.word ?? "").toLowerCase()) {
        return null;
      }
      if (startMs === null || w.start_ms < startMs) startMs = w.start_ms;
      if (endMs === null || w.end_ms > endMs) endMs = w.end_ms;
    }
  }
  if (startMs === null || endMs === null) return null;

  const clampedStart = Math.max(seg.start_ms, Math.min(startMs, seg.end_ms));
  const clampedEnd = Math.min(seg.end_ms, Math.max(endMs, clampedStart));
  if (clampedEnd <= clampedStart) return null;
  return { start_ms: clampedStart, end_ms: clampedEnd };
}

export type SpokenPiiSource =
  | "machine"
  | "manual_added"
  | "manual_dismissed"
  | "none";

export interface ResolvedSpokenPii {
  kind: string | null;
  machineKind: string | null;
  source: SpokenPiiSource;
}

/**
 * Resolves the effective Spoken PII label for a segment, applying any user manual override
 * (dismissing a false positive with `null` or adding/reclassifying a missed PII label).
 */
export function resolveSpokenPii(
  segmentId: string,
  text: string,
  overrides: Record<string, string | null>,
  options?: SpokenPiiDetectOptions
): ResolvedSpokenPii {
  const machineKind = detectSpokenPii(text, options);
  if (Object.prototype.hasOwnProperty.call(overrides, segmentId)) {
    const manual = overrides[segmentId];
    if (manual === null) {
      return { kind: null, machineKind, source: "manual_dismissed" };
    }
    return { kind: manual, machineKind, source: "manual_added" };
  }
  if (machineKind !== null) {
    return { kind: machineKind, machineKind, source: "machine" };
  }
  return { kind: null, machineKind: null, source: "none" };
}

/**
 * Toggles the spoken-PII audio censorship marker (beep/mute at export) for one
 * segment: adds it when absent, removes it when present. Returns the new id
 * list plus whether the marker was armed (`added: true`) or cleared.
 */
export function toggleSpokenPiiMarker(
  beepedIds: readonly string[],
  segmentId: string
): { beepedIds: string[]; added: boolean } {
  const next = new Set(beepedIds);
  let added: boolean;
  if (next.has(segmentId)) {
    next.delete(segmentId);
    added = false;
  } else {
    next.add(segmentId);
    added = true;
  }
  return { beepedIds: Array.from(next), added };
}

/**
 * Carries a split line's PII marks over to its new right half: the half that
 * receives the fresh id inherits the beep/mute arm when the original line was
 * armed, plus any manual Spoken PII override (a reclassification *or* a false
 * positive dismissal) the original carried. Splitting an armed line must never
 * quietly disarm the half the sensitive word landed on — the zero-leak bias is
 * to keep both halves redacted and let the user disarm the half that plainly
 * holds no PII. Pure: the inputs are never mutated, and when there is nothing
 * to carry the same `overrides` object is returned so callers can skip the
 * state write entirely.
 */
export function carryPiiMarksOnSplit(
  originalId: string,
  newId: string,
  beepedIds: readonly string[],
  overrides: Readonly<Record<string, string | null>>
): {
  beepedIds: string[];
  overrides: Record<string, string | null>;
  beepArmCopied: boolean;
  overrideCopied: boolean;
} {
  const nextBeep = new Set(beepedIds);
  const beepArmCopied = nextBeep.has(originalId) && !nextBeep.has(newId);
  if (beepArmCopied) {
    nextBeep.add(newId);
  }
  const originalHasOverride = Object.prototype.hasOwnProperty.call(
    overrides,
    originalId
  );
  const overrideCopied =
    originalHasOverride && !Object.prototype.hasOwnProperty.call(overrides, newId);
  const nextOverrides: Record<string, string | null> = overrideCopied
    ? { ...overrides }
    : overrides;
  if (overrideCopied) {
    nextOverrides[newId] = overrides[originalId] ?? null;
  }
  return {
    beepedIds: Array.from(nextBeep),
    overrides: nextOverrides,
    beepArmCopied,
    overrideCopied,
  };
}

/**
 * Lists the subtitle lines that still speak PII aloud: every segment carrying a
 * Spoken PII label (machine detected or manually flagged) whose audio redaction
 * is not armed yet, in transcript order. Detection surfaces sensitive lines long
 * after transcription (a detector flipped on in Settings, a missed line flagged
 * by hand), and arming them one `B` press per row does not scale — this feeds the
 * one-click "Beep all" affordance in the Subtitles inspector and command palette.
 *
 * Dismissed false positives (`override === null`) never appear, and the returned
 * array is always a fresh copy: the caller owns the merge into its armed set.
 */
export function collectUnarmedSpokenPii(
  segments: readonly TranscriptSegment[],
  overrides: Record<string, string | null>,
  beepedIds: readonly string[],
  options?: SpokenPiiDetectOptions
): string[] {
  const armed = new Set(beepedIds);
  const pending: string[] = [];
  for (const seg of segments) {
    if (armed.has(seg.id)) continue;
    if (resolveSpokenPii(seg.id, seg.text, overrides, options).kind === null) {
      continue;
    }
    pending.push(seg.id);
  }
  return pending;
}

/**
 * Lists the subtitle lines that are armed for audio redaction AND still speak
 * PII aloud (machine-detected or manually flagged, never dismissed false
 * positives), in transcript order — the exact mirror of
 * `collectUnarmedSpokenPii`. It feeds the one-click "Disarm all" affordance in
 * the Subtitles inspector and command palette so a "Beep all" sweep can be
 * reversed in a single undoable step, while deliberate manual beeps on lines
 * that no longer speak PII stay armed.
 */
export function collectArmedSpokenPii(
  segments: readonly TranscriptSegment[],
  overrides: Record<string, string | null>,
  beepedIds: readonly string[],
  options?: SpokenPiiDetectOptions
): string[] {
  const armed = new Set(beepedIds);
  const pending: string[] = [];
  for (const seg of segments) {
    if (!armed.has(seg.id)) continue;
    if (resolveSpokenPii(seg.id, seg.text, overrides, options).kind === null) {
      continue;
    }
    pending.push(seg.id);
  }
  return pending;
}

/**
 * Builds the FFmpeg censor windows for every armed subtitle line: armed cues
 * whose effective Spoken PII label is purely machine-detected narrow to the
 * words the matched spans actually occupy (via [`narrowBeepWindowToPiiWords`]),
 * and every other armed cue keeps its whole-cue window. Cues with a manual
 * override never narrow:
 *
 *  - **manual_added** — the words the user flagged are exactly the words
 *    [`detectSpokenPiiSpans`] cannot know about (a name, an address), so a
 *    narrowed machine-span window would beep the phone number while the
 *    manually flagged word speaks on un-beeped — the Pillar-3 zero-leak
 *    promise broken by the very label the user added;
 *  - **manual_dismissed** — a deliberate manual beep on a line the user
 *    considers non-PII has no trustworthy span set at all, so the safe
 *    reading of "beep this line" is the whole cue.
 *
 * Segments without an arming marker, and zero-length cues (`end_ms <=
 * start_ms`, which nothing can beep), are skipped; ranges come back sorted by
 * start time. The ±150 ms zero-leak padding still grows every window at the
 * export choke point either way.
 */
export function buildAudioRedactionRanges(
  segments: readonly TranscriptSegment[],
  beepedIds: readonly string[],
  overrides: Record<string, string | null>,
  mode: AudioRedactMode,
  options?: SpokenPiiDetectOptions
): AudioRedactRange[] {
  const armed = new Set(beepedIds);
  return segments
    .filter((s) => armed.has(s.id) && s.end_ms > s.start_ms)
    .map((s) => {
      const source = resolveSpokenPii(s.id, s.text, overrides, options).source;
      const narrowed =
        source === "machine"
          ? narrowBeepWindowToPiiWords(s, detectSpokenPiiSpans(s.text, options))
          : null;
      const start = narrowed ? narrowed.start_ms : s.start_ms;
      const end = narrowed ? narrowed.end_ms : s.end_ms;
      return { start_ms: start, end_ms: end, mode };
    })
    .sort((a, b) => a.start_ms - b.start_ms);
}

/**
 * Finds the nearest subtitle line that still speaks PII aloud (`P` / `⇧P`, or the
 * palette's "Jump to next/previous spoken-PII flag"): the flagged cue that starts
 * strictly after the playhead and is nearest to it in time (`direction: 1`), or
 * the one that ends at or before the playhead and is latest in time
 * (`direction: -1`). Both directions select by timing, never by list position:
 * a subtitle-line reorder (`moveTranscriptSegment`) keeps a moved line's own
 * timings, so list order and time order are independent after an Alt+↑/↓ move,
 * and forward navigation must not leap over a closer line just because a
 * farther one leads the array — the same sort-by-start-time scan
 * `findAdjacentShieldTrack` applies on the Shield side. Ties on start time
 * resolve to the line that leads the list, keeping the walk deterministic.
 * A cue the playhead is currently inside is never returned by `next`, so
 * repeated presses sweep forward past it instead of re-selecting it; `prev`
 * skips a cue that is still sounding at the playhead. Only lines carrying an
 * effective Spoken PII label count — dismissed false
 * positives (`override === null`) and unflagged lines are skipped, whether the
 * redaction is armed or not, because reviewing an armed line is as much a part
 * of the pass as arming it. Returns `null` when no flagged line remains in that
 * direction (no wrap: the transport stops and says so instead of looping).
 */
export function findAdjacentSpokenPiiSegment(
  segments: readonly TranscriptSegment[],
  overrides: Record<string, string | null>,
  fromMs: number,
  direction: 1 | -1,
  options?: SpokenPiiDetectOptions
): TranscriptSegment | null {
  const flagged = segments.filter(
    (seg) => resolveSpokenPii(seg.id, seg.text, overrides, options).kind !== null
  );
  if (direction >= 0) {
    // Nearest in TIME, not first in the array: after a reorder the list leads
    // with lines whose timings sit anywhere on the timeline.
    let next: TranscriptSegment | null = null;
    for (const seg of flagged) {
      if (seg.start_ms <= fromMs) continue;
      if (next === null || seg.start_ms < next.start_ms) next = seg;
    }
    return next;
  }
  let best: TranscriptSegment | null = null;
  for (const seg of flagged) {
    if (seg.end_ms > fromMs) continue;
    if (best === null || seg.start_ms > best.start_ms) best = seg;
  }
  return best;
}

/**
 * Armor markers of a PEM-style block, matched case-insensitively against a lowercased haystack.
 */
const ARMOR_BEGIN = "-----begin";
const ARMOR_END = "-----end";
const ARMOR_MARK = "-----";

/**
 * Assignment keys whose plaintext values count as secret leaks. Mirrors
 * `tinycut_sync_client::CREDENTIAL_KEYS` (and the screen-recording classifier) so every
 * scrubber agrees on what counts as a credential.
 */
const CREDENTIAL_KEYS = [
  "password",
  "passwd",
  "passphrase",
  "pwd",
  "secret",
  "secret_key",
  "client_secret",
  "api_key",
  "apikey",
  "access_key",
  "access_token",
  "auth_token",
  "refresh_token",
  "private_key",
];

/** ASCII-only lowercase: unlike `String#toLowerCase` it never changes the string length. */
function lowerAscii(value: string): string {
  return value.replace(/[A-Z]/g, (c) => c.toLowerCase());
}

/** `true` when `rest` holds a line of base64 key material, the signature of a real key body. */
function hasWrappedBase64Body(rest: string): boolean {
  return rest.split("\n").some((line) => {
    const trimmed = line.trim();
    return trimmed.length >= 24 && /^[A-Za-z0-9+/=]+$/.test(trimmed);
  });
}

/**
 * Collapses every PEM private-key block into one `[REDACTED_KEY]` marker, including blocks whose
 * `END` marker was clipped off. Mirrors `tinycut_sync_client::redact_armored_private_keys`.
 */
function redactArmoredPrivateKeys(input: string): string {
  const lower = lowerAscii(input);
  let out = "";
  let cursor = 0;

  for (;;) {
    const rel = lower.indexOf(ARMOR_BEGIN, cursor);
    if (rel < 0) break;
    const labelAt = rel + ARMOR_BEGIN.length;
    const closeRel = lower.indexOf(ARMOR_MARK, labelAt);
    if (closeRel < 0) {
      // A clipped `-----BEGIN` marker: drop the tail rather than risk leaking key material.
      return out + input.slice(cursor, rel);
    }
    const markerEnd = closeRel + ARMOR_MARK.length;
    if (!lower.slice(labelAt, closeRel).includes("private")) {
      out += input.slice(cursor, markerEnd);
      cursor = markerEnd;
      continue;
    }

    let blockEnd: number;
    const endRel = lower.indexOf(ARMOR_END, closeRel);
    if (endRel >= 0) {
      const keywordEnd = endRel + ARMOR_END.length;
      const markRel = lower.indexOf(ARMOR_MARK, keywordEnd);
      blockEnd = markRel < 0 ? input.length : markRel + ARMOR_MARK.length;
    } else {
      blockEnd = hasWrappedBase64Body(input.slice(markerEnd)) ? input.length : markerEnd;
    }

    out += input.slice(cursor, rel) + "[REDACTED_KEY]";
    cursor = blockEnd;
  }

  return out + input.slice(cursor);
}

/** Known top-level domains a spoken email may end with; mirrors the Rust scrubber's `SPOKEN_EMAIL_TLDS`. */
const SPOKEN_EMAIL_TLDS: ReadonlySet<string> = new Set(
  EMAIL_TLD_ALTERNATIVES.split("|")
);

/** Splits `_+(at|dot)_+` runs onto word boundaries, as the Rust scrubber's normalizer does. */
function normalizeSpokenEmailUnderscores(input: string): string {
  return input.replace(/_+(at|dot)_+/gi, (_match, word: string) => ` ${word.toLowerCase()} `);
}

/** `true` when `token` is a piece of a spoken email's local part (mirrors the Rust scrubber). */
function isSpokenEmailLocalPart(token: string): boolean {
  const trimmed = trimTokenDelimiters(token);
  return trimmed.length > 0 && /^[A-Za-z0-9._%+-]+$/.test(trimmed);
}

/** `true` when `token` is a spoken domain label: alphanumeric edges, hyphens allowed inside. */
function isSpokenEmailDomainLabel(token: string): boolean {
  return /^[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?$/.test(trimTokenDelimiters(token));
}

/**
 * `true` when `token` is a domain already written in dotted form ("gmail.com", "tinycut.co.uk") —
 * the written equivalent of the spoken `label dot tld` shape, mirroring the Rust scrubber's
 * `is_dotted_email_domain`. Every segment before the last must be a valid domain label and the
 * final segment must be a known TLD, so versions ("1.2"), decimals ("3.14") and bare words never
 * qualify.
 */
function isDottedEmailDomain(token: string): boolean {
  const segments = trimTokenDelimiters(token).split(".");
  if (segments.length < 2) return false;
  for (let s = 0; s < segments.length - 1; s += 1) {
    if (!isSpokenEmailDomainLabel(segments[s])) return false;
  }
  return SPOKEN_EMAIL_TLDS.has(trimTokenDelimiters(segments[segments.length - 1]).toLowerCase());
}

function isSpokenKeyword(token: string, word: string): boolean {
  return trimTokenDelimiters(token).toLowerCase() === word;
}

/**
 * Scans a spoken-email run starting at `tokens[start]` — `<local part> (dot <part>)* at <domain>
 * (dot <known TLD>)+` — and returns the index just past the run, mirroring
 * `scan_spoken_email_run` in `tinycut_sync_client`. The domain may also arrive already written
 * with dots ("john dot doe at gmail.com"), in which case the known TLD is its final segment. The
 * trailing TLD group is mandatory, so ordinary sentences never match.
 */
function scanSpokenEmailRun(tokens: readonly string[], start: number): number | null {
  let i = start;
  if (!isSpokenEmailLocalPart(tokens[i] ?? "")) return null;
  i += 1;
  while (isSpokenKeyword(tokens[i] ?? "", "dot")) {
    if (isSpokenEmailLocalPart(tokens[i + 1] ?? "")) {
      i += 2;
    } else {
      break;
    }
  }
  if (!isSpokenKeyword(tokens[i] ?? "", "at")) return null;
  i += 1;
  let tldGroups = 0;
  if (isDottedEmailDomain(tokens[i] ?? "")) {
    // Written dotted form ("gmail.com", "tinycut.co.uk"): the known TLD is the final segment, so
    // the single token is the whole domain and satisfies the mandatory TLD group in one step.
    i += 1;
    tldGroups = 1;
  } else {
    if (!isSpokenEmailDomainLabel(tokens[i] ?? "")) return null;
    i += 1;
    while (isSpokenKeyword(tokens[i] ?? "", "dot")) {
      const next = tokens[i + 1] ?? "";
      if (SPOKEN_EMAIL_TLDS.has(trimTokenDelimiters(next).toLowerCase())) {
        i += 2;
        tldGroups += 1;
      } else {
        break;
      }
    }
  }
  return tldGroups > 0 ? i : null;
}

/** Detects compact JWTs (`eyJ….eyJ….signature`); mirrors the Rust scrubber. */
function isJwtToken(trimmed: string): boolean {
  const parts = trimmed.split(".");
  if (parts.length !== 3 || !parts[0].startsWith("eyJ")) return false;
  return parts.every((part) => part.length >= 4 && /^[A-Za-z0-9_-]+$/.test(part));
}

/** `true` when a `scheme://…` URL carries `user:password@` userinfo in its authority. */
function hasUrlUserinfoPassword(lower: string): boolean {
  let from = 0;
  for (;;) {
    const rel = lower.indexOf("://", from);
    if (rel < 0) return false;
    const authority = lower.slice(rel + 3).split(/[/?#\s]/)[0];
    const at = authority.indexOf("@");
    if (at > 0 && authority.slice(0, at).includes(":")) return true;
    from = rel + 3;
  }
}

/** `true` when a credential value is only mask characters (an already-redacted field). */
function isMaskedPlaceholder(value: string): boolean {
  return value.length > 0 && /^[*•xX.\-_]+$/.test(value);
}

/**
 * `true` when `token` is shaped like a base64 armor body — the payload of a PEM
 * `-----BEGIN CERTIFICATE-----` / `PUBLIC KEY` block that
 * `redactArmoredPrivateKeys` deliberately preserves. Such a body is alphanumeric
 * base64 (at least 24 chars, mixing letters with digits, because 10 of the 64 base64
 * characters are digits) and must never be collapsed to `[REDACTED_NUMBER]` by the bare
 * digit rule below, or a digit-dense certificate would be destroyed. Pure-digit runs
 * (phone, card, CCCD numbers) contain no letter and are still scrubbed; the 24-char floor
 * matches `has_wrapped_base64_body` on the Rust side so the two scrubbers stay in parity.
 */
function isBase64ArmorBody(token: string): boolean {
  if (token.length < 24) return false;
  if (!/^[A-Za-z0-9+/=]+$/.test(token)) return false;
  return /[A-Za-z]/.test(token);
}

/**
 * Client-side mirror of `tinycut_sync_client::scrub_pii` used for browser preview mode
 * and UI transparency previews. Rust backend always runs `scrub_pii` independently.
 * Redacts emails, URLs, credential-bearing connection strings, API key prefixes, PEM
 * private-key blocks, compact JWTs, plaintext credential assignments, long digit runs, and
 * numbers dictated digit by digit ("zero nine one two triple four …").
 */
export function scrubPiiLocal(input: string): string {
  const trimDelims = (tok: string) => trimTokenDelimiters(tok);
  const isNumericSeq = (tok: string) => {
    const t = trimDelims(tok);
    if (!t || !/^[0-9.\-+()]+$/.test(t)) return false;
    return /\d/.test(t);
  };
  /** Returns the canonical key when `token` is a `password`-style label introducing a value. */
  const credentialLabel = (token: string, next: string | undefined) => {
    const bare = lowerAscii(trimDelims(token));
    if (!CREDENTIAL_KEYS.includes(bare)) return null;
    const raw = token.replace(/\s+$/, "");
    const carriesSeparator = raw.endsWith(":") || raw.endsWith("=");
    return carriesSeparator || next === "=" ? bare : null;
  };
  /** `true` when a credential token holds a real (non-masked) secret value. */
  const isPlaintextCredentialValue = (token: string) => {
    const trimmed = trimDelims(token);
    return (
      trimmed.length > 0 &&
      !trimmed.startsWith("[REDACTED") &&
      [...trimmed].length >= 4 &&
      !isMaskedPlaceholder(trimmed)
    );
  };
  const scrubVal = (trimmed: string): string | null => {
    const lower = trimmed.toLowerCase();
    if (lower.includes("://") && hasUrlUserinfoPassword(lower)) {
      return "[REDACTED_URL]";
    }
    if (
      lower.startsWith("http://") ||
      lower.startsWith("https://") ||
      lower.includes("](http://") ||
      lower.includes("](https://")
    ) {
      return "[REDACTED_URL]";
    }
    if (isJwtToken(trimmed)) {
      return "[REDACTED_TOKEN]";
    }
    if (trimmed.includes("@") && trimmed.includes(".")) {
      return "[REDACTED_EMAIL]";
    }
    if (
      (lower.startsWith("sk-") && trimmed.length >= 12) ||
      lower.startsWith("sk_live_") ||
      lower.startsWith("rk_live_") ||
      lower.startsWith("pk_live_") ||
      lower.startsWith("ghp_") ||
      lower.startsWith("gho_") ||
      lower.startsWith("ghu_") ||
      lower.startsWith("ghs_") ||
      lower.startsWith("ghr_") ||
      lower.startsWith("github_pat_") ||
      // `aiza`/`akia` collide with ordinary words; the on-screen classifier only
      // counts them as keys at 16+ characters (a real AWS key id is 20, a Google
      // API key is 39), so the scrubber must agree or it destroys words the
      // classifier leaves alone.
      (lower.startsWith("aiza") && trimmed.length >= 16) ||
      (lower.startsWith("akia") && trimmed.length >= 16) ||
      lower.startsWith("xoxb-") ||
      lower.startsWith("xoxp-") ||
      lower.startsWith("xoxa-") ||
      lower.startsWith("xoxr-") ||
      lower.startsWith("xoxs-") ||
      lower.startsWith("xapp-") ||
      // `hf_` alone is too common in ordinary identifiers; only real-length tokens count.
      (lower.startsWith("hf_") && trimmed.length >= 20)
    ) {
      return "[REDACTED_KEY]";
    }
    const digits = (trimmed.match(/\d/g) ?? []).length;
    // A long digit run is a phone / card / CCCD number — EXCEPT when the token is a base64
    // armor body. `redactArmoredPrivateKeys` preserves certificates and public keys, but 10 of
    // the 64 base64 characters are digits, so a realistic wrapped body routinely carries 9+ of
    // them; without this guard the scrubber would collapse a preserved certificate body to
    // `[REDACTED_NUMBER]` and destroy the very block it meant to keep.
    if (digits >= 9 && !isBase64ArmorBody(trimmed)) {
      return "[REDACTED_NUMBER]";
    }
    return null;
  };

  // Private-key bodies are multi-line base64, which whitespace tokenization would otherwise
  // scatter onto one line and lose the `BEGIN`/`END` markers, so they are collapsed first.
  // Underscore-joined spoken email runs (`john_doe_at_gmail_dot_com`) are split onto word
  // boundaries so the spoken-email scan sees the same tokens the detector normalizes.
  const armoredInput = normalizeSpokenEmailUnderscores(redactArmoredPrivateKeys(input));
  const tokens =
    armoredInput.trim().length > 0 ? armoredInput.trim().split(/\s+/) : [];
  const out: string[] = [];
  let i = 0;
  while (i < tokens.length) {
    // `password: hunter2` and `password = hunter2` arrive as several whitespace tokens, so the
    // label and its value are paired here before either half is scrubbed on its own.
    const label = credentialLabel(tokens[i], tokens[i + 1]);
    if (label !== null) {
      let valueAt = i + 1;
      if (tokens[valueAt] === "=") valueAt += 1;
      const value = tokens[valueAt];
      if (value !== undefined && isPlaintextCredentialValue(value)) {
        out.push(`${label}=[REDACTED_KEY]`);
        i = valueAt + 1;
        continue;
      }
    }

    // An email read word by word ("john dot doe at gmail dot com", or the underscore-joined run
    // some ASR engines emit) collapses to one marker, mirroring the Rust scrubber.
    const emailRun = scanSpokenEmailRun(tokens, i);
    if (emailRun !== null) {
      out.push("[REDACTED_EMAIL]");
      i = emailRun;
      continue;
    }

    // A spoken digit-by-digit dictation ("zero nine one two triple four …", "double oh")
    // collapses to the identifier it dictates, mirroring the Rust scrubber.
    const spokenRun = scanSpokenDigitRun(tokens, i);
    if (spokenRun !== null) {
      out.push("[REDACTED_NUMBER]");
      i = spokenRun.end;
      continue;
    }

    if (isNumericSeq(tokens[i])) {
      let j = i;
      let totalDigits = 0;
      while (j < tokens.length && isNumericSeq(tokens[j])) {
        totalDigits += (tokens[j].match(/\d/g) ?? []).length;
        j++;
      }
      if (totalDigits >= 9) {
        out.push("[REDACTED_NUMBER]");
        i = j;
        continue;
      }
    }
    const tok = tokens[i];
    const trimmed = trimDelims(tok);
    const lower = trimmed.toLowerCase();
    const isUrl =
      lower.startsWith("http://") ||
      lower.startsWith("https://") ||
      lower.includes("](http://") ||
      lower.includes("](https://");
    const eqIdx = !isUrl ? trimmed.indexOf("=") : -1;
    // `eqIdx >= 0`, not `> 0`: Rust's `scrub_token` splits on the first `=` with
    // `split_once('=')`, which matches even at index 0, and its value branch
    // scrubs a secret-shaped right-hand side under *any* (including empty)
    // label. A leading `=` survives delimiter trimming (`=` is not a trimmed
    // delimiter), so a paste like `=sk-…` or `=eyJ…` reaches this path intact —
    // and both the on-screen classifier (`has_secret_token` splits on `=`) and
    // the beep detector (`\b` matches between `=` and the token) already flag
    // it. Gating on `eqIdx > 0` let those very secrets ride through as prose,
    // the exact disagreement the Rust scrubber's glued-`:` comment forbids.
    if (eqIdx >= 0) {
      const lhs = trimmed.slice(0, eqIdx);
      const rhs = trimDelims(trimmed.slice(eqIdx + 1));
      const lhsKey = lowerAscii(trimDelims(lhs));
      if (CREDENTIAL_KEYS.includes(lhsKey) && isPlaintextCredentialValue(rhs)) {
        out.push(`${lhs}=[REDACTED_KEY]`);
        i++;
        continue;
      }
      const redacted = scrubVal(rhs);
      if (redacted) {
        out.push(`${lhs}=${redacted}`);
        i++;
        continue;
      }
    }
    // Single-token `password:hunter2` / `api_key:sk-…` pairs, mirroring the
    // Rust scrubber; the marker normalizes to `key=[REDACTED_KEY]` like the
    // spaced `api_key: abc123` path, and `://` tokens stay with the URL rules.
    const colonIdx = !isUrl && !trimmed.includes("://") ? trimmed.indexOf(":") : -1;
    if (colonIdx > 0) {
      const lhs = trimmed.slice(0, colonIdx);
      const rhsRaw = trimmed.slice(colonIdx + 1);
      const lhsKey = lowerAscii(trimDelims(lhs));
      if (CREDENTIAL_KEYS.includes(lhsKey) && isPlaintextCredentialValue(rhsRaw)) {
        out.push(`${lhsKey}=[REDACTED_KEY]`);
        i++;
        continue;
      }
      // Mirror the `=` path for every other key: a glued value that is itself a
      // recognizable secret shape (JWT, email, provider token, 9+-digit identifier)
      // is scrubbed under *any* label, exactly like the Rust `scrub_pii` fallback —
      // `session:eyJ…` (glued) must never disagree with `session: eyJ…` (spaced).
      const colonRedaction = scrubVal(trimDelims(rhsRaw));
      if (colonRedaction) {
        out.push(`${lhs}=${colonRedaction}`);
        i++;
        continue;
      }
    }
    const redacted = scrubVal(trimmed);
    out.push(redacted ?? tok);
    i++;
  }
  return out.join(" ");
}

/**
 * Adjusts a `RedactionTrack`'s active keyframe span to `[nextStartFrame, nextEndFrame]`,
 * preserving interior keyframes and interpolating or clamping boundary boxes cleanly.
 */
export function adjustTrackFrameRange(
  track: RedactionTrack,
  nextStartFrame: number,
  nextEndFrame: number
): RedactionTrack {
  const kfs = [...track.keyframes].sort((a, b) => a.frame_index - b.frame_index);
  if (kfs.length === 0) return track;

  const start = Math.max(0, Math.round(nextStartFrame));
  const end = Math.max(start, Math.round(nextEndFrame));

  const sampleAt = (frame: number): { bbox: NormalizedBox; confidence: number } => {
    if (frame <= kfs[0].frame_index) {
      return { bbox: { ...kfs[0].bbox }, confidence: kfs[0].confidence };
    }
    const last = kfs[kfs.length - 1];
    if (frame >= last.frame_index) {
      return { bbox: { ...last.bbox }, confidence: last.confidence };
    }
    for (let idx = 1; idx < kfs.length; idx++) {
      const prev = kfs[idx - 1];
      const next = kfs[idx];
      if (frame <= next.frame_index) {
        if (frame === next.frame_index) {
          return { bbox: { ...next.bbox }, confidence: next.confidence };
        }
        const span = Math.max(1, next.frame_index - prev.frame_index);
        const t = (frame - prev.frame_index) / span;
        return {
          bbox: {
            x: prev.bbox.x + (next.bbox.x - prev.bbox.x) * t,
            y: prev.bbox.y + (next.bbox.y - prev.bbox.y) * t,
            w: prev.bbox.w + (next.bbox.w - prev.bbox.w) * t,
            h: prev.bbox.h + (next.bbox.h - prev.bbox.h) * t,
          },
          confidence: prev.confidence + (next.confidence - prev.confidence) * t,
        };
      }
    }
    return { bbox: { ...last.bbox }, confidence: last.confidence };
  };

  if (start === end) {
    const s = sampleAt(start);
    return {
      ...track,
      keyframes: [{ frame_index: start, bbox: s.bbox, confidence: s.confidence }],
    };
  }

  const startSample = sampleAt(start);
  const endSample = sampleAt(end);
  const interior = kfs.filter((kf) => kf.frame_index > start && kf.frame_index < end);
  return {
    ...track,
    keyframes: [
      { frame_index: start, bbox: startSample.bbox, confidence: startSample.confidence },
      ...interior,
      { frame_index: end, bbox: endSample.bbox, confidence: endSample.confidence },
    ],
  };
}

/**
 * Pointer travel (px) required before pressing a redaction track bar arms the
 * drag-to-retime gesture. Tiny hand tremor never moves a privacy track, and a
 * plain click still selects it.
 */
export const REDACTION_CLIP_DRAG_THRESHOLD_PX = 4;

export interface DragRedactionTrackResult {
  /** The shifted track (the source track is never mutated). */
  track: RedactionTrack;
  /** Frame offset actually applied after clamping to the media bounds. */
  appliedDeltaFrames: number;
  /** True when the drag stopped at t=0 or at the end of the media. */
  clamped: boolean;
  /** False when clamping pinned the track in place (no history step needed). */
  changed: boolean;
}

/**
 * Shifts a whole `RedactionTrack` by `deltaFrames`, preserving interior
 * keyframe spacing, clamped so the track can never run before t=0 or past the
 * end of the media (`totalFrames`). A track wider than the media pins to t=0
 * instead of being allowed a negative start, mirroring `dragTranscriptSegment`.
 *
 * The clamp window spans the **temporally** first/last keyframe, not the stored
 * array's ends: the keyframes are read through `orderedKeyframes`, the same
 * defensive read the Stage/Timeline interpolators use. A workspace restored out
 * of temporal order (`load_workspace_state` hands the stored rows back as-is —
 * only the import path sorts) would otherwise clamp against the wrong span and
 * push a keyframe to a negative `frame_index`, which the Rust `u64` field then
 * refuses to deserialize — making the whole workspace unsavable. Shifting the
 * ordered array also repairs the order for every downstream consumer; a sorted
 * track keeps its exact stored order.
 */
export function dragRedactionTrack(
  track: RedactionTrack,
  deltaFrames: number,
  totalFrames: number
): DragRedactionTrackResult {
  const rounded = Math.round(deltaFrames);
  // Read through the temporal-order guard before the emptiness early-out: the
  // clamp window and the shifted output below both consume the ordered array.
  const kfs = orderedKeyframes(track);
  if (kfs.length === 0 || !Number.isFinite(deltaFrames) || rounded === 0) {
    return { track, appliedDeltaFrames: 0, clamped: false, changed: false };
  }
  const first = kfs[0].frame_index;
  const last = kfs[kfs.length - 1].frame_index;
  // Shift window that keeps the first keyframe >= 0 and the last <= totalFrames.
  const lower = -first;
  let upper = totalFrames - last;
  if (upper < lower) upper = lower;
  const applied = Math.max(lower, Math.min(rounded, upper));
  const clamped = applied !== rounded;
  if (applied === 0) {
    return { track, appliedDeltaFrames: 0, clamped, changed: false };
  }
  return {
    track: {
      ...track,
      keyframes: kfs.map((kf) => ({ ...kf, frame_index: kf.frame_index + applied })),
    },
    appliedDeltaFrames: applied,
    clamped,
    changed: true,
  };
}

// ============================================================================
// Redaction Track Interpolation + Zero-Leak Padding
// ============================================================================

/**
 * Zero-Leak margin (ms) grown onto **both** ends of every spoken-PII censor window
 * before the export FFmpeg filtergraph is built, mirroring
 * `tinycut_media_engine::AUDIO_REDACT_ZERO_LEAK_PAD_MS` (kept in sync with it by
 * `cssGuards.test.ts`).
 *
 * ASR word timings hug the vowel of a digit, so beeping or muting exactly at a
 * cue's bounds can still let the leading consonant or trailing sibilant of a
 * spoken phone or card number through.
 */
export const AUDIO_REDACT_ZERO_LEAK_PAD_MS = 150;

export interface InterpolatedBox {
  raw: NormalizedBox;
  padded: NormalizedBox;
  confidence: number;
}

function clamp01(v: number): number {
  return Math.max(0, Math.min(1, v));
}

export function expandBox(
  box: NormalizedBox,
  marginRatio: number
): NormalizedBox {
  // Parity with Rust `NormalizedBox::expand` (crates/core-domain): the Zero-Leak
  // promise is that padding can only ever **grow** a privacy box. A corrupted or
  // hand-edited saved workspace can carry a negative or non-finite
  // `spatial_padding_ratio`, and corrupt keyframes can carry non-finite box
  // fields — neither the SQLite row nor `load_workspace_state` refuses them (the
  // import-file sanitizer is a different path). Without these guards a negative
  // ratio would *shrink* the preview overlay below the tracked face while the
  // export keeps the honest padded box, and NaN geometry would blank the Stage
  // canvas instead of redacting.
  const margin = Number.isFinite(marginRatio)
    ? Math.max(0, marginRatio)
    : 0;
  const x = Number.isFinite(box.x) ? box.x : 0;
  const y = Number.isFinite(box.y) ? box.y : 0;
  const w = Number.isFinite(box.w) ? Math.max(0, box.w) : 0;
  const h = Number.isFinite(box.h) ? Math.max(0, box.h) : 0;
  const dw = w * margin;
  const dh = h * margin;
  const x1 = clamp01(x - dw * 0.5);
  const y1 = clamp01(y - dh * 0.5);
  const x2 = clamp01(x + w + dw * 0.5);
  const y2 = clamp01(y + h + dh * 0.5);
  return {
    x: x1,
    y: y1,
    w: Math.max(0, x2 - x1),
    h: Math.max(0, y2 - y1),
  };
}

/**
 * The keyframes a track will be read with: normally the stored array itself, but a
 * **sorted copy** when it arrives out of temporal order.
 *
 * Rust's export path tolerates unsorted keyframes (`interpolate_boxes_for_frame` clones
 * and sorts), but the web readers binary-search the array and treat `kfs[0]`/`kfs.at(-1)`
 * as the temporally first/last keyframe. A project file imported out of order (or any
 * other hand-edited source) would otherwise draw its privacy boxes at the wrong frames —
 * or not at all on the Stage, a preview-side zero-leak — while the export stayed correct.
 * The scan is O(n) and only allocates when the array is genuinely disordered, so the
 * per-frame Stage render path pays nothing for the guard.
 */
function orderedKeyframes(track: RedactionTrack): readonly RedactionKeyframe[] {
  const kfs = track.keyframes;
  for (let i = 1; i < kfs.length; i++) {
    if (kfs[i].frame_index < kfs[i - 1].frame_index) {
      return [...kfs].sort((a, b) => a.frame_index - b.frame_index);
    }
  }
  return kfs;
}

export function trackFrameBounds(
  track: RedactionTrack,
  cfg: ShieldConfig,
  totalFrames: number
): [number, number, number, number] | null {
  const kfs = orderedKeyframes(track);
  if (kfs.length === 0) return null;
  const first = kfs[0].frame_index;
  const last = kfs[kfs.length - 1].frame_index;
  const pad = cfg.temporal_padding_frames;
  const padStart = Math.max(0, first - pad);
  const padEnd = Math.min(Math.max(totalFrames, last), last + pad);
  return [first, last, padStart, padEnd];
}

export function interpolateTrackAt(
  track: RedactionTrack,
  frameIndex: number,
  cfg: ShieldConfig
): InterpolatedBox | null {
  const kfs = orderedKeyframes(track);
  if (kfs.length === 0) return null;
  const pad = cfg.temporal_padding_frames;
  const first = kfs[0];
  const last = kfs[kfs.length - 1];

  if (frameIndex + pad < first.frame_index || frameIndex > last.frame_index + pad) {
    return null;
  }

  let raw: NormalizedBox;
  let confidence: number;

  if (frameIndex <= first.frame_index) {
    raw = first.bbox;
    confidence = first.confidence;
  } else if (frameIndex >= last.frame_index) {
    raw = last.bbox;
    confidence = last.confidence;
  } else {
    let lo = 0;
    let hi = kfs.length - 1;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (kfs[mid].frame_index < frameIndex) {
        lo = mid + 1;
      } else {
        hi = mid;
      }
    }
    if (kfs[lo].frame_index === frameIndex) {
      raw = kfs[lo].bbox;
      confidence = kfs[lo].confidence;
    } else {
      const prev = kfs[lo - 1];
      const next = kfs[lo];
      const span = Math.max(1, next.frame_index - prev.frame_index);
      const t = (frameIndex - prev.frame_index) / span;
      raw = {
        x: prev.bbox.x + (next.bbox.x - prev.bbox.x) * t,
        y: prev.bbox.y + (next.bbox.y - prev.bbox.y) * t,
        w: prev.bbox.w + (next.bbox.w - prev.bbox.w) * t,
        h: prev.bbox.h + (next.bbox.h - prev.bbox.h) * t,
      };
      confidence = prev.confidence + (next.confidence - prev.confidence) * t;
    }
  }

  return {
    raw,
    padded: expandBox(raw, cfg.spatial_padding_ratio),
    confidence,
  };
}

/** Per-track user verdict mirrored from the Studio state (`not_pii` dismissed, `whitelisted` kept unblurred). */
export type ShieldTrackVerdict = "not_pii" | "whitelisted";

/**
 * A shield track is "privacy-flagged" while the user has neither dismissed it
 * as a false positive (`not_pii`) nor whitelisted the face to stay unblurred —
 * both are deliberate decisions the bulk actions must never silently override.
 */
function isShieldTrackPrivacyFlagged(
  track: RedactionTrack,
  verdicts: Readonly<Record<number, ShieldTrackVerdict>>
): boolean {
  return verdicts[track.track_id] !== "not_pii" && !track.whitelisted;
}

/**
 * Lists the shield tracks that are still privacy-flagged but not currently
 * blurred — every non-whitelisted, non-dismissed track whose blur is switched
 * off, in track order. Detection, a re-scan, or a manual "Enable blur" toggle
 * off leaves sensitive regions playing unblurred, and flipping each row by hand
 * does not scale; this feeds the one-click "Blur all" affordance in the Shield
 * inspector and command palette. The returned array is always a fresh copy.
 */
export function collectUnblurredShieldTracks(
  tracks: readonly RedactionTrack[],
  verdicts: Readonly<Record<number, ShieldTrackVerdict>>
): number[] {
  const pending: number[] = [];
  for (const track of tracks) {
    if (track.enabled) continue;
    if (!isShieldTrackPrivacyFlagged(track, verdicts)) continue;
    pending.push(track.track_id);
  }
  return pending;
}

/**
 * Lists the shield tracks that are actively blurring right now — enabled, not
 * whitelisted, and not dismissed as a false positive (exactly the Stage
 * "isBlurring" condition), in track order. It feeds the one-click "Disarm
 * all" bulk reversal so a "Blur all" sweep can be undone in a single
 * undoable step without touching whitelisted faces or dismissed rows.
 */
export function collectBlurredShieldTracks(
  tracks: readonly RedactionTrack[],
  verdicts: Readonly<Record<number, ShieldTrackVerdict>>
): number[] {
  const active: number[] = [];
  for (const track of tracks) {
    if (!track.enabled) continue;
    if (!isShieldTrackPrivacyFlagged(track, verdicts)) continue;
    active.push(track.track_id);
  }
  return active;
}

/** A shield track resolved into a playable jump target for the flag navigation. */
export type ShieldTrackJumpTarget = {
  track: RedactionTrack;
  startMs: number;
  endMs: number;
};

/**
 * Finds the nearest shield track that still speaks privacy (`G` / `⇧G` and the
 * command palette) — the Shield-side mirror of `findAdjacentSpokenPiiSegment`:
 * a screen recording can flash a QR code or an on-screen PII crop for a handful
 * of frames an hour in, and scrubbing the timeline hunting for the Shield lane
 * bars does not scale.
 *
 * Only tracks the user has not settled are targets: a track dismissed as
 * `not_pii` or whitelisted to stay unblurred is a deliberate decision and is
 * skipped, while a flagged track whose blur is merely switched off still counts
 * (it is exactly the unblurred-sensitive-region case worth revisiting). Tracks
 * with no keyframes are skipped, keyframe order does not matter (the min/max
 * frame index defines the span), and ties on start time resolve by track id so
 * the walk is deterministic. Forward returns the first track starting strictly
 * after `fromMs`; backward returns the latest track that has fully ended at or
 * before `fromMs`; neither direction wraps.
 */
export function findAdjacentShieldTrack(
  tracks: readonly RedactionTrack[],
  verdicts: Readonly<Record<number, ShieldTrackVerdict>>,
  fromMs: number,
  direction: 1 | -1,
  fps: number
): ShieldTrackJumpTarget | null {
  const safeFps = Number.isFinite(fps) && fps > 0 ? fps : 30;
  const candidates: ShieldTrackJumpTarget[] = [];
  for (const track of tracks) {
    if (track.keyframes.length === 0) continue;
    if (!isShieldTrackPrivacyFlagged(track, verdicts)) continue;
    let firstFrame = track.keyframes[0].frame_index;
    let lastFrame = firstFrame;
    for (const kf of track.keyframes) {
      if (kf.frame_index < firstFrame) firstFrame = kf.frame_index;
      if (kf.frame_index > lastFrame) lastFrame = kf.frame_index;
    }
    candidates.push({
      track,
      startMs: frameToMs(firstFrame, safeFps),
      endMs: frameToMs(lastFrame, safeFps),
    });
  }
  candidates.sort(
    (a, b) => a.startMs - b.startMs || a.track.track_id - b.track.track_id
  );
  if (direction >= 0) {
    for (const candidate of candidates) {
      if (candidate.startMs > fromMs) return candidate;
    }
    return null;
  }
  let best: ShieldTrackJumpTarget | null = null;
  for (const candidate of candidates) {
    if (candidate.endMs > fromMs) continue;
    if (best === null || candidate.startMs > best.startMs) best = candidate;
  }
  return best;
}

// ============================================================================
// Client-side Multi-Format Export Previewer (mirrors export-engine)
// ============================================================================

function formatSrtTs(ms: number): string {
  const safe = Math.max(0, Math.floor(ms));
  const h = Math.floor(safe / 3_600_000);
  let rem = safe % 3_600_000;
  const m = Math.floor(rem / 60_000);
  rem %= 60_000;
  const s = Math.floor(rem / 1_000);
  const mi = rem % 1_000;
  return `${pad2(h)}:${pad2(m)}:${pad2(s)},${pad3(mi)}`;
}

function formatAssTsFromCs(totalCs: number): string {
  // ASS timestamps have 1/100-second resolution (the format's native unit).
  const safe = Math.max(0, Math.floor(totalCs));
  const h = Math.floor(safe / 360_000);
  let rem = safe % 360_000;
  const m = Math.floor(rem / 6_000);
  rem %= 6_000;
  const s = Math.floor(rem / 100);
  const cs = rem % 100;
  return `${h}:${pad2(m)}:${pad2(s)}.${pad2(cs)}`;
}

/**
 * Escapes the five XML metacharacters and drops every code point the XML 1.0
 * `Char` production cannot carry — parity with Rust `escape_xml`. Escaping
 * alone let the C0 controls (NUL, BEL, VT, FF, ESC — from an ANSI paste, a
 * corrupted file, or a hand-edited project) and the XML noncharacters
 * through raw, so one invisible byte made the whole FCPXML/Premiere document
 * ill-formed for xmllint ("PCDATA invalid Char value"), Final Cut Pro, and
 * Premiere. Tab/LF/CR, DEL, the C1 controls, and all legal Unicode survive.
 */
function escapeXml(input: string): string {
  let out = "";
  for (const ch of input) {
    switch (ch) {
      case "&":
        out += "&amp;";
        break;
      case "<":
        out += "&lt;";
        break;
      case ">":
        out += "&gt;";
        break;
      case '"':
        out += "&quot;";
        break;
      case "'":
        out += "&apos;";
        break;
      case "\t":
      case "\n":
      case "\r":
        out += ch;
        break;
      default:
        if (xmlCharIsLegal(ch)) out += ch;
    }
  }
  return out;
}

/**
 * Whether `ch` is inside the XML 1.0 `Char` production (noncharacters
 * excluded). Parity twin: the Rust `xml_char_is_legal` in `export-engine`.
 */
function xmlCharIsLegal(ch: string): boolean {
  const u = ch.codePointAt(0) ?? 0;
  const inRange =
    (u >= 0x20 && u <= 0xd7ff) ||
    (u >= 0xe000 && u <= 0xfffd) ||
    (u >= 0x10000 && u <= 0x10ffff);
  return inRange && (u & 0xfffe) !== 0xfffe && !(u >= 0xfdd0 && u <= 0xfdef);
}

function wrapChars(text: string, maxChars: number): string {
  if (maxChars <= 0 || Array.from(text).length <= maxChars) {
    return text;
  }
  const lines: string[] = [];
  let current = "";
  for (const word of text.split(/\s+/)) {
    if (!word) continue;
    const nextLen = current
      ? Array.from(current).length + 1 + Array.from(word).length
      : Array.from(word).length;
    if (nextLen > maxChars && current) {
      lines.push(current);
      current = word;
    } else {
      current = current ? `${current} ${word}` : word;
    }
  }
  if (current) lines.push(current);
  return lines.join("\n");
}

/**
 * Export formats whose renderer already prints the cue's `speaker` field
 * natively (ASS `Name`, plain-text/Markdown `Speaker:` label, WebVTT `<v>`
 * voice span, CSV/JSON `speaker` column). For these formats the "Include
 * speaker label" option must NOT also bake `[Speaker] ` into the cue text,
 * or the label appears twice (`[00:00:01] Host: [Host] …`, `<v Host>[Host] …`).
 */
export function formatHasNativeSpeaker(format: string): boolean {
  return (
    format === "ass" ||
    format === "txt" ||
    format === "markdown" ||
    format === "vtt" ||
    format === "csv" ||
    format === "json"
  );
}

export function prepareExportTranscript(
  transcript: Transcript,
  stripFillers: boolean,
  includeSpeaker: boolean,
  maxCharsPerLine: number,
  format: string = "srt"
): Transcript {
  // Formats without a native speaker field (SRT, EDL, FCPXML, Premiere XML)
  // get the `[Speaker] ` prefix baked into the cue text; native-speaker
  // formats keep the speaker on the segment and let their renderer label it,
  // so the toggle never double-labels a line.
  const bakeSpeaker = includeSpeaker && !formatHasNativeSpeaker(format);
  return {
    ...transcript,
    segments: transcript.segments.map((seg) => {
      let txt = stripFillers ? stripFillersText(seg.text) : seg.text.trim();
      txt = wrapChars(txt, maxCharsPerLine);
      if (bakeSpeaker && seg.speaker && seg.speaker.trim().length > 0) {
        txt = `[${seg.speaker}] ${txt}`;
      }
      return { ...seg, text: txt };
    }),
  };
}

/**
 * Resolves how the Smart Auto-Cut export renders one media file: a file with a video stream
 * exports a jump-cut MP4, while an audio-only file (podcast, voice memo) exports a jump-cut
 * M4A with the same keep ranges and spoken-PII censor. Pure so the export sheet and its tests
 * can never disagree about which pipeline an audio-only file takes.
 */
export function smartCutExportPlan(
  mediaWidth: number,
  mediaHeight: number
): { kind: "audio" | "video"; extension: "m4a" | "mp4" } {
  return mediaWidth > 0 && mediaHeight > 0
    ? { kind: "video", extension: "mp4" }
    : { kind: "audio", extension: "m4a" };
}

/** Characters that Windows, macOS, and Linux filesystems treat as unsafe inside a filename. */
const FILENAME_UNSAFE_RE = /[\\/:*?"<>|\u0000-\u001f]/g;

/** Longest title segment kept when sanitizing an export filename (bytes on disk allow ~255 per segment). */
export const MAX_FILE_TITLE_CHARS = 100;

/**
 * Sanitizes a project title for use inside export filenames (subtitles, redacted video,
 * alpha mask, smart cut). Replaces OS-reserved characters and control characters with
 * `-`, collapses runs of dashes (including whitespace-flanked ones), trims leading/trailing
 * dots, spaces, and dashes, caps the length, and falls back to `untitled` when nothing
 * survives — so titles like `vlog: day 1/2 "final"` never break save paths or downloads.
 */
export function sanitizeFileTitle(title: string): string {
  const cleaned = title
    .replace(FILENAME_UNSAFE_RE, "-")
    .replace(/\s*-\s*/g, "-")
    .replace(/-{2,}/g, "-")
    .replace(/^[\s.\-]+/, "")
    .replace(/[\s.\-]+$/, "");
  const capped =
    cleaned.length > MAX_FILE_TITLE_CHARS
      ? cleaned.slice(0, MAX_FILE_TITLE_CHARS).replace(/[\s.\-]+$/, "")
      : cleaned;
  return capped.length > 0 ? capped : "untitled";
}

/** Longest project title kept when renaming; longer input is capped. */
export const MAX_PROJECT_TITLE_CHARS = 120;

/**
 * Normalizes a project title typed in the rename flow: strips surrounding
 * whitespace, collapses inner runs of whitespace to single spaces, and caps
 * the length at `MAX_PROJECT_TITLE_CHARS`. When nothing survives trimming the
 * current title is kept, so a rename can never blank out the name the export
 * filenames are derived from.
 */
export function normalizeProjectTitle(raw: string, fallback: string): string {
  const collapsed = raw.replace(/\s+/g, " ").trim();
  if (collapsed.length === 0) return fallback;
  if (collapsed.length <= MAX_PROJECT_TITLE_CHARS) return collapsed;
  return collapsed.slice(0, MAX_PROJECT_TITLE_CHARS).replace(/[\s\-]+$/, "");
}

/**
 * Puts a just-deleted project back into the recent-projects list at the
 * position it held before the delete, so a one-click Restore returns the list
 * to (close to) how it was. The index is clamped into the current list, and a
 * project whose id is already present — reopened through its media path while
 * the toast was still up, say — is never duplicated: the list comes back
 * unchanged instead.
 */
export function restoreProjectIntoRecent(
  recents: readonly Project[],
  removed: Project,
  originalIndex: number
): Project[] {
  if (recents.some((p) => p.id === removed.id)) return [...recents];
  const next = [...recents];
  const idx = Number.isFinite(originalIndex)
    ? Math.max(0, Math.min(Math.trunc(originalIndex), next.length))
    : 0;
  next.splice(idx, 0, removed);
  return next;
}

/**
 * Derives a duplicate title for `sourceTitle` that is unique against
 * `existingTitles`: `"<title> (copy)"`, then `"<title> (copy 2)"`,
 * `"<title> (copy 3)"`, … The base is truncated so the suffix always survives
 * intact (different copy numbers stay different strings), and the result never
 * exceeds `MAX_PROJECT_TITLE_CHARS` — mirroring the store-side rule so the web
 * preview fallback and the SQLite duplicate agree on the name.
 */
export function copyTitleFor(
  sourceTitle: string,
  existingTitles: readonly string[]
): string {
  const trimmed = sourceTitle.trim();
  const base = trimmed.length > 0 ? trimmed : "untitled";
  const cap = MAX_PROJECT_TITLE_CHARS;
  const candidate = (n: number): string => {
    const suffix = n === 1 ? " (copy)" : ` (copy ${n})`;
    const head = base
      .slice(0, Math.max(0, cap - suffix.length))
      .replace(/\s+$/, "");
    return `${head}${suffix}`;
  };
  let n = 1;
  while (existingTitles.includes(candidate(n))) n += 1;
  return candidate(n);
}

/**
 * Puts a freshly duplicated project into the recent-projects list directly
 * below its source row, so the copy is one click away from what it was taken
 * from. Shared by the Tauri path (the authoritative copy returned by the
 * store) and the web-preview fallback (a local copy). A stale row with the
 * same id as the duplicate — a double-clicked button, say — is replaced rather
 * than duplicated, and a source that left the list falls back to the front
 * instead of dropping the copy.
 */
export function insertDuplicateIntoRecent(
  recents: readonly Project[],
  source: Project,
  duplicate: Project
): Project[] {
  const next = recents.filter((p) => p.id !== duplicate.id);
  const idx = next.findIndex((p) => p.id === source.id);
  if (idx < 0) return [duplicate, ...next];
  next.splice(idx + 1, 0, duplicate);
  return next;
}

/** Converts `#RRGGBB` / `#RGB` to ASS `&HAABBGGRR`, falling back to opaque black. */
export function hexToAssColor(raw: string): string {
  const hex = raw
    .trim()
    .replace(/^#/, "")
    .toUpperCase();
  const full =
    /^[0-9a-fA-F]{6}$/.test(hex)
      ? hex
      : /^[0-9a-fA-F]{3}$/.test(hex)
        ? hex
            .split("")
            .map((c) => c + c)
            .join("")
        : "000000";
  const r = full.slice(0, 2);
  const g = full.slice(2, 4);
  const b = full.slice(4, 6);
  return `&H00${b}${g}${r}`;
}

/**
 * Normalizes `#RGB` / `#RRGGBB` (case-insensitive, optional leading `#`s) into
 * uppercase `#RRGGBB`, or `null` when the value is not a valid hex color.
 *
 * Parity with Rust `normalize_hex_color` in core-domain: the byte-for-byte
 * ASS file writer runs every color through that normalizer (falling back to
 * the default palette on `None`) before translating it, so the preview has to
 * apply the same rule — otherwise a malformed picker value renders black in
 * the preview while the written file uses the default white.
 */
export function normalizeHexColor(raw: string): string | null {
  const trimmed = raw.trim().replace(/^#+/, "");
  if (!/^[0-9A-Fa-f]+$/.test(trimmed)) return null;
  if (trimmed.length !== 3 && trimmed.length !== 6) return null;
  const expanded =
    trimmed.length === 3
      ? trimmed
          .split("")
          .map((c) => c + c)
          .join("")
      : trimmed;
  return `#${expanded.toUpperCase()}`;
}

/**
 * Sanitizes an ASS `Style:` font name exactly like the Rust file writer.
 *
 * Parity with `SubtitleStyle::sanitized()` + `export_ass_with_style`:
 * strip Unicode control characters (Rust `char::is_control` = `\p{Cc}`),
 * cap at 64 *code points* (Rust `take(64)` on chars, not UTF-16 units — an
 * emoji must not be sliced into a lone surrogate), trim, and fall back to
 * `Inter` when nothing usable remains. Only then are the ASS-reserved
 * delimiters `,` `{` `}` swapped for spaces — with no run collapsing, so
 * `"Bold, Font"` keeps the double space the written file carries.
 */
export function sanitizeAssFontName(raw: string): string {
  const capped = Array.from(raw.replace(/[\p{Cc}]/gu, ""))
    .slice(0, 64)
    .join("");
  const trimmed = capped.trim();
  const name = trimmed.length > 0 ? trimmed : "Inter";
  return name.replace(/[,{}]/g, " ");
}

/** Clamps a numeric style field into the Rust `u32` clamp window, integer-safe. */
function clampAssStyleNum(value: number, min: number, max: number, fallback: number): number {
  if (!Number.isFinite(value)) return fallback;
  return Math.max(min, Math.min(max, Math.round(value)));
}

/**
 * The one speaker-label safety rule shared by the WebVTT export preview
 * (`renderExportLocal`), the WebVTT importer (`extractSubtitleVoiceSpan`), and
 * the ASS importer (`safeSpeakerLabel`). Mirrors `safe_vtt_voice` in
 * `tinycut-export-engine`: the name must be non-empty, at most 64 **code
 * points** (Rust `chars().count()`, not UTF-16 units), and free of `<`, `>`,
 * or any Unicode control character.
 *
 * The control-character test is Rust `char::is_control()` — the `\p{Cc}`
 * general category — which covers C0 (U+0000–U+001F), DEL (U+007F), **and the
 * C1 range (U+0080–U+009F)**. A hand-rolled `\u0000-\u001f\u007f` range
 * silently misses C1: a speaker carrying e.g. U+0085 (NEL) would ride along in
 * the web preview as a `<v Name>` span while the Rust file writer drops it,
 * so the preview would not match the file that gets saved on desktop.
 * `\p{Cc}` keeps the two implementations identical by construction — the same
 * pattern `sanitizeAssFontName` already uses for the ASS font name.
 */
function isSafeVoiceSpanName(name: string): boolean {
  return name.length > 0 && [...name].length <= 64 && !/[<>\p{Cc}]/u.test(name);
}

/**
 * Repairs a user-typed speaker label into the one shape every TinyCut
 * consumer can represent: the `isSafeVoiceSpanName` / Rust `safe_vtt_voice`
 * contract — non-empty, at most 64 **code points**, no `<`, `>`, or any
 * `\p{Cc}` control character.
 *
 * The Subtitles inspector's speaker editor commits whatever the user types,
 * but the WebVTT `<v Name>` span, the ASS `Name` field, and the TinyCut JSON
 * round-trip can only carry a label that passes the rule above — an over-long
 * or angle-bracket / control-character label was accepted, displayed, and
 * then silently dropped at every one of those boundaries (and nulled on
 * re-import of TinyCut's own JSON export). Clamping at the input boundary
 * means the label the editor commits is exactly the label every export and
 * importer carries. Characters that can never appear in a voice-span name are
 * stripped, the label is trimmed (Rust `str::trim` semantics via `rustTrim`,
 * so the stored label equals what `safe_vtt_voice` would emit for it), and
 * the remainder is clipped to the cap **by code point** (Rust
 * `chars().count()`, not UTF-16 units — an emoji name is clipped at 64 emoji,
 * never mid-pair). Returns `null` for empty / whitespace-only / fully-stripped
 * input, matching the importers' "no speaker" contract.
 */
export function sanitizeSpeakerLabel(raw: string): string | null {
  const cleaned = rustTrim(raw.replace(/[<>\p{Cc}]/gu, ""));
  const clipped = rustTrim([...cleaned].slice(0, 64).join(""));
  return clipped.length > 0 ? clipped : null;
}

/**
 * Longest preview the export sheet renders before collapsing the tail.
 *
 * The preview box is ~220 px tall (~10 visible rows), so a window of a few
 * hundred lines is already far more than a reader can consume, while an
 * hour-long transcript renders thousands of lines per format (SRT alone is
 * ~4 lines per cue). Keeping the DOM window small also keeps every format /
 * style / cut toggle cheap, since the whole preview is rebuilt on each one.
 */
export const EXPORT_PREVIEW_MAX_LINES = 400;

/** A bounded slice of a rendered export, plus the totals needed to label it. */
export interface ExportPreviewWindow {
  /** The lines to render (never longer than the cap). */
  lines: string[];
  /** Total lines in the rendered file, including anything collapsed. */
  totalLines: number;
  /** Lines actually handed to the DOM. */
  shownLines: number;
  /** True when `totalLines` exceeded the cap and a tail was collapsed. */
  truncated: boolean;
}

/**
 * Windows a rendered export down to a renderable preview.
 *
 * Preview-only concern: `renderExportLocal` output is written to disk / the
 * clipboard in full, so this never trims the file itself — it only decides how
 * much of it the export sheet puts in the DOM, and reports the real totals so
 * the sheet can say what it collapsed instead of silently hiding it.
 *
 * An empty render (no cues) reports zero lines rather than one blank line, and
 * a non-finite or non-positive cap falls back to the default so a bad call
 * site can never blank the preview or render unbounded lines.
 */
export function resolveExportPreviewWindow(
  text: string,
  maxLines: number = EXPORT_PREVIEW_MAX_LINES
): ExportPreviewWindow {
  const cap = Number.isFinite(maxLines)
    ? Math.max(1, Math.floor(maxLines))
    : EXPORT_PREVIEW_MAX_LINES;
  const all = text.length === 0 ? [] : text.split("\n");
  const shownLines = Math.min(all.length, cap);
  return {
    lines: all.slice(0, shownLines),
    totalLines: all.length,
    shownLines,
    truncated: all.length > shownLines,
  };
}

export function renderExportLocal(
  transcript: Transcript,
  media: MediaRef,
  format: string,
  style?: SubtitleStyle | null,
  maxCharsPerLine: number = RECOMMENDED_MAX_LINE_CHARS
): string {
  // The caption formats share one readability pass: oversized cues become
  // consecutive word-boundary captions (parity with Rust
  // `split_cues_for_readability`), so the preview always shows the file that
  // gets written on Save/Copy.
  const isCaptionFormat = format === "ass" || format === "vtt" || format === "srt";
  const readableCues = isCaptionFormat
    ? splitCuesForReadability(transcript, maxCharsPerLine)
    : [];
  switch (format) {
    case "ass": {
      const s = style ?? {
        font_name: "Inter",
        font_size: 54,
        primary_color: "#FFFFFF",
        outline_color: "#000000",
        bold: false,
        outline: 2,
        shadow: 1,
        margin_v: 48,
      };
      // Parity with Rust `SubtitleStyle::sanitized()` + `export_ass_with_style`:
      // the same 23-field `Format:`/`Style:` pair the desktop file writer emits,
      // including the Outline/Shadow widths the style editor exposes — the preview
      // must show the file that gets written, not a reduced subset. Font names,
      // colors, sizes, and margins all run through the same sanitization rules
      // (control chars stripped, 64-code-point cap, blank → `Inter`, malformed
      // colors → default palette, u32 clamps).
      const font = sanitizeAssFontName(s.font_name);
      const size = clampAssStyleNum(s.font_size, 12, 288, 54);
      const primary = hexToAssColor(
        normalizeHexColor(s.primary_color) ?? "#FFFFFF"
      );
      const outlineColor = hexToAssColor(
        normalizeHexColor(s.outline_color) ?? "#000000"
      );
      const outlineWidth = clampAssStyleNum(s.outline, 0, 16, 2);
      const shadowDepth = clampAssStyleNum(s.shadow, 0, 16, 1);
      const marginV = clampAssStyleNum(s.margin_v, 0, 1080, 48);
      let out =
        "[Script Info]\nTitle: TinyCut Subtitles\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\n\n" +
        "[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n" +
        `Style: Default,${font},${size},${primary},&H000000FF,${outlineColor},&H64000000,${s.bold ? -1 : 0},0,0,0,100,100,0,0,1,${outlineWidth},${shadowDepth},2,40,40,${marginV},1\n\n` +
        "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
      // Parity with Rust `export_ass_with_style`: dialogue events are emitted
      // in chronological order (stable by start time) after the readability
      // pass, empty cues skipped, and the end is kept strictly past the start
      // in ASS's 1/100-second resolution so players never see a zero-length
      // event.
      for (const c of readableCues) {
        const seg = transcript.segments[c.sourceIdx];
        // Escape ASS override braces and sanitize the speaker name so literal
        // braces, commas, and newlines can't corrupt the Dialogue fields.
        const text = c.lines
          .join("\n")
          .replace(/\{/g, "\\{")
          .replace(/\}/g, "\\}")
          .replace(/\n/g, "\\N");
        const speaker = (seg?.speaker ?? "").replace(/[\r\n,]/g, " ").trim();
        const startCs = Math.floor(Math.max(0, c.start_ms) / 10);
        const endCs = Math.max(Math.floor(Math.max(0, c.end_ms) / 10), startCs + 1);
        out += `Dialogue: 0,${formatAssTsFromCs(startCs)},${formatAssTsFromCs(endCs)},Default,${speaker},0,0,0,,${text}\n`;
      }
      return out;
    }
    case "fcpxml": {
      // Dimensions are the media's own, falling back to 1080p only when
      // unknown (parity with Rust `media_dims_and_fps`), and NTSC media get
      // the 1001-based frame duration so Final Cut imports the true rate
      // instead of one 0.1% too fast.
      const w = media.width > 0 ? media.width : 1920;
      const h = media.height > 0 ? media.height : 1080;
      const fpsExact = safeExportFps(media.fps);
      const fpsInt = Math.max(1, Math.round(fpsExact));
      const frameDuration = isNtscExportFps(fpsExact)
        ? `1001/${fpsInt * 1000}s`
        : `1/${fpsInt}s`;
      // Parity with Rust `export_fcpxml`: titles are chronological and
      // renumbered, blank cues are skipped, and each title is held for at least
      // one whole frame so Final Cut never imports a sub-frame (invisible)
      // caption. The subtitle track also grows to cover a bumped title end.
      // A non-blank speaker rides the title name (`Sub N — Speaker`), never
      // the caption body.
      const cues = orderedNleCues(transcript, fpsExact);
      const lastCueEnd = cues.reduce((acc, cue) => Math.max(acc, cue.end_ms), 0);
      const dur = Math.max(media.duration_ms, lastCueEnd);
      let out = `<?xml version="1.0" encoding="UTF-8"?>\n<!DOCTYPE fcpxml>\n<fcpxml version="1.10">\n  <resources>\n    <format id="r1" name="FFVideoFormat${h}p${fpsInt}" frameDuration="${frameDuration}" width="${w}" height="${h}"/>\n    <effect id="r2" name="Basic Title" uid=".../Titles.localized/Bumper:Opener.localized/Basic Title.localized/Basic Title.moti"/>\n  </resources>\n  <library>\n    <event name="TinyCut Export">\n      <project name="TinyCut Subtitles">\n        <sequence format="r1" duration="${dur}/1000s">\n          <spine>\n            <gap name="Subtitle Track" offset="0/1000s" duration="${dur}/1000s">\n`;
      cues.forEach((cue, i) => {
        // Attribution rides the title name, never the caption body, so the
        // rendered line stays exactly what was said.
        const titleName =
          cue.speaker.length > 0
            ? `Sub ${i + 1} — ${escapeXml(cue.speaker)}`
            : `Sub ${i + 1}`;
        // Parity with Rust `export_fcpxml`: every caption is a `Basic Title`
        // generator instance (`ref="r2"`) carrying its own centered Inter text
        // style. The desktop exporter always emitted this effect reference and
        // style; without it the live preview and the web download would import
        // plain default captions while the desktop Save writes designed titles,
        // so the preview would no longer show the file Save writes.
        out += `              <title ref="r2" lane="1" name="${titleName}" offset="${cue.start_ms}/1000s" duration="${cue.end_ms - cue.start_ms}/1000s" start="${cue.start_ms}/1000s">\n                <text><text-style ref="ts${i + 1}">${escapeXml(cue.text)}</text-style></text>\n                <text-style-def id="ts${i + 1}"><text-style font="Inter" fontSize="48" alignment="center"/></text-style-def>\n              </title>\n`;
      });
      out +=
        "            </gap>\n          </spine>\n        </sequence>\n      </project>\n    </event>\n  </library>\n</fcpxml>\n";
      return out;
    }
    case "premiere_xml": {
      // Parity with Rust `export_premiere_xml`: the rate element carries the
      // nominal whole-number timebase, declares NTSC for pull-down rates
      // (23.976/29.97/59.94), and every frame index rounds at the exact media
      // rate — truncating at the rounded rate drifted up to ~108 frames/hour
      // on real 29.97 footage and printed `<ntsc>FALSE</ntsc>` against the
      // desktop file's `<ntsc>TRUE</ntsc>`. Markers are chronological and
      // renumbered, blank cues are skipped, and a marker's `out` is always held
      // at least one frame past its `in` — Premiere rejects a marker whose out
      // point does not pass its in point. The sequence duration also covers the
      // last marker so nothing is cut off. A non-blank speaker prefixes the
      // marker comment (`Speaker: text`).
      const fpsExact = safeExportFps(media.fps);
      const tb = Math.max(1, Math.round(fpsExact));
      const ntscFlag = isNtscExportFps(fpsExact) ? "TRUE" : "FALSE";
      const markers = orderedNleCues(transcript, fpsExact).map((cue) => {
        const inFrame = msToNearestExportFrame(cue.start_ms, fpsExact);
        return {
          in: inFrame,
          out: Math.max(
            msToNearestExportFrame(cue.end_ms, fpsExact),
            inFrame + 1
          ),
          text: withSpeakerLabel(cue.text, cue.speaker),
        };
      });
      const mediaFrames = msToNearestExportFrame(media.duration_ms, fpsExact);
      const totalF = markers.reduce(
        (acc, marker) => Math.max(acc, marker.out),
        mediaFrames
      );
      let out = `<?xml version="1.0" encoding="UTF-8"?>\n<xmeml version="5">\n  <sequence>\n    <name>TinyCut Subtitles</name>\n    <duration>${totalF}</duration>\n    <rate><timebase>${tb}</timebase><ntsc>${ntscFlag}</ntsc></rate>\n`;
      markers.forEach((marker, i) => {
        out += `    <marker>\n      <name>Sub ${i + 1}</name>\n      <comment>${escapeXml(marker.text)}</comment>\n      <in>${marker.in}</in>\n      <out>${marker.out}</out>\n    </marker>\n`;
      });
      out += "  </sequence>\n</xmeml>\n";
      return out;
    }
    case "edl": {
      // Parity with Rust `export_edl`: events are chronological and numbered
      // from 1 in that order, blank cues are skipped, and each OUT timecode is
      // held at least one frame past its IN so no conform sees a zero-length
      // event. Frame indices round at the exact media rate (parity with Rust
      // `ms_to_frames_f`) and the timecode is labelled with the nominal whole
      // number, while Source IN/OUT doubles as the record IN/OUT (a
      // same-as-source conform of the subtitle track). A non-blank speaker
      // prefixes the clip name (`Speaker: text`), like every other
      // speaker-aware export.
      let out = "TITLE: TinyCut Subtitles\nFCM: NON-DROP FRAME\n\n";
      const fps = safeExportFps(media.fps);
      let eventIdx = 0;
      for (const cue of orderedNleCues(transcript, fps)) {
        eventIdx += 1;
        const inFrame = msToNearestExportFrame(cue.start_ms, fps);
        const outFrame = Math.max(
          msToNearestExportFrame(cue.end_ms, fps),
          inFrame + 1
        );
        const s = formatSmpteFromFrames(inFrame, fps);
        const e = formatSmpteFromFrames(outFrame, fps);
        const clipName = withSpeakerLabel(
          rustSplitWords(cue.text).join(" "),
          cue.speaker
        );
        out += `${pad3(eventIdx)}  AX       V     C        ${s} ${e} ${s} ${e}\n* FROM CLIP NAME: ${clipName}\n\n`;
      }
      return out;
    }
    case "txt": {
      // Plain-text transcript (parity with Rust `export_plain_text`): one
      // `[HH:MM:SS] Speaker: text` line per segment when the cue carries a
      // non-blank speaker (whitespace-collapsed), else `[HH:MM:SS] text` —
      // chronological, empty cues skipped, embedded line breaks collapsed to
      // spaces.
      const cues = transcript.segments
        .map((seg) => ({
          start_ms: seg.start_ms,
          end_ms: seg.end_ms,
          speaker: rustSplitWords(seg.speaker ?? "").join(" "),
          text: seg.text
            .replace(/\r\n/g, "\n")
            .replace(/\r/g, "\n")
            .split("\n")
            .map((l) => rustTrim(l))
            .filter((l) => l.length > 0)
            .join(" "),
        }))
        .filter((c) => c.text.length > 0)
        .sort(
          (a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms
        );
      let out = "";
      for (const c of cues) {
        const totalSecs = Math.floor(c.start_ms / 1000);
        const hh = Math.floor(totalSecs / 3600);
        const mm = Math.floor((totalSecs % 3600) / 60);
        const ss = totalSecs % 60;
        const pad = (n: number) => n.toString().padStart(2, "0");
        const label = c.speaker.length > 0 ? `${c.speaker}: ` : "";
        out += `[${pad(hh)}:${pad(mm)}:${pad(ss)}] ${label}${c.text}\n`;
      }
      return out;
    }
    case "markdown": {
      // Markdown transcript (parity with Rust `export_markdown_transcript`):
      // a `# Transcript` heading followed by one `- \`[HH:MM:SS]\` text` bullet
      // per cue, chronological, empty cues skipped, embedded line breaks
      // collapsed to spaces, and a bold `**Speaker:**` label when the cue
      // carries a non-blank speaker. An empty transcript is the heading alone.
      const cues = transcript.segments
        .map((seg) => ({
          start_ms: seg.start_ms,
          end_ms: seg.end_ms,
          speaker: rustSplitWords(seg.speaker ?? "").join(" "),
          text: seg.text
            .replace(/\r\n?/g, "\n")
            .split("\n")
            .map((l) => rustTrim(l))
            .filter((l) => l.length > 0)
            .join(" "),
        }))
        .filter((c) => c.text.length > 0)
        .sort(
          (a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms
        );
      if (cues.length === 0) return "# Transcript\n";
      let out = "# Transcript\n\n";
      for (const c of cues) {
        const totalSecs = Math.floor(c.start_ms / 1000);
        const hh = Math.floor(totalSecs / 3600);
        const mm = Math.floor((totalSecs % 3600) / 60);
        const ss = totalSecs % 60;
        const tc = `${pad2(hh)}:${pad2(mm)}:${pad2(ss)}`;
        out +=
          c.speaker.length > 0
            ? `- \`[${tc}]\` **${c.speaker}:** ${c.text}\n`
            : `- \`[${tc}]\` ${c.text}\n`;
      }
      return out;
    }
    case "vtt": {
      // WebVTT export (parity with Rust `export_webvtt`): WEBVTT header with
      // an optional `language:` annotation when the transcript carries a safe
      // BCP-47 locale, then cues with `HH:MM:SS.mmm` timestamps; a cue whose
      // segment carries a safe speaker gets a `<v Name>` voice span on its
      // first line; chronological order, empty cues skipped, zero-length ends
      // bumped by 1 ms. Cues come from the readability pass, so a split long
      // utterance becomes consecutive captions — each carrying the voice span.
      const fmtVttTs = (ms: number): string => {
        const safe = Math.max(0, Math.floor(ms));
        const h = Math.floor(safe / 3_600_000);
        let rem = safe % 3_600_000;
        const m = Math.floor(rem / 60_000);
        rem %= 60_000;
        const s = Math.floor(rem / 1_000);
        const mi = rem % 1_000;
        return `${pad2(h)}:${pad2(m)}:${pad2(s)}.${pad3(mi)}`;
      };
      // Safe BCP-47 tag check mirrors Rust `is_safe_vtt_language`: 2-3 letter
      // primary language plus alphanumeric subtags, so arbitrary metadata can
      // never corrupt the header line.
      const locale = rustTrim(transcript.locale ?? "");
      const safeLocale =
        locale.length > 0 &&
        locale.length <= 16 &&
        /^([A-Za-z]{2,3})(-[A-Za-z0-9]+)*$/.test(locale);
      let out = safeLocale ? `WEBVTT\nlanguage:${locale}\n\n` : "WEBVTT\n\n";
      // Safe voice-span name check mirrors Rust `safe_vtt_voice` through the
      // shared `isSafeVoiceSpanName` rule: non-empty after trim, at most 64
      // code points, no `<`, `>`, or any `\p{Cc}` control character (C0, DEL,
      // and C1) so arbitrary speaker metadata can never break the cue text or
      // inject markup — and the preview can never keep a speaker the Rust file
      // writer drops.
      const safeVoice = (name: string): string | null =>
        isSafeVoiceSpanName(name) ? name : null;
      for (const c of readableCues) {
        const end = c.end_ms > c.start_ms ? c.end_ms : c.start_ms + 1;
        const lines = [...c.lines];
        const voice = safeVoice(rustTrim(transcript.segments[c.sourceIdx]?.speaker ?? ""));
        if (voice) {
          lines[0] = `<v ${voice}>${lines[0]}`;
        }
        out += `${fmtVttTs(c.start_ms)} --> ${fmtVttTs(end)}\n${lines.join("\n")}\n\n`;
      }
      return out;
    }
    case "csv": {
      // CSV export (parity with Rust `export_csv`): UTF-8 BOM for spreadsheet
      // UTF-8 detection, header row, then RFC 4180-escaped rows; chronological
      // order, empty cues skipped, zero-length ends bumped by 1 ms. Cells that
      // would be parsed as a spreadsheet formula (leading `=`, `+`, `-`, or
      // `@`, even behind spaces/tabs) get a literal `'` prefix so opening the
      // file cannot execute a payload (OWASP CSV injection; parity with
      // `escape_csv_field` in export-engine).
      const escCsv = (raw: string): string => {
        const guarded = /^[ \t]*[=+\-@]/.test(raw) ? `'${raw}` : raw;
        return /[,"\n\r]/.test(guarded)
          ? `"${guarded.replace(/"/g, "\"\"")}"`
          : guarded;
      };
      const fmtCsvTs = (ms: number): string => {
        const safe = Math.max(0, Math.floor(ms));
        const h = Math.floor(safe / 3_600_000);
        let rem = safe % 3_600_000;
        const m = Math.floor(rem / 60_000);
        rem %= 60_000;
        const s = Math.floor(rem / 1_000);
        return `${pad2(h)}:${pad2(m)}:${pad2(s)}.${pad3(rem % 1_000)}`;
      };
      const cues = transcript.segments
        .map((seg) => ({
          start_ms: seg.start_ms,
          end_ms: seg.end_ms,
          speaker: rustTrim(seg.speaker ?? ""),
          text: seg.text
            .replace(/\r\n?/g, "\n")
            .split("\n")
            .map((l) => rustTrim(l))
            .filter((l) => l.length > 0)
            .join("\n"),
        }))
        .filter((c) => c.text.length > 0)
        .sort(
          (a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms
        );
      let out = "\u{feff}index,start_ms,end_ms,start_timecode,end_timecode,speaker,text\n";
      cues.forEach((c, i) => {
        const end = c.end_ms > c.start_ms ? c.end_ms : c.start_ms + 1;
        out +=
          `${i + 1},${c.start_ms},${end},${fmtCsvTs(c.start_ms)},` +
          `${fmtCsvTs(end)},${escCsv(c.speaker)},${escCsv(c.text)}\n`;
      });
      return out;
    }
    case "json": {
      // JSON export (parity with Rust `export_json`): pretty-printed
      // `{version, locale, cues}` document; chronological order, empty cues
      // skipped, zero-length ends bumped by 1 ms. Each cue also carries its
      // ASR word-level timestamps verbatim (`words`, empty when none), so
      // pipelines can round-trip word timings without re-running ASR.
      const cues = transcript.segments
        .map((seg) => ({
          start_ms: seg.start_ms,
          end_ms: seg.end_ms,
          speaker: rustTrim(seg.speaker ?? ""),
          text: seg.text
            .replace(/\r\n?/g, "\n")
            .split("\n")
            .map((l) => rustTrim(l))
            .filter((l) => l.length > 0)
            .join("\n"),
          words: (seg.words ?? []).map((w) => ({
            word: w.word,
            start_ms: w.start_ms,
            end_ms: w.end_ms,
            confidence: w.confidence,
          })),
        }))
        .filter((c) => c.text.length > 0)
        .sort(
          (a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms
        );
      const fmtJsonTs = (ms: number): string => {
        const safe = Math.max(0, Math.floor(ms));
        const h = Math.floor(safe / 3_600_000);
        let rem = safe % 3_600_000;
        const m = Math.floor(rem / 60_000);
        rem %= 60_000;
        const s = Math.floor(rem / 1_000);
        return `${pad2(h)}:${pad2(m)}:${pad2(s)}.${pad3(rem % 1_000)}`;
      };
      const doc = {
        version: 1,
        locale: transcript.locale,
        cues: cues.map((c, i) => {
          const end = c.end_ms > c.start_ms ? c.end_ms : c.start_ms + 1;
          return {
            index: i + 1,
            start_ms: c.start_ms,
            end_ms: end,
            start_timecode: fmtJsonTs(c.start_ms),
            end_timecode: fmtJsonTs(end),
            speaker: c.speaker,
            text: c.text,
            words: c.words,
          };
        }),
      };
      return `${JSON.stringify(doc, null, 2)}\n`;
    }
    default: {
      // SRT preview (parity with Rust `export_srt`): skip empty cues, emit in
      // chronological order after the readability pass, renumber sequentially,
      // and bump zero-length cue ends by 1 ms so players and validators keep
      // them.
      let out = "";
      readableCues.forEach((c, i) => {
        const end = c.end_ms > c.start_ms ? c.end_ms : c.start_ms + 1;
        out += `${i + 1}\n${formatSrtTs(c.start_ms)} --> ${formatSrtTs(end)}\n${c.lines.join("\n")}\n\n`;
      });
      return out;
    }
  }
}

// ============================================================================
// Right-to-Erasure of opt-in telemetry
// ============================================================================

/** How loudly to tell the user about a completed erasure. */
export type TelemetryErasureTone = "info" | "warning";

/** The single toast line shown after a Right-to-Erasure run. */
export interface TelemetryErasureNotice {
  tone: TelemetryErasureTone;
  message: string;
}

/**
 * Turns a Right-to-Erasure receipt into the one line the user is told.
 *
 * By the time a receipt exists the local wipe has already happened, so the wording never
 * reads as a total failure: only the server-side half can be unconfirmed, and that is
 * reported as a *warning*, not an error — the user's own queued data is gone from this
 * device either way, and an unreachable endpoint must not imply it is still sitting there.
 *
 * Every claim is earned from the receipt: the row count is floored and clamped, and the
 * opt-in / anonymous-id clauses only appear when the receipt says they actually changed.
 */
export function resolveTelemetryErasureNotice(
  receipt: TelemetryErasureReceipt
): TelemetryErasureNotice {
  const rows = Number.isFinite(receipt.local_rows_erased)
    ? Math.max(0, Math.floor(receipt.local_rows_erased))
    : 0;
  const local =
    rows === 0
      ? "No queued feedback was stored on this device"
      : rows === 1
        ? "Erased 1 queued feedback item"
        : `Erased ${rows} queued feedback items`;

  const done = [local];
  if (receipt.opt_in_disabled) {
    done.push("telemetry opt-in is off");
  }
  if (receipt.client_id_retired) {
    done.push("your anonymous id was retired");
  }

  if (receipt.server_erasure === "failed") {
    return {
      tone: "warning",
      message: `${done.join(", ")}. The configured endpoint could not confirm server-side erasure — your local data is already gone; try erasing again while online.`,
    };
  }
  if (receipt.server_erasure === "confirmed") {
    done.push("the configured endpoint confirmed erasure");
  } else {
    done.push("no telemetry endpoint is configured, so nothing was ever uploaded");
  }
  return { tone: "info", message: `${done.join(", ")}.` };
}

// ============================================================================
// Local Model Cache Integrity (Settings → Models digest sweep)
// ============================================================================

/** Digest verdict for one cached model file, as returned by `verifyModelIntegrity`. */
export type ModelIntegrityState =
  | "missing"
  | "verified"
  | "corrupted"
  | "unpinned";

/** The slice of a `ModelIntegrityReport` the UI actually reads. */
export interface ModelIntegrityLike {
  task: string;
  display_name?: string;
  state: string;
  expected_sha256?: string | null;
  actual_sha256?: string | null;
  bytes_on_disk?: number;
}

/** Tally of one integrity sweep, used for the Models header and the result toast. */
export interface ModelIntegritySummary {
  verified: number;
  corrupted: number;
  unpinned: number;
  missing: number;
  /** `task` ids of every corrupt row, so the UI can offer a one-click repair. */
  corruptedTasks: string[];
}

/** Badge rendered next to a model row once a sweep has covered it. */
export interface ModelIntegrityBadge {
  label: string;
  tone: "ok" | "danger" | "muted";
  /** Hover detail: the pinned vs. computed digest when the cache diverged. */
  detail: string;
}

/** How loudly the sweep result is reported. */
export type ModelIntegrityTone = "info" | "warning" | "success";

export interface ModelIntegrityNotice {
  tone: ModelIntegrityTone;
  message: string;
}

const SHORT_SHA = 12;

function shortSha(sha: string | null | undefined): string {
  const trimmed = (sha ?? "").trim();
  if (trimmed.length <= SHORT_SHA * 2) return trimmed;
  return `${trimmed.slice(0, SHORT_SHA)}…${trimmed.slice(-6)}`;
}

/**
 * Tallies an integrity sweep.
 *
 * Unknown state strings are counted as corrupt rather than silently dropped: a newer host that
 * adds a verdict this build has never seen must not render a bad cache as healthy.
 */
export function summarizeModelIntegrity(
  reports: readonly ModelIntegrityLike[]
): ModelIntegritySummary {
  const summary: ModelIntegritySummary = {
    verified: 0,
    corrupted: 0,
    unpinned: 0,
    missing: 0,
    corruptedTasks: [],
  };
  for (const report of reports) {
    switch (report.state) {
      case "verified":
        summary.verified += 1;
        break;
      case "missing":
        summary.missing += 1;
        break;
      case "unpinned":
        summary.unpinned += 1;
        break;
      default:
        summary.corrupted += 1;
        if (report.task && !summary.corruptedTasks.includes(report.task)) {
          summary.corruptedTasks.push(report.task);
        }
        break;
    }
  }
  return summary;
}

/**
 * Badge for one model row, or `null` when there is nothing worth showing (no sweep yet, or a
 * model that is simply not downloaded).
 */
export function resolveModelIntegrityBadge(
  report: ModelIntegrityLike | null | undefined
): ModelIntegrityBadge | null {
  if (!report) return null;
  switch (report.state) {
    case "verified":
      return {
        label: "Digest OK",
        tone: "ok",
        detail: `SHA-256 matches the pinned digest (${shortSha(report.expected_sha256)})`,
      };
    case "corrupted": {
      const expected = shortSha(report.expected_sha256);
      const actual = shortSha(report.actual_sha256);
      const detail =
        actual && expected
          ? `Cache holds ${actual} but the catalog pins ${expected}`
          : "The cached file could not be read or hashed";
      return { label: "Corrupt", tone: "danger", detail };
    }
    case "unpinned":
      return {
        label: "Unpinned",
        tone: "muted",
        detail: "The catalog pins no digest for this model, so nothing can be checked",
      };
    default:
      return null;
  }
}

/** The single toast line shown after an integrity sweep. */
export function resolveModelIntegrityNotice(
  summary: ModelIntegritySummary
): ModelIntegrityNotice {
  const plural = summary.corrupted === 1 ? "model" : "models";
  if (summary.corrupted > 0) {
    return {
      tone: "warning",
      message: `${summary.corrupted} cached ${plural} ${
        summary.corrupted === 1 ? "failed its" : "failed their"
      } SHA-256 check — press Repair to re-download ${
        summary.corrupted === 1 ? "it" : "them"
      }.`,
    };
  }
  if (summary.verified === 0) {
    return {
      tone: "info",
      message: "No cached models to check yet — download a model first.",
    };
  }
  const tail =
    summary.unpinned > 0
      ? ` (${summary.unpinned} unpinned ${
          summary.unpinned === 1 ? "model" : "models"
        } skipped)`
      : "";
  const body =
    summary.verified === 1
      ? "The 1 cached model matches its pinned SHA-256 digest"
      : `All ${summary.verified} cached models match their pinned SHA-256 digest`;
  return { tone: "success", message: `${body}${tail}.` };
}

// ============================================================================
// Backend connection check (Settings → Privacy Firewall)
// ============================================================================

/** The probe verdict the desktop shell returns from `check_backend_connection`. */
export interface BackendConnectionLike {
  /** Protocol version string the backend answered with, verbatim. */
  protocol_version: string;
  /** Protocol tag this client build implements (always the contract's `v1`). */
  expected_protocol_version: string;
  /** `true` when the backend speaks exactly the tag this build implements. */
  compatible: boolean;
  /** Wall-clock milliseconds the probe took. */
  latency_ms: number;
}

/** The single toast line shown after a connection check. */
export interface BackendConnectionNotice {
  tone: "success" | "warning";
  message: string;
}

/**
 * Turns a `GET /v1/version` probe verdict into the one line the Settings toast shows.
 *
 * A compatible backend is a success with its protocol tag and probe latency; a foreign tag is a
 * *warning*, not a failure — the backend is reachable, it just speaks a version this build
 * refuses, and the message says exactly what that means (jobs and telemetry refused) instead of
 * leaving "incompatible" unexplained. An unreachable endpoint never reaches this helper: the
 * shell fails the command before a report exists.
 */
export function describeBackendConnection(
  report: BackendConnectionLike
): BackendConnectionNotice {
  const spoken = report.protocol_version.trim() || "(empty)";
  if (report.compatible) {
    return {
      tone: "success",
      message: `Backend reachable — speaks protocol ${spoken} (probe ${report.latency_ms} ms).`,
    };
  }
  return {
    tone: "warning",
    message: `Backend reachable but speaks protocol ${spoken}; this build implements ${report.expected_protocol_version}, so Cloud Boost jobs and telemetry would be refused.`,
  };
}

// ============================================================================
// Session Restore (resume where you left off)
// ============================================================================

/** Why a launch did — or did not — reopen the project from the previous session. */
export type SessionRestoreReason =
  | "restored"
  | "disabled"
  | "no-desktop"
  | "no-session"
  | "library-unavailable"
  | "demo-session"
  | "session-gone";

export interface SessionRestoreCandidate {
  id: string;
  title: string;
  mediaPath: string;
}

export interface SessionRestoreInput {
  /** Studio → General & Workspace "Resume last session" toggle. */
  restoreEnabled: boolean;
  /** Project id recorded when a project was last opened; null when never set. */
  lastProjectId: string | null;
  /** Projects the local store still knows about (most recently saved first). */
  knownProjects: SessionRestoreCandidate[];
  /** Media path of the bundled demo workspace, which needs no restore. */
  demoMediaPath: string;
  /** Only the desktop host has a project store to reopen from. */
  desktop: boolean;
  /**
   * Whether the project library actually loaded. When the store did not answer we
   * must not conclude the remembered project is gone, or a transient read failure
   * would throw the pointer away.
   */
  libraryReady: boolean;
}

export interface SessionRestoreDecision {
  reason: SessionRestoreReason;
  projectId: string | null;
  projectTitle: string | null;
  /** Toast copy for the launch; null keeps the launch silent. */
  message: string | null;
}

/**
 * Decides whether launching TinyCut should reopen the project the user was last
 * editing. The workspace itself is already persisted per project; this only
 * resolves *which* project to come back to, and never resurrects a stale pointer:
 * a project the store no longer knows about falls back to the demo with an
 * explanation instead of failing later as an opaque media-load error.
 */
export function resolveSessionRestore(
  input: SessionRestoreInput
): SessionRestoreDecision {
  const silent: SessionRestoreDecision = {
    reason: "no-session",
    projectId: null,
    projectTitle: null,
    message: null,
  };

  if (!input.desktop) {
    // The browser preview has no project store, so there is nothing to resume.
    return { ...silent, reason: "no-desktop" };
  }
  if (!input.restoreEnabled) {
    // Turned off on purpose — a launch that explains itself is just noise.
    return { ...silent, reason: "disabled" };
  }

  const pointer = (input.lastProjectId ?? "").trim();
  if (pointer.length === 0) {
    return silent;
  }
  if (!input.libraryReady) {
    // Unknown, not missing: keep the pointer for the next launch.
    return { ...silent, reason: "library-unavailable" };
  }

  const match = input.knownProjects.find((p) => p.id === pointer);
  if (!match) {
    // Deleted, or the library was reset: say why the launch landed on the demo.
    return {
      reason: "session-gone",
      projectId: null,
      projectTitle: null,
      message:
        "Your last project is no longer in the library — starting from the TinyCut demo",
    };
  }
  if (match.mediaPath === input.demoMediaPath) {
    // The demo is what a cold launch shows anyway; don't claim to have resumed it.
    return { ...silent, reason: "demo-session" };
  }

  return {
    reason: "restored",
    projectId: match.id,
    projectTitle: match.title,
    message: `Resumed “${match.title}” — picking up where you left off`,
  };
}

// ============================================================================
// Undo / Redo History Naming
// ============================================================================

/** Longest action name we render inline; anything longer is ellipsised. */
export const UNDO_LABEL_MAX_CHARS = 64;

/** Name quoted for a history step that carries no label of its own. */
export const UNDO_LABEL_FALLBACK = "last edit";

export type HistoryDirection = "undo" | "redo";

/** Shortcut strings the toolbar and the command palette both quote. */
const HISTORY_SHORTCUTS: Record<HistoryDirection, string> = {
  undo: "Ctrl/⌘+Z",
  redo: "Ctrl/⌘+Shift+Z",
};

/**
 * Shortcut the edit-history panel opens with, quoted by the toolbar button, the
 * command palette and the help sheet from one constant so the three cannot drift.
 */
export const HISTORY_PANEL_SHORTCUT = "Ctrl/⌘+Shift+H";

/**
 * Collapses a caller-supplied action name into the single-line form the toolbar
 * and toasts render: no stray line breaks, no empty name, and never long enough
 * to push the shortcut out of a tooltip.
 */
export function normalizeUndoLabel(raw?: string | null): string {
  const flat = (raw ?? "").replace(/\s+/g, " ").trim();
  if (flat.length === 0) return "";
  if (flat.length <= UNDO_LABEL_MAX_CHARS) return flat;
  return `${flat.slice(0, UNDO_LABEL_MAX_CHARS - 1).trimEnd()}…`;
}

/**
 * Toast copy for a history step. Naming the action (`Undid “Blur every privacy
 * track”`) is the difference between trusting Undo and guessing at it: after
 * ten unrelated edits, "Undid last edit" says nothing about what came back — and
 * nothing about the shortcut that puts it back.
 */
export function formatHistoryToast(
  direction: HistoryDirection,
  label?: string | null
): string {
  const name = normalizeUndoLabel(label);
  const target = name.length > 0 ? `“${name}”` : UNDO_LABEL_FALLBACK;
  // Every undoable action in TinyCut quotes how to reverse it; history is no
  // different, so the toast always names the gesture that goes back the other way.
  return direction === "undo"
    ? `Undid ${target} — Ctrl/⌘+Shift+Z to redo`
    : `Redid ${target} — Ctrl/⌘+Z to undo`;
}

// ---------------------------------------------------------------------------
// Edit history panel: jump straight to any step
// ---------------------------------------------------------------------------

/**
 * One recorded edit: the workspace as it stood *before* the action, plus the
 * action's name. `state` is opaque here — the store hands it whole undo
 * snapshots — so the plan maths below never has to know what a subtitle cue is.
 */
export interface HistoryStepRecord<T> {
  label: string;
  state: T;
}

export interface HistoryJumpRequest<T> {
  /** Undo stack, oldest → newest. Entry `j` is the state before action `j+1`. */
  undoStack: readonly HistoryStepRecord<T>[];
  /** Redo stack, bottom → top. Entry `i` is the state action `N-i` produced. */
  redoStack: readonly HistoryStepRecord<T>[];
  /** The workspace exactly as it is now (the live, un-recorded state). */
  currentState: T;
}

export interface HistoryJumpPlan<T> {
  /** Workspace to load into the live signals. */
  restore: T;
  /** Name of the edit the workspace lands in front of ("" when unnamed). */
  landedLabel: string;
  undoStack: HistoryStepRecord<T>[];
  redoStack: HistoryStepRecord<T>[];
  /** Pointer before the jump: how many undos were already applied. */
  from: number;
  /** Pointer after the jump. */
  to: number;
  /** `> 0` steps taken back, `< 0` steps taken forward, `0` nowhere. */
  stepsMoved: number;
}

/**
 * The recorded timeline in one place.
 *
 * Index `j` walks the workspace forward in time: `states[0]` is the oldest
 * recorded state and `states[total]` the live one, so the live pointer is
 * `total - j` undos deep. `beforeLabel[j]` names the action that acts *on*
 * `states[j]` (what one more `Ctrl/⌘+Z` would take back), `afterLabel[j]` names
 * the action that *produced* it (what one `Ctrl/⌘+Shift+Z` would re-apply).
 */
interface AssembledHistory<T> {
  total: number;
  /** Live pointer: undos already applied, i.e. the redo stack's depth. */
  from: number;
  states: T[];
  beforeLabel: string[];
  afterLabel: string[];
}

function assembleHistory<T>(
  request: HistoryJumpRequest<T>
): AssembledHistory<T> {
  const undo = request.undoStack ?? [];
  const redo = request.redoStack ?? [];
  const n = undo.length;
  const m = redo.length;
  const total = n + m;
  const states: T[] = new Array<T>(total + 1);
  // actionLabel[a] names action #a (1-based). Undo entries name the action they
  // precede; redo entries name the action that left the state behind them.
  const actionLabel: (string | undefined)[] = new Array<string | undefined>(
    total + 2
  );

  for (let j = 0; j < n; j++) {
    states[j] = undo[j].state;
    actionLabel[j + 1] = undo[j].label;
  }
  states[n] = request.currentState;
  for (let i = 0; i < m; i++) {
    const j = total - i; // redo[i] holds the state `total - i`
    states[j] = redo[i].state;
    actionLabel[j] = redo[i].label;
  }

  const clean = (raw?: string | null): string => normalizeUndoLabel(raw);
  const beforeLabel: string[] = [];
  const afterLabel: string[] = [];
  for (let j = 0; j <= total; j++) {
    // Nothing has acted on the live state yet (unless undos parked it back here).
    beforeLabel.push(j <= total - 1 ? clean(actionLabel[j + 1]) : "");
    afterLabel.push(j >= 1 ? clean(actionLabel[j]) : "");
  }

  return { total, from: m, states, beforeLabel, afterLabel };
}

/**
 * Plans a jump to `target` (a pointer: `0` is the live workspace, `k` is `k`
 * undos back). Returns `null` when the request goes nowhere, so a click on the
 * row you are already on never nudges the workspace or fires a toast.
 *
 * Every state the jump walks over is preserved on the stack it belongs to, so
 * nothing is discarded: jumping back three steps puts those three edits on the
 * redo stack, exactly as pressing `Ctrl/⌘+Shift+Z` three times would.
 */
export function planHistoryJump<T>(
  request: HistoryJumpRequest<T> & { target: number }
): HistoryJumpPlan<T> | null {
  const { total, from, states, beforeLabel, afterLabel } =
    assembleHistory(request);
  const raw = Math.trunc(request.target);
  const to = Number.isFinite(raw) ? Math.max(0, Math.min(total, raw)) : from;
  if (to === from) return null;

  const land = total - to;
  const undoStack = states.slice(0, land).map((state, j) => ({
    label: beforeLabel[j],
    state,
  }));
  const redoStack: HistoryStepRecord<T>[] = [];
  for (let i = 0; i < to; i++) {
    const j = total - i;
    redoStack.push({ label: afterLabel[j], state: states[j] });
  }

  return {
    restore: states[land],
    // Stepping back lands *before* the next edit; stepping forward lands *after*
    // the edit just re-applied. Same state, different honest name.
    landedLabel: to > from ? beforeLabel[land] : afterLabel[land],
    undoStack,
    redoStack,
    from,
    to,
    // Positive = steps taken back, matching the direction the toast quotes.
    stepsMoved: to - from,
  };
}

export type HistoryZone = "past" | "current" | "future";

/** One clickable row of the edit-history panel. */
export interface HistoryRow {
  key: string;
  zone: HistoryZone;
  /** Edit this state sits in front of; `""` when the step was never named. */
  label: string;
  /** Steps from the live state: `> 0` back, `0` here, `< 0` ahead. */
  offset: number;
  /** Pointer a click on this row jumps to. */
  target: number;
  /** Button copy: "Jump back 3 steps", "You are here", "Jump ahead 1 step". */
  actionLabel: string;
  /** Tooltip quoting the gesture the click replaces. */
  detail: string;
  isCurrent: boolean;
}

/**
 * Rows for the history panel, oldest → newest with the live workspace marked in
 * the middle. Past rows are labelled by the edit they take back, future rows by
 * the edit they restore, so every row reads the way its own toast will.
 */
export function buildHistoryRows<T>(
  request: HistoryJumpRequest<T>
): HistoryRow[] {
  const { total, from, beforeLabel, afterLabel } = assembleHistory(request);
  const rows: HistoryRow[] = [];

  const push = (zone: HistoryZone, j: number): void => {
    const target = total - j;
    // Index `j` walks back in time, so a row's pointer grows as the row goes
    // older: `> 0` steps to take back, `< 0` steps to re-apply.
    const offset = target - from;
    const isCurrent = offset === 0;
    const count = Math.abs(offset);
    const plural = count === 1 ? "" : "s";
    const actionLabel = isCurrent
      ? "You are here"
      : offset > 0
        ? `Jump back ${count} step${plural}`
        : `Jump ahead ${count} step${plural}`;
    const gesture =
      offset > 0
        ? `Ctrl/⌘+Z ${count}×, or one click`
        : offset < 0
          ? `Ctrl/⌘+Shift+Z ${count}×, or one click`
          : "The workspace as it is right now";
    const label = isCurrent
      ? afterLabel[j]
      : offset > 0
        ? beforeLabel[j]
        : afterLabel[j];
    rows.push({
      key: `${zone}:${j}`,
      zone,
      label,
      offset,
      target,
      actionLabel,
      // The tooltip has to survive on its own: it names the edit, the gesture
      // the click replaces, and the fact that clicking is one move either way.
      detail: isCurrent
        ? gesture
        : `${actionLabel} — ${label || UNDO_LABEL_FALLBACK}: ${gesture}`,
      isCurrent,
    });
  };

  // Oldest → newest, with the live state (index `total - from`) in the middle.
  for (let j = 0; j < total - from; j++) push("past", j);
  push("current", total - from);
  // Nearest future first: the row under "You are here" is the one a single
  // Ctrl/⌘+Shift+Z would land on.
  for (let j = total - from + 1; j <= total; j++) push("future", j);

  return rows;
}

/**
 * Toast copy for a jump. A single step quotes the edit exactly like the Undo /
 * Redo buttons do; a multi-step jump says how far it travelled and which edit
 * the workspace now sits in front of.
 */
export function formatHistoryJumpToast(
  stepsMoved: number,
  label?: string | null
): string {
  const steps = Math.trunc(Number.isFinite(stepsMoved) ? stepsMoved : 0);
  const count = Math.abs(steps);
  // The planner never plans a jump that goes nowhere, so a zero here means the
  // caller has nothing to announce rather than a step in the wrong direction.
  if (count === 0) return "";
  if (count === 1) {
    return formatHistoryToast(steps > 0 ? "undo" : "redo", label);
  }
  const name = normalizeUndoLabel(label);
  const target = name.length > 0 ? `“${name}”` : UNDO_LABEL_FALLBACK;
  // `count >= 2` from here on, so the plural is never a question.
  return steps > 0
    ? `Stepped back ${count} steps — now before ${target} — Ctrl/⌘+Shift+Z to redo`
    : `Stepped forward ${count} steps — now after ${target} — Ctrl/⌘+Z to undo`;
}

// ---------------------------------------------------------------------------
// Toast auto-dismiss timing
// ---------------------------------------------------------------------------

/**
 * Per-severity auto-dismiss lifetimes for toast notifications, in ms. Errors
 * linger longest so a failure the user must act on can be read (and copied);
 * warnings get a little more room than the 4 s an info / success toast gives.
 * This object is the single source of truth for the notification stack's
 * countdown, so the reducer, the Studio state and the tests agree on one number
 * instead of each hard-coding its own.
 */
export const TOAST_TTL_MS = {
  info: 4_000,
  success: 4_000,
  warning: 6_000,
  error: 8_000,
} as const;

/** Severity keys the toast TTL table covers. */
export type ToastTtlSeverity = keyof typeof TOAST_TTL_MS;

/** How long a toast of `severity` stays on screen before auto-dismissing. */
export function toastTtlMs(severity: ToastTtlSeverity): number {
  return TOAST_TTL_MS[severity];
}

/**
 * The one-click history action a toast can carry: reversing the edit the toast
 * just reported, with the label and shortcut the message already promises.
 */
export interface ToastActionOffer {
  direction: HistoryDirection;
  /** Button label: "Undo", "Redo", or a custom label like "Restore". */
  label: string;
  /** The shortcut the message quotes, repeated in the tooltip / a11y name.
   *  Empty for custom actions that no keyboard shortcut drives. */
  shortcut: string;
  /**
   * Custom activation for one-shot reversals that live outside the edit-history
   * stacks — e.g. putting a deleted project row and its saved workspace back.
   * When present, the toast button runs this instead of replaying
   * `direction`, so a destructive action that is not a workspace edit can
   * still promise one-click reversal from its notification.
   */
  onActivate?: () => void;
}

/**
 * Resolves the one-click action a toast should carry, or `null` for none.
 *
 * A toast whose message promises a reversal gesture ("… — Ctrl/⌘+Z to undo",
 * "… — Ctrl/⌘+Shift+Z to redo") earns a button for exactly that gesture, so a
 * deletion or a bulk cleanup can be reversed from the notification itself
 * instead of by hunting for the key while the toast fades. A toast that
 * promises nothing never grows a button, and a promise backed by an empty
 * stack never offers a dead control — the shortcut text still stands as the
 * fallback affordance.
 */
export function resolveToastAction(
  message: string,
  undoDepth: number,
  redoDepth: number
): ToastActionOffer | null {
  if (message.includes(`${HISTORY_SHORTCUTS.undo} to undo`) && undoDepth > 0) {
    return {
      direction: "undo",
      label: "Undo",
      shortcut: HISTORY_SHORTCUTS.undo,
    };
  }
  if (message.includes(`${HISTORY_SHORTCUTS.redo} to redo`) && redoDepth > 0) {
    return {
      direction: "redo",
      label: "Redo",
      shortcut: HISTORY_SHORTCUTS.redo,
    };
  }
  return null;
}

/** The two fields the auto-dismiss countdown cares about on a queued toast. */
export interface HasToastCountdown {
  id: number;
  /** Milliseconds of auto-dismiss time still left (frozen while paused). */
  remainingMs: number;
}

/**
 * Advance every toast's countdown by `dtMs` and drop the ones that elapsed.
 *
 * While `paused` is true — the pointer is over a toast, or one of its controls
 * has keyboard focus — the countdown freezes and the list comes back unchanged,
 * so a message a slow reader or a screen reader is still on is never yanked
 * away mid-sentence (WCAG 2.2.1, Timing Adjustable). `dtMs` is clamped to be
 * non-negative so a backwards clock or a re-entrant tick can never add time.
 * Any extra fields on each item (severity, message) ride along untouched.
 */
export function stepToastCountdown<T extends HasToastCountdown>(
  toasts: readonly T[],
  dtMs: number,
  paused: boolean
): T[] {
  if (paused) return toasts.slice();
  const elapsed = Math.max(0, dtMs);
  const next: T[] = [];
  for (const t of toasts) {
    const remainingMs = t.remainingMs - elapsed;
    if (remainingMs > 0) next.push({ ...t, remainingMs });
  }
  return next;
}

export interface HistoryAffordanceInput {
  direction: HistoryDirection;
  /** Name of the step at the top of the stack; null / empty = unnamed step. */
  label?: string | null;
  /** Steps still available in this direction (0 = the button is disabled). */
  depth?: number;
}

export interface HistoryAffordance {
  /** Shortcut-free name for a compact row (the command palette title). */
  name: string;
  /** Accessible name for the icon-only toolbar button. */
  ariaLabel: string;
  /** Tooltip: what it reverts, how much history is left, and the shortcut. */
  title: string;
}

/**
 * Builds the accessible name and tooltip for the Undo / Redo controls from the
 * step sitting at the top of its stack, so a control never claims more (or less)
 * than it can actually do. The same resolver feeds the toolbar, the toasts and
 * the palette, so the three can never disagree about what the next undo is.
 */
export function resolveHistoryAffordance(
  input: HistoryAffordanceInput
): HistoryAffordance {
  const name = normalizeUndoLabel(input.label);
  const verb = input.direction === "undo" ? "Undo" : "Redo";
  const shortcut = HISTORY_SHORTCUTS[input.direction];
  const target = name.length > 0 ? `“${name}”` : UNDO_LABEL_FALLBACK;
  const depth = Math.max(0, Math.floor(input.depth ?? 0));
  const remaining =
    depth > 0
      ? ` — ${depth} more step${depth === 1 ? "" : "s"} ${
          input.direction === "undo" ? "back" : "forward"
        }`
      : "";
  const ariaLabel = `${verb} ${target} (${shortcut})`;
  return {
    name: `${verb} ${target}`,
    ariaLabel,
    title: `${ariaLabel}${remaining}`,
  };
}

// ============================================================================
// Workspace Save State & Autosave Recovery
// ============================================================================

/**
 * Everything the save indicator can honestly say about the workspace.
 *
 * `unsaved` is quiet (the debounced autosave is on its way); `saving` is in
 * flight; `retrying` and `failed` are the two states a user has to *see*,
 * because until now a single failed SQLite write left the app pulsing a green
 * or amber dot forever while nothing was ever written again.
 */
export type SaveState = "saved" | "unsaved" | "saving" | "retrying" | "failed";

/**
 * Backoff between autosave retries, indexed by the consecutive failure that just
 * happened. Bounded on purpose: a store that is genuinely wedged must not be
 * hammered every 1.5 s for the rest of the session.
 */
export const AUTOSAVE_RETRY_DELAYS_MS: readonly number[] = [1_500, 4_000, 10_000];

/** Shortcut strings the save copy quotes, matching the toolbar and toasts. */
const SAVE_SHORTCUT = "Ctrl/⌘+S";

/**
 * Delay before the next automatic autosave attempt, or `null` once we have tried
 * `AUTOSAVE_RETRY_DELAYS_MS.length` times in a row and only a manual save can
 * recover. `consecutiveFailures` counts the failure that just happened, so the
 * first failure retries after the shortest delay.
 */
export function resolveAutosaveRetry(consecutiveFailures: number): number | null {
  const failures = Math.max(0, Math.floor(consecutiveFailures));
  if (failures === 0 || failures > AUTOSAVE_RETRY_DELAYS_MS.length) return null;
  return AUTOSAVE_RETRY_DELAYS_MS[failures - 1];
}

export interface SaveSettleInput {
  /** Save generation captured when this attempt started. */
  startedAtGeneration: number;
  /** Generation right now — bumped by every edit, including mid-save ones. */
  currentGeneration: number;
  /** Whether the write actually reached the local store. */
  ok: boolean;
  /** Consecutive failures recorded before this attempt. */
  consecutiveFailures?: number;
}

export interface SaveSettleResult {
  state: SaveState;
  /**
   * Whether the caller may clear the "unsaved" flag. False when an edit landed
   * while the write was in flight, or when the write failed.
   */
  clearDirty: boolean;
  /** Failure count to carry into the next attempt. */
  consecutiveFailures: number;
  /** Delay before the automatic retry, or null when retries are exhausted. */
  retryInMs: number | null;
}

/**
 * Decides what a finished save attempt means.
 *
 * The generation check is the important half: `persistWorkspace` snapshots the
 * transcript and awaits the store, so an edit made during that await is *not* in
 * the bytes just written. Clearing the dirty flag anyway is the exact lie that
 * loses work — the dot flips to "Saved" while the newest cut or retimed line only
 * exists in memory.
 */
export function resolveSaveSettle(input: SaveSettleInput): SaveSettleResult {
  const prior = Math.max(0, Math.floor(input.consecutiveFailures ?? 0));
  const stale = input.startedAtGeneration !== input.currentGeneration;

  if (input.ok) {
    if (stale) {
      // The write landed, but newer work arrived after its snapshot.
      return {
        state: "unsaved",
        clearDirty: false,
        consecutiveFailures: 0,
        retryInMs: null,
      };
    }
    return {
      state: "saved",
      clearDirty: true,
      consecutiveFailures: 0,
      retryInMs: null,
    };
  }

  const failures = prior + 1;
  const retryInMs = resolveAutosaveRetry(failures);
  return {
    state: retryInMs === null ? "failed" : "retrying",
    clearDirty: false,
    consecutiveFailures: failures,
    retryInMs,
  };
}

/**
 * Coarse, human "…ago" for the save indicator. Subtitle-precise stamps would
 * make the pill jitter every frame of playback, so the first minute is just
 * "just now" — and flooring only ever starts at a whole minute, so the label can
 * never read "0 min ago".
 */
export function formatSaveAgoLabel(msAgo: number): string {
  const ms = Math.max(0, Math.floor(Number.isFinite(msAgo) ? msAgo : 0));
  const seconds = Math.floor(ms / 1000);
  if (seconds < 60) return "just now";
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours} hr ago`;
  const days = Math.floor(hours / 24);
  return `${days} day${days === 1 ? "" : "s"} ago`;
}

export type SaveIndicatorTone = "muted" | "success" | "warning" | "danger";

export interface SaveIndicatorInput {
  state: SaveState;
  /** Autosave toggle from Settings → General & Workspace. */
  autoSaveEnabled: boolean;
  /**
   * False in the browser demo and any build without the Tauri store: there is no
   * local database, so claiming a save happened would be a lie.
   */
  desktop: boolean;
  /** Consecutive autosave failures. */
  consecutiveFailures?: number;
  /** Milliseconds until the next automatic retry. */
  retryInMs?: number | null;
  /**
   * The most recent store error, verbatim. Optional so existing callers keep
   * compiling; when present it replaces the generic "free disk space" guess with
   * what the store actually said.
   */
  lastError?: string | null;
  /** Epoch ms of the last successful save for this project; null = never yet. */
  lastSavedAt?: number | null;
  /** Epoch ms the "ago" label ages against (injected so it stays testable). */
  nowMs?: number;
}

export interface SaveIndicator {
  tone: SaveIndicatorTone;
  /** Short label inside the pill. */
  label: string;
  /** Accessible name for the control. */
  ariaLabel: string;
  /** Tooltip: what happened, and what the user can do about it. */
  title: string;
  /** Whether clicking it can do anything (a real store, and not mid-write). */
  interactive: boolean;
}

/** Whole seconds, rounded up, for a retry countdown that never reads "0s". */
function retrySecondsLabel(retryInMs: number): string {
  const seconds = Math.max(1, Math.ceil(retryInMs / 1000));
  return `${seconds}s`;
}

/** Longest reason we will put in front of a user before clipping it. */
const SAVE_ERROR_MAX_CHARS = 120;

/**
 * Reduces a thrown store error to one readable line.
 *
 * The Tauri bridge hands back `Error` objects whose `toString()` is
 * `"Error: <message>"`, and a driver's message can be a multi-line SQLite trace
 * or `"null"` for a panic-less abort. Neither belongs in a tooltip: collapse
 * whitespace, drop the redundant prefix, and clip on a word boundary so the
 * pill still ends on something a user can act on.
 *
 * Returns `null` when there is nothing worth saying, so callers can fall back to
 * their generic copy rather than printing "undefined".
 */
export function formatSaveErrorReason(raw: string | null | undefined): string | null {
  if (typeof raw !== "string") return null;
  const stripped = raw
    .replace(/^\s*(?:uncaught\s*)?(?:error|panic)\s*:\s*/i, "")
    .replace(/\s+/g, " ")
    .trim();
  if (stripped.length === 0) return null;
  if (stripped.length <= SAVE_ERROR_MAX_CHARS) return stripped;
  const clipped = stripped.slice(0, SAVE_ERROR_MAX_CHARS);
  // Prefer the last space so we do not cut a word (or a path) in half.
  const boundary = clipped.lastIndexOf(" ");
  const cut = boundary > SAVE_ERROR_MAX_CHARS * 0.6 ? clipped.slice(0, boundary) : clipped;
  return `${cut.trimEnd()}…`;
}

/** " — disk full" style clause, or an empty string when there is no reason. */
function saveReasonClause(reason: string | null): string {
  return reason === null ? "" : ` Reason: ${reason}`;
}

/**
 * Builds the save indicator's copy from one resolver shared by the toolbar pill,
 * so the dot colour, the visible label, the tooltip and the screen-reader name
 * can never disagree — and so a failed autosave always tells the user which key
 * saves by hand instead of leaving an amber dot as the only clue.
 */
export function resolveSaveIndicator(input: SaveIndicatorInput): SaveIndicator {
  const failures = Math.max(0, Math.floor(input.consecutiveFailures ?? 0));
  const now = Number.isFinite(input.nowMs ?? NaN) ? (input.nowMs as number) : Date.now();

  if (!input.desktop) {
    return {
      tone: "muted",
      label: "Demo — not saved",
      ariaLabel: "Browser demo: edits are not written to a local store",
      title:
        "Browser demo — this build has no local store, so nothing is persisted. " +
        "Run the desktop app to save your workspace.",
      interactive: false,
    };
  }

  switch (input.state) {
    case "saving":
      return {
        tone: "success",
        label: "Saving…",
        ariaLabel: "Saving the workspace to the local store",
        title: "Writing the workspace to the local store…",
        interactive: false,
      };

    case "retrying": {
      const retryInMs = input.retryInMs ?? null;
      const countdown = retryInMs === null ? "shortly" : retrySecondsLabel(retryInMs);
      const reason = formatSaveErrorReason(input.lastError);
      return {
        tone: "warning",
        label: "Autosave failed",
        ariaLabel: `Autosave failed, retrying in ${countdown}. Press ${SAVE_SHORTCUT} to save now`,
        title:
          `Autosave could not write the workspace — retrying in ${countdown}. ` +
          `Your edits are still here; click to save now (${SAVE_SHORTCUT}).` +
          saveReasonClause(reason),
        interactive: true,
      };
    }

    case "failed": {
      // Once the ladder is exhausted only the user can recover, so the reason is
      // the difference between guessing and knowing: "disk full" needs a
      // different fix from "database is locked".
      const reason = formatSaveErrorReason(input.lastError);
      return {
        tone: "danger",
        label: "Autosave stopped",
        ariaLabel: `Autosave stopped after ${failures} attempts. Press ${SAVE_SHORTCUT} to save now`,
        title:
          `Autosave gave up after ${failures} failed attempt${failures === 1 ? "" : "s"}, ` +
          `so nothing is being written. Click to save now (${SAVE_SHORTCUT}) — ` +
          (reason === null
            ? "free disk space or restart the app if it keeps failing."
            : `the store said: ${reason}`),
        interactive: true,
      };
    }

    case "unsaved":
      return input.autoSaveEnabled
        ? {
            tone: "warning",
            label: "Unsaved",
            ariaLabel: "Unsaved edits — autosaving shortly",
            title: `Unsaved edits — autosaving shortly. Click to save now (${SAVE_SHORTCUT}).`,
            interactive: true,
          }
        : {
            tone: "warning",
            label: "Unsaved",
            ariaLabel: "Unsaved edits — autosave is off",
            title:
              `Unsaved edits — autosave is off, so nothing will be written on its own. ` +
              `Click to save now (${SAVE_SHORTCUT}) or re-enable it in Settings.`,
            interactive: true,
          };

    case "saved":
    default: {
      const at = input.lastSavedAt ?? null;
      const ago = at === null ? null : formatSaveAgoLabel(now - at);
      const label = ago === null ? "Saved" : `Saved ${ago}`;
      return {
        tone: "success",
        label,
        ariaLabel:
          ago === null
            ? "Workspace saved to the local store"
            : `Workspace saved to the local store, ${ago}`,
        title:
          ago === null
            ? `Workspace saved locally. ${SAVE_SHORTCUT} saves again.`
            : `Workspace saved locally, ${ago}. ${SAVE_SHORTCUT} saves again.`,
        interactive: true,
      };
    }
  }
}

export interface AutosaveNoticeInput {
  /** Consecutive failures after the attempt that just finished. */
  failures: number;
  /** Delay before the automatic retry; null when retries are exhausted. */
  retryInMs: number | null;
  /** True when this attempt succeeded after at least one earlier failure. */
  recovered: boolean;
  /** The store's last error, quoted verbatim in the give-up toast. */
  lastError?: string | null;
}

export interface AutosaveNotice {
  tone: "warning" | "success";
  message: string;
}

/**
 * Toast copy for autosave health. A retry loop that toasts every 1.5 s is worse
 * than no feedback at all, so the user hears about it exactly twice: once when
 * autosave first fails, and once when it recovers (or gives up for good).
 */
export function resolveAutosaveNotice(
  input: AutosaveNoticeInput
): AutosaveNotice | null {
  const failures = Math.max(0, Math.floor(input.failures));

  if (input.recovered) {
    return {
      tone: "success",
      message: "Autosave recovered — your edits are saved again",
    };
  }

  if (failures === 1) {
    const countdown =
      input.retryInMs === null ? "shortly" : retrySecondsLabel(input.retryInMs);
    return {
      tone: "warning",
      message: `Autosave failed — retrying in ${countdown}. ${SAVE_SHORTCUT} saves by hand`,
    };
  }

  if (failures > AUTOSAVE_RETRY_DELAYS_MS.length) {
    const reason = formatSaveErrorReason(input.lastError);
    return {
      tone: "warning",
      message:
        `Autosave stopped after ${failures} attempts — nothing is being written. ` +
        (reason === null ? "" : `${reason}. `) +
        `Save now (${SAVE_SHORTCUT}) from the project bar`,
    };
  }

  // Still retrying and we already said so: stay quiet.
  return null;
}

// ============================================================================
// Workspace load guard — an unreadable stored workspace is never silently
// replaced by an empty one
// ============================================================================

/**
 * Whether an automatic (silent) workspace write must be blocked while a
 * project's saved workspace failed to load. A manual save (`silent = false`)
 * is the user's explicit intent to replace the stored row, so it always
 * passes; only the debounced autosave, the failed-save retry, and the
 * project-switch flush are held back until then.
 */
export function guardBlocksAutomaticWrite(
  guardActive: boolean,
  silent: boolean
): boolean {
  return guardActive && silent;
}

/**
 * Toast shown when a project's stored workspace could not be read on open:
 * the Studio opens an empty workspace, but says so and promises the stored
 * copy stays untouched until a manual save replaces it on purpose.
 */
export function workspaceLoadGuardNotice(title: string): AutosaveNotice {
  return {
    tone: "warning",
    message:
      `Couldn't read the saved edits for “${title}” — opening an empty workspace. ` +
      `The stored copy is untouched, and autosave stays paused until you save by hand (${SAVE_SHORTCUT})`,
  };
}

/**
 * One-time toast for the first automatic write the guard blocks, so the
 * paused autosave is never mysterious: edits stay in memory, nothing is
 * written, and the escape hatch is named.
 */
export function guardWritePausedNotice(title: string): AutosaveNotice {
  return {
    tone: "warning",
    message:
      `Autosave is paused for “${title}” to protect the unreadable stored workspace — ` +
      `your edits stay in memory; save by hand (${SAVE_SHORTCUT}) to replace it on purpose`,
  };
}

/**
 * One-time toast for a project switch the pending-flush safety net refused:
 * the outgoing project's unsaved edits are not safely on disk — the load
 * guard is holding the unreadable row back, the store just refused the
 * write, or newer edits landed mid-write — so switching now would drop them.
 * The switch is blocked instead (nothing is mutated), and the toast carries
 * the one-click "Save & switch" escape hatch: the same manual save the guard
 * itself points to, so a blocked switch is never a dead end.
 */
export function blockedSwitchNotice(
  savedTitle: string,
  targetTitle: string
): AutosaveNotice {
  return {
    tone: "warning",
    message:
      `Unsaved edits in “${savedTitle}” are not saved yet, so switching to “${targetTitle}” was blocked — ` +
      `save by hand (${SAVE_SHORTCUT}) or use “Save & switch” to keep them`,
  };
}

// ============================================================================
// Default Lightweight Models Catalog (browser demo fallback; live Tauri uses listModels)
// ============================================================================

export function defaultLightweightModels(): DefaultModelSpec[] {
  return [
    {
      task: "asr",
      id: "whisper-base-q5_1",
      display_name: "Whisper Base (Q5_1)",
      task_label: "Speech-to-Text (ASR)",
      filename: "ggml-base-q5_1.bin",
      runtime: "whisper-rs (GGML)",
      license: "MIT",
      download_url:
        "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base-q5_1.bin",
      sha256: "",
      size_bytes: 59_707_625,
      tier: "mobile",
    },
    {
      task: "vad",
      id: "silero-vad-v5",
      display_name: "Silero VAD v5",
      task_label: "Voice Activity Detection",
      filename: "silero_vad.onnx",
      runtime: "ort (ONNX)",
      license: "MIT",
      download_url:
        "https://github.com/snakers4/silero-vad/raw/master/src/silero_vad/data/silero_vad.onnx",
      sha256: "",
      size_bytes: 2_204_103,
      tier: "mobile",
    },
    {
      task: "text_fixer",
      id: "qwen2.5-0.5b-instruct-q4_k_m",
      display_name: "Qwen2.5 0.5B Instruct (Q4_K_M)",
      task_label: "Subtitle Fixer LLM",
      filename: "Qwen2.5-0.5B-Instruct-Q4_K_M.gguf",
      runtime: "ggml / glossary",
      license: "Apache-2.0",
      download_url:
        "https://huggingface.co/bartowski/Qwen2.5-0.5B-Instruct-GGUF/resolve/main/Qwen2.5-0.5B-Instruct-Q4_K_M.gguf",
      sha256: "",
      size_bytes: 397_808_192,
      tier: "mobile",
    },
    {
      task: "text_fixer_tokenizer",
      id: "qwen2.5-0.5b-tokenizer",
      display_name: "Qwen2.5 0.5B Tokenizer",
      task_label: "Subtitle Fixer Tokenizer",
      filename: "qwen2.5-0.5b-tokenizer.json",
      runtime: "tokenizers (JSON)",
      license: "Apache-2.0",
      download_url:
        "https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct/resolve/main/tokenizer.json",
      sha256: "",
      size_bytes: 7_031_645,
      tier: "mobile",
    },
    {
      task: "face_detector",
      id: "yunet-2023mar",
      display_name: "YuNet 2023mar",
      task_label: "Face Detection",
      filename: "face_detection_yunet_2023mar.onnx",
      runtime: "ort (ONNX)",
      license: "MIT",
      download_url:
        "https://media.githubusercontent.com/media/opencv/opencv_zoo/main/models/face_detection_yunet/face_detection_yunet_2023mar.onnx",
      sha256: "",
      size_bytes: 232_589,
      tier: "mobile",
    },
    {
      task: "face_embedder",
      id: "sface-2021dec",
      display_name: "SFace 2021dec",
      task_label: "Creator Face Re-ID",
      filename: "face_recognition_sface_2021dec.onnx",
      runtime: "ort (ONNX)",
      license: "Apache-2.0",
      download_url:
        "https://media.githubusercontent.com/media/opencv/opencv_zoo/main/models/face_recognition_sface/face_recognition_sface_2021dec.onnx",
      sha256: "",
      size_bytes: 38_696_353,
      tier: "mobile",
    },
    {
      task: "plate_detector",
      id: "rtdetrv2-r18-plate",
      display_name: "RT-DETRv2 R18 Plate",
      task_label: "License Plate Detection",
      filename: "plate_rtdetr.onnx",
      runtime: "ort (ONNX)",
      license: "Apache-2.0",
      download_url:
        "https://huggingface.co/Topurrra/rtdetr-license-plate-detection-onnx/resolve/main/plate_rtdetr.onnx",
      sha256: "",
      size_bytes: 80_671_879,
      tier: "desktop",
    },
    {
      task: "screen_ocr_det",
      id: "ppocrv4-mobile-det",
      display_name: "PP-OCRv4 Mobile Det",
      task_label: "Screen PII Text Detect",
      filename: "ch_PP-OCRv4_det_infer.onnx",
      runtime: "ort (ONNX)",
      license: "Apache-2.0",
      download_url:
        "https://huggingface.co/SWHL/RapidOCR/resolve/main/PP-OCRv4/ch_PP-OCRv4_det_infer.onnx",
      sha256: "",
      size_bytes: 4_745_517,
      tier: "mobile",
    },
    {
      task: "screen_ocr_rec",
      id: "ppocrv3-mobile-en-rec",
      display_name: "PP-OCRv3 Mobile Rec",
      task_label: "Screen PII Text Read",
      filename: "en_PP-OCRv3_rec_infer.onnx",
      runtime: "ort (ONNX)",
      license: "Apache-2.0",
      download_url:
        "https://huggingface.co/SWHL/RapidOCR/resolve/main/PP-OCRv3/en_PP-OCRv3_rec_infer.onnx",
      sha256: "",
      size_bytes: 8_967_018,
      tier: "mobile",
    },
  ];
}

// ============================================================================
// Personal Glossary transfer (export / import)
// ============================================================================

/** Maximum number of terms a single glossary import file may contribute. */
export const GLOSSARY_IMPORT_MAX_TERMS = 1000;

/** One spoken-variant → preferred-term mapping in a transfer file. */
export interface GlossaryTransferTerm {
  spoken_variant: string;
  preferred_term: string;
}

export interface GlossaryImportPlan {
  /** True when the file parsed into at least one usable term. */
  ok: boolean;
  /** Fatal reason the file could not be read (invalid JSON, wrong shape…); null when the file itself was readable. */
  error: string | null;
  /** Terms to upsert, trimmed and de-duplicated case-insensitively (a later term in the file wins over an earlier one with the same spoken variant). */
  accepted: GlossaryTransferTerm[];
  /** Accepted terms whose spoken variant is new to the glossary. */
  added: GlossaryTransferTerm[];
  /** Accepted terms whose spoken variant already exists and will be re-pointed. */
  updated: GlossaryTransferTerm[];
  /** Entries dropped for being blank, malformed, or non-string. */
  skipped: number;
  /** True when the file held more usable terms than `GLOSSARY_IMPORT_MAX_TERMS` allows. */
  truncated: boolean;
}

/** Serializes glossary terms into the portable `tinycut-glossary` JSON file. */
export function buildGlossaryExport(terms: GlossaryEntry[]): string {
  // De-duplicate case-insensitively with the same rule as import: when the
  // same spoken variant appears twice, the later row wins but keeps its slot.
  const out: GlossaryTransferTerm[] = [];
  const indexByKey = new Map<string, number>();
  for (const t of terms) {
    const spoken = (t.spoken_variant ?? "").trim();
    const preferred = (t.preferred_term ?? "").trim();
    if (!spoken || !preferred) continue;
    const key = spoken.toLowerCase();
    const prev = indexByKey.get(key);
    if (prev !== undefined) {
      out[prev] = { spoken_variant: spoken, preferred_term: preferred };
      continue;
    }
    indexByKey.set(key, out.length);
    out.push({ spoken_variant: spoken, preferred_term: preferred });
  }
  return `${JSON.stringify(
    { format: "tinycut-glossary", version: 1, terms: out },
    null,
    2
  )}\n`;
}

/**
 * Validates and plans a glossary import file against the current glossary.
 * Accepts the canonical `{ format, version, terms }` object or a bare array
 * of terms; malformed entries are counted as skipped instead of failing the
 * whole file, and the plan separates genuinely new terms from re-pointed ones.
 */
export function planGlossaryImport(
  raw: string,
  existing: GlossaryEntry[]
): GlossaryImportPlan {
  const empty: GlossaryImportPlan = {
    ok: false,
    error: null,
    accepted: [],
    added: [],
    updated: [],
    skipped: 0,
    truncated: false,
  };
  const text = (raw ?? "").trim();
  if (!text) {
    return { ...empty, error: "The glossary file is empty." };
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    return { ...empty, error: "The glossary file is not valid JSON." };
  }
  let rawTerms: unknown;
  if (Array.isArray(parsed)) {
    rawTerms = parsed;
  } else if (parsed !== null && typeof parsed === "object") {
    const candidate = (parsed as Record<string, unknown>).terms;
    if (candidate !== undefined && !Array.isArray(candidate)) {
      return { ...empty, error: "The glossary file's \"terms\" field is not a list." };
    }
    rawTerms = candidate;
  } else {
    return { ...empty, error: "The glossary file does not contain a terms list." };
  }
  if (!Array.isArray(rawTerms) || rawTerms.length === 0) {
    return { ...empty, error: "The glossary file does not contain any terms." };
  }

  // De-duplicate case-insensitively; a later term in the file wins.
  const byKey = new Map<string, GlossaryTransferTerm>();
  let skipped = 0;
  for (const entry of rawTerms) {
    if (entry === null || typeof entry !== "object" || Array.isArray(entry)) {
      skipped += 1;
      continue;
    }
    const spokenRaw = (entry as Record<string, unknown>).spoken_variant;
    const preferredRaw = (entry as Record<string, unknown>).preferred_term;
    if (typeof spokenRaw !== "string" || typeof preferredRaw !== "string") {
      skipped += 1;
      continue;
    }
    const spoken = spokenRaw.trim();
    const preferred = preferredRaw.trim();
    if (!spoken || !preferred) {
      skipped += 1;
      continue;
    }
    byKey.set(spoken.toLowerCase(), { spoken_variant: spoken, preferred_term: preferred });
  }

  const existingKeys = new Set(
    existing.map((e) => (e.spoken_variant ?? "").trim().toLowerCase()).filter(Boolean)
  );
  let truncated = false;
  const accepted: GlossaryTransferTerm[] = [];
  const added: GlossaryTransferTerm[] = [];
  const updated: GlossaryTransferTerm[] = [];
  for (const term of byKey.values()) {
    if (accepted.length >= GLOSSARY_IMPORT_MAX_TERMS) {
      truncated = true;
      break;
    }
    accepted.push(term);
    if (existingKeys.has(term.spoken_variant.toLowerCase())) {
      updated.push(term);
    } else {
      added.push(term);
    }
  }

  return {
    ok: accepted.length > 0,
    error:
      accepted.length > 0
        ? null
        : skipped > 0
          ? "The glossary file holds no usable terms (both a spoken variant and a preferred term are required on every row)."
          : "The glossary file does not contain any terms.",
    accepted,
    added,
    updated,
    skipped,
    truncated,
  };
}

/** Merges an accepted import plan into the in-memory glossary (browser demo path). */
export function mergeGlossaryImport(
  existing: GlossaryEntry[],
  plan: GlossaryImportPlan
): GlossaryEntry[] {
  let next = [...existing];
  for (const term of plan.accepted) {
    const key = term.spoken_variant.toLowerCase();
    const idx = next.findIndex(
      (e) => (e.spoken_variant ?? "").trim().toLowerCase() === key
    );
    if (idx >= 0) {
      next = next.map((e, i) =>
        i === idx ? { ...e, preferred_term: term.preferred_term } : e
      );
    } else {
      next = [...next, { ...term, hit_count: 1 }];
    }
  }
  return next;
}

/** One-line summary of an import plan for the toast that follows it. */
export function formatGlossaryImportToast(plan: GlossaryImportPlan): string {
  if (!plan.ok) return "";
  const parts: string[] = [];
  if (plan.added.length > 0) {
    parts.push(`${plan.added.length} new`);
  }
  if (plan.updated.length > 0) {
    parts.push(`${plan.updated.length} updated`);
  }
  let msg = `Imported ${parts.join(" and ")} glossary term${
    plan.accepted.length === 1 ? "" : "s"
  }.`;
  if (plan.skipped > 0) {
    msg += ` ${plan.skipped} malformed row${plan.skipped === 1 ? "" : "s"} skipped.`;
  }
  if (plan.truncated) {
    msg += ` Capped at ${GLOSSARY_IMPORT_MAX_TERMS} terms.`;
  }
  return msg;
}

// ============================================================================
// Subtitle import (SRT / WebVTT / ASS / TinyCut JSON) — bring an existing transcript into Studio
// ============================================================================

/** One cue recovered from an imported SubRip, WebVTT, ASS/SSA, or TinyCut JSON file. */
export interface SubtitleImportCue {
  start_ms: number;
  end_ms: number;
  /** Cue text with inline tags stripped, lines kept, blank lines dropped. */
  text: string;
  /**
   * Speaker label for the cue: the first WebVTT `<v Name>` voice span, or for
   * ASS/SSA the Dialogue line's `Name` field, trimmed; `null` when the file
   * carries no (safe) label. Mirrors the `<v Speaker>` tags `renderExportLocal`
   * writes on export, so exporting and re-importing a VTT round-trips speaker
   * labels.
   */
  speaker: string | null;
  /**
   * ASR word-level timings preserved from TinyCut's own machine-readable
   * `.json` transcript export (already sanitized against the persisted
   * schema). `undefined` for SRT / WebVTT / ASS imports, whose files carry no
   * word timings — the file is the ASR record for those formats.
   */
  words?: WordTiming[];
}

export interface SubtitleImportResult {
  ok: boolean;
  /** Detected source format; `null` when the file has no recognizable content. */
  format: "srt" | "vtt" | "ass" | "tinycut-json" | null;
  cues: SubtitleImportCue[];
  /** Blocks that could not become a cue (no/bad timing, end before start). */
  skipped: number;
  error: string | null;
}

/**
 * Parses one SubRip/WebVTT timestamp into milliseconds. Accepts the SRT
 * `HH:MM:SS,mmm` shape, the WebVTT `HH:MM:SS.mmm` shape, and WebVTT's
 * hour-optional `MM:SS.mmm`. The fraction (`[.,]` + 1–3 digits) is optional:
 * WebVTT's own parsers (browsers, ffmpeg) treat `.mmm` as optional, so
 * real-world captions like `00:01 --> 00:03` import instead of having every
 * block rejected as an invalid timing line; the shared SRT grammar gains the
 * same tolerance. Returns `null` for anything else.
 */
function parseSubtitleTimestamp(raw: string): number | null {
  const m =
    /^(\d{1,2}):(\d{1,2}):(\d{1,2})(?:[,.](\d{1,3}))?$/.exec(raw) ??
    /^(\d{1,2}):(\d{1,2})(?:[,.](\d{1,3}))?$/.exec(raw);
  if (!m) return null;
  let hours: number;
  let minutes: number;
  let seconds: number;
  let millis: number;
  if (m.length === 5) {
    hours = Number(m[1]);
    minutes = Number(m[2]);
    seconds = Number(m[3]);
    millis = m[4] ? Number(m[4].padEnd(3, "0")) : 0;
  } else {
    hours = 0;
    minutes = Number(m[1]);
    seconds = Number(m[2]);
    millis = m[3] ? Number(m[3].padEnd(3, "0")) : 0;
  }
  if (minutes > 59 || seconds > 59 || millis > 999) return null;
  return ((hours * 60 + minutes) * 60 + seconds) * 1000 + millis;
}

/**
 * `HH:MM:SS[,.]mmm` or `MM:SS[,.]mmm` — either shape with or without the
 * fraction — on both sides of a `-->` separator. The fraction stays
 * optional here for the same reason as in `parseSubtitleTimestamp`; the
 * embedded-timestamp tag regex below has always been equally lenient.
 */
const SUBTITLE_TIMING_RE =
  /^(\d{1,2}:\d{1,2}:\d{1,2}(?:[,.]\d{1,3})?|\d{1,2}:\d{1,2}(?:[,.]\d{1,3})?)\s*-->\s*(\d{1,2}:\d{1,2}:\d{1,2}(?:[,.]\d{1,3})?|\d{1,2}:\d{1,2}(?:[,.]\d{1,3})?)/;

/**
 * Inline presentation tags (`<i>`, `<v Name>`, `<c.yellow>`) are dropped; the
 * words stay. Only the tags the WebVTT/SSA specs define are matched —
 * formatting (`<b>`, `<i>`, `<u>`, `<ruby>`/`<rt>`, `<vp>`), class tags
 * (`<c>`, `<c.class>`), voice spans (`<v Name>`), and embedded cue
 * timestamps (`<00:00.000>`) — because caption text is user content: an
 * earlier `/<[^<>]*>/` rule silently destroyed legitimate literals like
 * `if a < b and c > d` on import, so anything not shaped like a known tag
 * now survives verbatim.
 */
const SUBTITLE_PRESENTATION_TAG_RE =
  /<\/?(?:b|i|u|ruby|rt|vp|c(?:\.[A-Za-z0-9_-]+)?|v(?:\s[^<>]*)?|\d{1,3}:\d{2}(?::\d{2})?(?:[.,]\d{1,3})?)>/g;

function stripSubtitleMarkup(text: string): string {
  return text
    .replace(SUBTITLE_PRESENTATION_TAG_RE, "")
    .replace(/\u00a0/g, " ");
}

/**
 * First WebVTT `<v Name>` voice span in a cue block's raw lines. The name is
 * sanitized exactly like the exporter's `safe_vtt_voice`: non-empty after
 * trim, at most 64 characters, no `<`, `>`, CR/LF, tab, or control
 * characters — anything else yields `null` so arbitrary file metadata never
 * becomes a speaker label. An empty name (`<v >`) is invalid WebVTT and
 * carries no speaker either. The separator after `<v` is ASCII space/tab
 * only: JS `\s` — like JS `.trim()` — also matches U+FEFF, which the
 * exporter's Rust `str::trim` keeps as part of the name, so swallowing it
 * here would silently drop a BOM character the exporter deliberately wrote.
 */
function extractSubtitleVoiceSpan(lines: string[]): string | null {
  for (const raw of lines) {
    const m = /<v[ \t]*([^<>\n]*)>/.exec(raw);
    if (!m) continue;
    const name = rustTrim(m[1] ?? "");
    if (isSafeVoiceSpanName(name)) {
      return name;
    }
    return null; // the first voice span wins, even when unsafe
  }
  return null;
}

/**
 * Cue text of a block: markup stripped, blank lines dropped, lines joined
 * with `\n`. Line edges are trimmed with Rust White_Space parity
 * (`rustTrim`), so a U+FEFF the exporters keep survives re-import — JS
 * `.trim()` would silently drop it (see the U+FEFF tests in
 * subtitleImport.test.ts).
 */
function subtitleBlockText(lines: string[]): string {
  return rustTrim(
    lines
      .map((l) => rustTrim(stripSubtitleMarkup(l)))
      .filter((l) => l.length > 0)
      .join("\n")
  );
}

/** Parses one ASS/SSA `H:MM:SS.cc` timestamp into milliseconds. */
function parseAssTimestamp(raw: string): number | null {
  const m = /^(\d{1,2}):(\d{1,2}):(\d{1,2})(?:[.,](\d{1,3}))?$/.exec(
    raw.trim()
  );
  if (!m) return null;
  const hours = Number(m[1]);
  const minutes = Number(m[2]);
  const seconds = Number(m[3]);
  // ASS resolution is centiseconds; a shorter fraction still scales to ms.
  const millis = m[4] ? Number(m[4].padEnd(3, "0")) : 0;
  if (minutes > 59 || seconds > 59 || millis > 999) return null;
  return ((hours * 60 + minutes) * 60 + seconds) * 1000 + millis;
}

/** Sanitizes a candidate ASS `Name` speaker label like `extractSubtitleVoiceSpan` does. */
function safeSpeakerLabel(raw: string): string | null {
  const name = rustTrim(raw);
  return isSafeVoiceSpanName(name) ? name : null;
}

/**
 * Plain text of an ASS/SSA Dialogue payload: hard spaces become spaces, `\N`
 * line breaks split lines, override blocks `{…}` (positioning, karaoke, style
 * overrides) are dropped, and HTML-ish tags (`<i>`) are stripped like WebVTT.
 *
 * Both ASS writers — Rust `export_ass_with_style` and the web previewer —
 * escape literal braces as `\{`/`\}` so code-flavoured transcript text cannot
 * corrupt the Dialogue fields. The stripper therefore runs in one
 * left-to-right pass that restores `\{`/`\}` to literal braces *before* the
 * same pass can read a `{` as an override-block start. Without it an exported
 * cue like `if a \{b\} then` re-imported as `if a \ then` (the old override
 * regex matched `{b\}` and left a stray backslash behind, silently eating the
 * braces the exporter deliberately escaped). An unescaped `{…}` is still an
 * override block and drops exactly as before.
 *
 * Line edges are trimmed with Rust White_Space parity (`rustTrim`), so a
 * U+FEFF the exporters keep survives re-import, exactly like
 * `subtitleBlockText`.
 */
function assDialogueTextToPlain(text: string): string {
  return rustTrim(
    text
      .replace(/\\h/g, " ")
      .replace(/\\[nN]/g, "\n")
      .replace(/\\([{}])|\{[^}]*\}/g, (_match: string, escaped: string | undefined) =>
        escaped !== undefined ? escaped : ""
      )
      .split("\n")
      .map((l) => rustTrim(stripSubtitleMarkup(l)))
      .filter((l) => l.length > 0)
      .join("\n")
  );
}

/** Splits an ASS Dialogue line into its 9 fixed fields plus the raw text tail. */
function splitAssDialogue(rest: string): string[] | null {
  const fields: string[] = [];
  let cursor = rest;
  for (let i = 0; i < 9; i += 1) {
    const comma = cursor.indexOf(",");
    if (comma === -1) return null; // fewer than 9 separators: not a Dialogue line
    fields.push(cursor.slice(0, comma));
    cursor = cursor.slice(comma + 1);
  }
  fields.push(cursor); // the text tail keeps any commas it contains
  return fields;
}

/**
 * Parses an ASS/SSA script into importable cues from its `Dialogue:` events.
 * `[Script Info]` / `[V4+ Styles]` / `[Fonts]` / `[Graphics]` sections and
 * `Comment:` lines are ignored; a Dialogue line with an unparseable timestamp
 * or an end at/before its start counts in `skipped`, and a Dialogue whose
 * text is empty after tag stripping is dropped silently.
 */
function parseAssImport(normalized: string): SubtitleImportResult {
  const cues: SubtitleImportCue[] = [];
  let skipped = 0;
  for (const rawLine of normalized.split("\n")) {
    const line = rawLine.trim();
    if (line.length === 0 || /^Comment:/i.test(line)) continue;
    const m = /^Dialogue\s*:\s*(.*)$/i.exec(line);
    if (!m) continue; // section headers, Format:/Style: lines, key: value pairs
    const fields = splitAssDialogue(m[1] ?? "");
    if (!fields) {
      skipped += 1;
      continue;
    }
    const [, startRaw, endRaw, , name] = fields;
    const start = parseAssTimestamp(startRaw ?? "");
    const end = parseAssTimestamp(endRaw ?? "");
    if (start === null || end === null || end <= start) {
      skipped += 1;
      continue;
    }
    const text = assDialogueTextToPlain(fields[9] ?? "");
    if (text.length === 0) continue; // empty cue: dropped without counting
    cues.push({
      start_ms: start,
      end_ms: end,
      text,
      speaker: safeSpeakerLabel(name ?? ""),
    });
  }

  if (cues.length === 0) {
    return {
      ok: false,
      format: "ass",
      cues: [],
      skipped,
      error:
        skipped > 0
          ? "No usable cues: every Dialogue line in the file had an invalid timing."
          : "No subtitle cues found in that file.",
    };
  }

  cues.sort((a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms);
  return { ok: true, format: "ass", cues, skipped, error: null };
}

/**
 * Parses an SRT or WebVTT document into importable cues.
 *
 * Detection: a document whose first non-empty line is `WEBVTT` is read as
 * WebVTT (header options, `NOTE` / `STYLE` / `REGION` blocks and cue
 * identifiers are skipped); anything else is read as SubRip (an optional
 * numeric index line per block). Both accept comma or dot milliseconds and
 * WebVTT's hour-optional timestamps; positioning directives after the end
 * timestamp (`X1:…`, `align:…`) are ignored. Cues come back sorted
 * chronologically (stable, so equal starts keep file order); blocks with no
 * parseable timing or an end at/before their start are counted in `skipped`,
 * and blocks whose text is empty are dropped silently. The first WebVTT
 * `<v Name>` voice span of a cue becomes its `speaker` (same sanitization as
 * the exporter); remaining inline tags are stripped. The transcript's ASR
 * record stays honest downstream: the importer stores the cue text as both
 * `raw_asr` and `text` with no word timings.
 */
export function parseSubtitleImport(raw: string): SubtitleImportResult {
  const empty: SubtitleImportResult = {
    ok: false,
    format: null,
    cues: [],
    skipped: 0,
    error: null,
  };
  const normalized = raw.replace(/^\uFEFF/, "").replace(/\r\n?/g, "\n");
  // An ASS/SSA script announces itself with a `[Script Info]` header line.
  const firstLine =
    normalized
      .split("\n")
      .map((l) => l.trim())
      .find((l) => l.length > 0) ?? "";
  if (/^\[Script Info\]/i.test(firstLine)) {
    return parseAssImport(normalized);
  }
  // TinyCut's own machine-readable transcript JSON announces itself as an object.
  if (firstLine.startsWith("{")) {
    return parseTinyCutJsonImport(normalized);
  }
  // A bare `[` opener is a JSON-array attempt: when it parses as JSON it is
  // refused as a transcript below; when it does not, the file stays ordinary
  // (malformed) subtitle text and falls through to the SRT/VTT path.
  if (firstLine.startsWith("[")) {
    try {
      JSON.parse(normalized);
      return parseTinyCutJsonImport(normalized);
    } catch {
      // not JSON after all — parse it as subtitles
    }
  }
  const blocks = normalized
    .split(/\n[ \t]*\n/)
    .map((b) => b.split("\n"))
    .filter((lines) => lines.some((l) => l.trim().length > 0));
  if (blocks.length === 0) {
    return { ...empty, error: "The subtitle file is empty." };
  }

  const isVtt = /^WEBVTT([\s]|$)/.test(blocks[0][0]?.trim() ?? "");
  const format: "srt" | "vtt" = isVtt ? "vtt" : "srt";

  const cues: SubtitleImportCue[] = [];
  let skipped = 0;
  for (const lines of blocks) {
    const first = (lines[0] ?? "").trim();
    if (
      isVtt &&
      (/^WEBVTT([\s]|$)/.test(first) ||
        /^NOTE\b/.test(first) ||
        /^STYLE\b/.test(first) ||
        /^REGION\b/.test(first))
    ) {
      continue; // header / annotation blocks are not cues and not errors
    }
    const timingIdx = lines.findIndex((l) => SUBTITLE_TIMING_RE.test(l.trim()));
    if (timingIdx === -1) {
      skipped += 1;
      continue;
    }
    const m = SUBTITLE_TIMING_RE.exec(lines[timingIdx].trim())!;
    const start = parseSubtitleTimestamp(m[1]);
    const end = parseSubtitleTimestamp(m[2]);
    if (start === null || end === null || end <= start) {
      skipped += 1;
      continue;
    }
    const cueLines = lines.slice(timingIdx + 1);
    const speaker = extractSubtitleVoiceSpan(cueLines);
    const text = subtitleBlockText(cueLines);
    if (text.length === 0) {
      continue; // empty cue: dropped without counting as malformed
    }
    cues.push({ start_ms: start, end_ms: end, text, speaker });
  }

  if (cues.length === 0) {
    return {
      ok: false,
      format,
      cues: [],
      skipped,
      error:
        skipped > 0
          ? "No usable cues: every block in the file had a missing or invalid timing line."
          : "No subtitle cues found in that file.",
    };
  }

  cues.sort((a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms);
  return { ok: true, format, cues, skipped, error: null };
}

/**
 * Same 32 MiB ceiling the portable project file applies, enforced before
 * `JSON.parse` so a runaway file never spends the tab's memory parsing.
 */
const SUBTITLE_JSON_MAX_CHARS = 32 * 1024 * 1024;

/** The transcript-JSON schema version this importer reads (the one `export_json` writes). */
const TRANSCRIPT_JSON_IMPORT_VERSION = 1;

/**
 * Parses TinyCut's own machine-readable transcript JSON (the `.json` export:
 * `{ "version": 1, "locale": …, "cues": [ … ] }`) into importable cues.
 *
 * Every field is read as untrusted: a cue survives only with whole-millisecond
 * `start_ms`/`end_ms` timings whose end passes its start and non-empty text
 * after trimming and dropping blank lines; a malformed cue counts in `skipped`
 * instead of failing the file. The `speaker` goes through the same
 * `safeSpeakerLabel` sanitization as the SRT/VTT/ASS paths, and `words` through
 * the same `sanitizeWordTimings` the project-file import uses, so a hand-
 * edited or foreign document can never smuggle a bad word row into karaoke
 * highlight or the narrowed beep windows. Cues come back sorted
 * chronologically (stable, so equal starts keep file order).
 *
 * A document that is not JSON at all, is not an object, misses the `version`
 * field, carries an unsupported version, or has no `cues` array is refused
 * with a clear error — never silently read as an empty transcript.
 */
function parseTinyCutJsonImport(normalized: string): SubtitleImportResult {
  const fail = (error: string): SubtitleImportResult => ({
    ok: false,
    format: "tinycut-json",
    cues: [],
    skipped: 0,
    error,
  });
  if (normalized.length > SUBTITLE_JSON_MAX_CHARS) {
    return fail("The transcript JSON is too large to import (32 MiB limit).");
  }
  let doc: unknown;
  try {
    doc = JSON.parse(normalized);
  } catch {
    return fail("The file could not be parsed as JSON.");
  }
  if (!isPlainObject(doc)) {
    return fail("The transcript JSON is not a JSON object.");
  }
  if (doc.version === undefined) {
    return fail(
      `The transcript JSON is missing its \`version\` field (TinyCut writes version ${TRANSCRIPT_JSON_IMPORT_VERSION}).`
    );
  }
  if (doc.version !== TRANSCRIPT_JSON_IMPORT_VERSION) {
    return fail(
      `Unsupported transcript JSON version: ${JSON.stringify(doc.version)}. TinyCut reads version ${TRANSCRIPT_JSON_IMPORT_VERSION}.`
    );
  }
  if (!Array.isArray(doc.cues)) {
    return fail("The transcript JSON has no `cues` array.");
  }

  const cues: SubtitleImportCue[] = [];
  let skipped = 0;
  for (const rawCue of doc.cues) {
    if (!isPlainObject(rawCue)) {
      skipped += 1;
      continue;
    }
    const start = nonNegativeInt(rawCue.start_ms);
    const end = nonNegativeInt(rawCue.end_ms);
    if (start === null || end === null || end <= start) {
      skipped += 1;
      continue;
    }
    if (typeof rawCue.text !== "string") {
      skipped += 1;
      continue;
    }
    const text = rawCue.text
      .replace(/\r\n?/g, "\n")
      .split("\n")
      .map((l) => rustTrim(l))
      .filter((l) => l.length > 0)
      .join("\n");
    if (text.length === 0) {
      skipped += 1;
      continue;
    }
    const words = sanitizeWordTimings(rawCue.words).filter(
      (w) => w.end_ms >= w.start_ms
    );
    const cue: SubtitleImportCue = {
      start_ms: start,
      end_ms: end,
      text,
      speaker:
        typeof rawCue.speaker === "string"
          ? safeSpeakerLabel(rawCue.speaker)
          : null,
    };
    if (words.length > 0) cue.words = words;
    cues.push(cue);
  }

  if (cues.length === 0) {
    return {
      ok: false,
      format: "tinycut-json",
      cues: [],
      skipped,
      error:
        skipped > 0
          ? "No usable cues: every entry in `cues` had an invalid timing or text."
          : "The transcript JSON carries no cues.",
    };
  }

  cues.sort((a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms);
  return { ok: true, format: "tinycut-json", cues, skipped, error: null };
}

/** One-line summary of a subtitle import for the toast that follows it. */
export function describeSubtitleImport(
  result: SubtitleImportResult,
  fileName: string
): string {
  const n = result.cues.length;
  let msg = `Imported ${n} subtitle ${n === 1 ? "cue" : "cues"} from ${fileName}.`;
  if (result.skipped > 0) {
    msg += ` ${result.skipped} malformed block${result.skipped === 1 ? "" : "s"} skipped.`;
  }
  const withWords = result.cues.filter((c) => (c.words?.length ?? 0) > 0).length;
  if (withWords > 0) {
    msg += ` ${withWords} cue${withWords === 1 ? "" : "s"} restored word-level timings.`;
  }
  return msg;
}

// ============================================================================
// Preview Proxy Cache Storage (Settings → General & Workspace → free up space)
// ============================================================================

/** The slice of a `PreviewCacheUsageInfo` the UI actually reads. */
export interface PreviewCacheUsageLike {
  proxy_files: number;
  proxy_bytes: number;
  temp_files: number;
  temp_bytes: number;
}

/** The slice of a `PreviewCacheClearResult` the UI actually reads. */
export interface PreviewCacheClearResultLike {
  freed_bytes: number;
  removed_proxies: number;
  removed_temp_files: number;
}

/** Formats a byte count for the cache row with binary units and one decimal below 10. */
export function formatCacheBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  if (unit === 0) return `${Math.round(value)} ${units[unit]}`;
  const text = value >= 10 ? Math.round(value).toString() : value.toFixed(1);
  return `${text} ${units[unit]}`;
}

/**
 * One-line disk footprint for the settings row: proxies first (they are the space
 * hogs), then orphaned temp files. Finished waveform rows are intentionally absent —
 * the purge keeps them, so the figure never suggests otherwise.
 */
export function describePreviewCacheUsage(usage: PreviewCacheUsageLike): string {
  const proxies = Number.isFinite(usage.proxy_files) ? Math.max(0, Math.floor(usage.proxy_files)) : 0;
  const proxyBytes = Number.isFinite(usage.proxy_bytes) ? Math.max(0, usage.proxy_bytes) : 0;
  const temps = Number.isFinite(usage.temp_files) ? Math.max(0, Math.floor(usage.temp_files)) : 0;
  const tempBytes = Number.isFinite(usage.temp_bytes) ? Math.max(0, usage.temp_bytes) : 0;

  if (proxies === 0 && temps === 0) return "Preview cache is empty";
  const parts: string[] = [];
  if (proxies > 0) {
    parts.push(`${proxies} ${proxies === 1 ? "proxy" : "proxies"} · ${formatCacheBytes(proxyBytes)}`);
  }
  if (temps > 0) {
    parts.push(`${temps} temp ${temps === 1 ? "file" : "files"} · ${formatCacheBytes(tempBytes)}`);
  }
  return parts.join(" · ");
}

export interface PreviewCacheClearNotice {
  tone: "info" | "success";
  message: string;
}

/**
 * Turns a purge result into the toast the user is told. An empty cache reads as
 * a quiet "already empty" info, never as a failed clear; a real purge counts
 * exactly what the sweep deleted (proxies and orphaned temps alike).
 */
export function resolvePreviewCacheClearNotice(
  result: PreviewCacheClearResultLike
): PreviewCacheClearNotice {
  const freed = Number.isFinite(result.freed_bytes) ? Math.max(0, result.freed_bytes) : 0;
  const proxies = Number.isFinite(result.removed_proxies) ? Math.max(0, Math.floor(result.removed_proxies)) : 0;
  const temps = Number.isFinite(result.removed_temp_files) ? Math.max(0, Math.floor(result.removed_temp_files)) : 0;

  if (freed === 0 && proxies === 0 && temps === 0) {
    return { tone: "info", message: "Preview cache is already empty — nothing to free up." };
  }
  const removed: string[] = [];
  if (proxies > 0) {
    removed.push(`${proxies} ${proxies === 1 ? "proxy" : "proxies"}`);
  }
  if (temps > 0) {
    removed.push(`${temps} temp ${temps === 1 ? "file" : "files"}`);
  }
  return {
    tone: "success",
    message: `Freed ${formatCacheBytes(freed)} from the preview cache (${removed.join(" and ")} removed). Proxies rebuild automatically the next time each clip is opened.`,
  };
}

// ============================================================================
// Portable project transfer (export / import)
// ============================================================================

/** Marker every TinyCut project transfer file carries in its `format` field. */
export const PROJECT_TRANSFER_FORMAT = "tinycut-project";

/** Transfer-file schema version written by this build. */
export const PROJECT_TRANSFER_VERSION = 1;

/**
 * Largest project transfer file accepted on import. A project file holds a
 * transcript, tracks, and cuts — text only, never media bytes — so 32 MiB is
 * far beyond any real workspace; the cap only keeps a misdirected video or a
 * corrupted file from being parsed whole.
 */
export const PROJECT_TRANSFER_MAX_BYTES = 32 * 1024 * 1024;

/** Shield settings an imported workspace falls back to when its own are unusable. */
const IMPORT_DEFAULT_SHIELD_CONFIG: ShieldConfig = {
  detect_plates: true,
  detect_faces: true,
  detect_screen_pii: true,
  detect_qr: true,
  blur_style: "gaussian",
  spatial_padding_ratio: 0.1,
  temporal_padding_frames: 3,
};

export interface ProjectImportPlan {
  /** True when the file parsed into a usable project row. */
  ok: boolean;
  /** Fatal reason the file could not be imported (wrong format, newer version…); null when importable. */
  error: string | null;
  /** The project to insert: fresh id, normalized title, sanitized media row. Null when `!ok`. */
  project: Project | null;
  /** Workspace remapped onto the fresh project id; null when the file carried none (or an unusable one). */
  workspace: ProjectWorkspaceState | null;
  /** Non-fatal notes for the toast: malformed sections dropped, defaults filled in. */
  notes: string[];
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function finiteNumber(raw: unknown, fallback: number): number {
  return typeof raw === "number" && Number.isFinite(raw) ? raw : fallback;
}

function nonEmptyString(raw: unknown): string | null {
  return typeof raw === "string" && raw.trim().length > 0 ? raw.trim() : null;
}

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/** True when `value` is a canonical UUID string (Rust `Uuid` accepts no other shape). */
function isUuid(value: unknown): value is string {
  return typeof value === "string" && UUID_RE.test(value);
}

/**
 * A non-negative integer, the exact set of numbers a Rust `u64` field accepts
 * (serde refuses negatives and fractional floats), or `null`.
 */
function nonNegativeInt(raw: unknown): number | null {
  return typeof raw === "number" && Number.isInteger(raw) && raw >= 0 ? raw : null;
}

function finiteNumberOrNull(raw: unknown): number | null {
  return typeof raw === "number" && Number.isFinite(raw) ? raw : null;
}

/** Rust `Option<String>`: a string stays, anything else reads as `None`. */
function nullableString(raw: unknown): string | null {
  return typeof raw === "string" ? raw : null;
}

const CUT_REASONS: readonly CutReason[] = ["silence", "repeated_take", "manual"];
const REDACTION_KINDS: readonly RedactionKind[] = [
  "license_plate",
  "face",
  "screen_pii",
  "qr_code",
];

/** Derives a safe `<slug>.tinycut-project.json` filename from a project title. */
export function projectTransferFilename(title: string): string {
  const slug = normalizeProjectTitle(title, "project")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 60)
    .replace(/-+$/g, "");
  return `${slug.length > 0 ? slug : "project"}.tinycut-project.json`;
}

/**
 * Serializes a project and its saved workspace into the portable
 * `tinycut-project` JSON file. The workspace is optional: exporting a project
 * with no saved edits still produces a valid file that re-imports as a bare
 * project row.
 */
export function buildProjectTransfer(
  project: Project,
  workspace: ProjectWorkspaceState | null
): string {
  return `${JSON.stringify(
    {
      format: PROJECT_TRANSFER_FORMAT,
      version: PROJECT_TRANSFER_VERSION,
      exported_at: new Date().toISOString(),
      project,
      workspace: workspace ?? null,
    },
    null,
    2
  )}\n`;
}

/**
 * Rebuilds word timings from untrusted JSON: only well-formed `WordTiming`
 * entries survive (Rust rejects a segment whose `words` row has a missing or
 * wrongly-typed field, so one bad row must never take the whole segment down).
 */
function sanitizeWordTimings(raw: unknown): WordTiming[] {
  if (!Array.isArray(raw)) return [];
  const words: WordTiming[] = [];
  for (const w of raw) {
    if (!isPlainObject(w)) continue;
    const start = nonNegativeInt(w.start_ms);
    const end = nonNegativeInt(w.end_ms);
    const confidence = finiteNumberOrNull(w.confidence);
    if (typeof w.word !== "string" || start === null || end === null || confidence === null) {
      continue;
    }
    words.push({ word: w.word, start_ms: start, end_ms: end, confidence });
  }
  return words;
}

/**
 * Rebuilds a transcript from untrusted JSON, dropping malformed segments with a
 * note. A segment survives only when every field Rust serde requires is usable:
 * a UUID `id`, non-negative whole-millisecond timings, string `raw_asr`/`text`;
 * optional fields (`llm_draft`, `speaker`) read as absent rather than failing
 * the row.
 */
function sanitizeTranscript(raw: unknown, notes: string[]): Transcript {
  const obj = isPlainObject(raw) ? raw : {};
  const rawSegments = Array.isArray(obj.segments) ? obj.segments : [];
  const segments: TranscriptSegment[] = [];
  let dropped = 0;
  for (const s of rawSegments) {
    if (!isPlainObject(s) || !isUuid(s.id)) {
      dropped++;
      continue;
    }
    const start = nonNegativeInt(s.start_ms);
    const end = nonNegativeInt(s.end_ms);
    if (start === null || end === null || typeof s.raw_asr !== "string" || typeof s.text !== "string") {
      dropped++;
      continue;
    }
    segments.push({
      id: s.id,
      start_ms: start,
      end_ms: end,
      raw_asr: s.raw_asr,
      llm_draft: nullableString(s.llm_draft),
      text: s.text,
      speaker: nullableString(s.speaker),
      words: sanitizeWordTimings(s.words),
    });
  }
  if (dropped > 0) {
    notes.push(
      `Dropped ${dropped} malformed transcript segment${dropped === 1 ? "" : "s"}.`
    );
  }
  return {
    locale: nonEmptyString(obj.locale) ?? "en-US",
    asr_model_version: typeof obj.asr_model_version === "string" ? obj.asr_model_version : "",
    llm_model_version: nonEmptyString(obj.llm_model_version),
    segments,
  };
}

/** One keyframe, or `null` when the file's row cannot describe a frame at all. */
function sanitizeKeyframe(raw: unknown): RedactionKeyframe | null {
  if (!isPlainObject(raw)) return null;
  const frameIndex = nonNegativeInt(raw.frame_index);
  const bbox = isPlainObject(raw.bbox) ? raw.bbox : null;
  const x = bbox ? finiteNumberOrNull(bbox.x) : null;
  const y = bbox ? finiteNumberOrNull(bbox.y) : null;
  const w = bbox ? finiteNumberOrNull(bbox.w) : null;
  const h = bbox ? finiteNumberOrNull(bbox.h) : null;
  const confidence = finiteNumberOrNull(raw.confidence);
  if (frameIndex === null || x === null || y === null || w === null || h === null || confidence === null) {
    return null;
  }
  return { frame_index: frameIndex, bbox: { x, y, w, h }, confidence };
}

/**
 * Keeps only redaction tracks whose persisted schema is intact: a `u64`
 * track id, a known `kind`, and a keyframe list holding only rows Rust can
 * decode. Tracks and keyframes that fail are dropped (and counted in `notes`)
 * instead of poisoning the whole workspace save.
 */
function sanitizeTracks(raw: unknown, notes: string[]): RedactionTrack[] {
  if (!Array.isArray(raw)) return [];
  const tracks: RedactionTrack[] = [];
  let droppedTracks = 0;
  let droppedKeyframes = 0;
  for (const t of raw) {
    if (!isPlainObject(t)) {
      droppedTracks++;
      continue;
    }
    const trackId = nonNegativeInt(t.track_id);
    if (trackId === null || !REDACTION_KINDS.includes(t.kind as RedactionKind)) {
      droppedTracks++;
      continue;
    }
    const keyframes: RedactionKeyframe[] = [];
    if (Array.isArray(t.keyframes)) {
      for (const kf of t.keyframes) {
        const clean = sanitizeKeyframe(kf);
        if (clean) {
          keyframes.push(clean);
        } else {
          droppedKeyframes++;
        }
      }
      // Keyframes are a piecewise timeline: sort them into temporal order on import so a
      // file whose keyframes were written out of order (hand-edited, or by another tool)
      // drives the Stage/Timeline readers and the label-correction stamps exactly like the
      // export path, which sorts defensively in Rust (`interpolate_boxes_for_frame`).
      keyframes.sort((a, b) => a.frame_index - b.frame_index);
    }
    tracks.push({
      track_id: trackId,
      kind: t.kind as RedactionKind,
      enabled: t.enabled === true,
      whitelisted: t.whitelisted === true,
      keyframes,
    });
  }
  if (droppedTracks > 0) {
    notes.push(
      `Dropped ${droppedTracks} unreadable redaction track${droppedTracks === 1 ? "" : "s"}.`
    );
  }
  if (droppedKeyframes > 0) {
    notes.push(
      `Dropped ${droppedKeyframes} redaction keyframe${droppedKeyframes === 1 ? "" : "s"} that could not describe a frame.`
    );
  }
  return tracks;
}

/**
 * Rebuilds cut spans from untrusted JSON: timings must be non-negative whole
 * milliseconds (Rust `u64`), an unknown `reason` reads as `manual` rather than
 * failing the row, and spans with unusable timings are dropped with a note.
 */
function sanitizeCutSpans(raw: unknown, notes: string[]): CutSpan[] {
  if (!Array.isArray(raw)) return [];
  const spans: CutSpan[] = [];
  let dropped = 0;
  for (const c of raw) {
    if (!isPlainObject(c)) {
      dropped++;
      continue;
    }
    const start = nonNegativeInt(c.start_ms);
    const end = nonNegativeInt(c.end_ms);
    if (start === null || end === null) {
      dropped++;
      continue;
    }
    spans.push({
      ...(c as unknown as CutSpan),
      start_ms: start,
      end_ms: end,
      reason: CUT_REASONS.includes(c.reason as CutReason) ? (c.reason as CutReason) : "manual",
      enabled: c.enabled === true,
    });
  }
  if (dropped > 0) {
    notes.push(`Dropped ${dropped} malformed cut span${dropped === 1 ? "" : "s"}.`);
  }
  return spans;
}

/** Rebuilds shield settings from untrusted JSON, falling back to the app defaults. */
function sanitizeShieldConfig(raw: unknown): ShieldConfig {
  if (!isPlainObject(raw)) return { ...IMPORT_DEFAULT_SHIELD_CONFIG };
  const blur = raw.blur_style;
  return {
    detect_plates: raw.detect_plates !== false,
    detect_faces: raw.detect_faces !== false,
    detect_screen_pii: raw.detect_screen_pii !== false,
    detect_qr: raw.detect_qr !== false,
    blur_style:
      blur === "pixelate" || blur === "solid_mask" ? blur : "gaussian",
    spatial_padding_ratio: Math.max(
      0,
      finiteNumber(raw.spatial_padding_ratio, IMPORT_DEFAULT_SHIELD_CONFIG.spatial_padding_ratio)
    ),
    temporal_padding_frames: Math.max(
      0,
      Math.round(
        finiteNumber(raw.temporal_padding_frames, IMPORT_DEFAULT_SHIELD_CONFIG.temporal_padding_frames)
      )
    ),
  };
}

/**
 * Validates and plans a `tinycut-project` import file.
 *
 * The file is never trusted: the project lands under a **fresh id** (importing
 * the same file twice yields two independent projects, and an imported file can
 * never collide with a local row), the title is normalized like a rename, and
 * every numeric or list field is sanitized — malformed transcript segments are
 * dropped with a note rather than failing the file. A future `version` or a
 * foreign `format` is a fatal, clearly-worded refusal.
 */
export function planProjectTransferImport(
  raw: string,
  newId: string
): ProjectImportPlan {
  const fail = (error: string): ProjectImportPlan => ({
    ok: false,
    error,
    project: null,
    workspace: null,
    notes: [],
  });
  const notes: string[] = [];
  const text = (raw ?? "").trim();
  if (!text) {
    return fail("The project file is empty.");
  }
  if (new TextEncoder().encode(raw).length > PROJECT_TRANSFER_MAX_BYTES) {
    return fail(
      `The project file is larger than the ${Math.round(PROJECT_TRANSFER_MAX_BYTES / (1024 * 1024))} MiB import limit — it is not a TinyCut project file.`
    );
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return fail("The project file is not valid JSON.");
  }
  if (!isPlainObject(parsed)) {
    return fail("The project file does not contain a TinyCut project.");
  }
  const file = parsed;
  if (file.format !== PROJECT_TRANSFER_FORMAT) {
    const found = nonEmptyString(file.format);
    return fail(
      found
        ? `"${found}" is not a TinyCut project file (expected format "${PROJECT_TRANSFER_FORMAT}").`
        : "The project file does not say it is a TinyCut project (missing format)."
    );
  }
  const version = file.version;
  if (typeof version !== "number" || !Number.isFinite(version)) {
    return fail("The project file has no usable version number.");
  }
  if (version > PROJECT_TRANSFER_VERSION) {
    return fail(
      `The project file was written by a newer TinyCut (schema v${Math.trunc(version)}); this build reads up to v${PROJECT_TRANSFER_VERSION}. Update TinyCut to import it.`
    );
  }
  const projRaw = file.project;
  if (!isPlainObject(projRaw)) {
    return fail("The project file has no project row.");
  }
  const mediaRaw = projRaw.media;
  if (!isPlainObject(mediaRaw)) {
    return fail("The project file's project row has no media entry.");
  }
  const mediaPath = nonEmptyString(mediaRaw.path);
  if (!mediaPath) {
    return fail("The imported project's media entry has no file path.");
  }
  const project: Project = {
    id: newId,
    title: normalizeProjectTitle(
      typeof projRaw.title === "string" ? projRaw.title : "",
      "Imported project"
    ),
    media: {
      id: isUuid(mediaRaw.id) ? mediaRaw.id : newId,
      path: mediaPath,
      duration_ms: Math.max(0, Math.round(finiteNumber(mediaRaw.duration_ms, 0))),
      width: Math.max(0, Math.round(finiteNumber(mediaRaw.width, 0))),
      height: Math.max(0, Math.round(finiteNumber(mediaRaw.height, 0))),
      fps: (() => {
        const fps = finiteNumber(mediaRaw.fps, 30);
        return fps > 0 ? fps : 30;
      })(),
    },
    is_nda_private: projRaw.is_nda_private === true,
    inference_mode: projRaw.inference_mode === "cloud_boost" ? "cloud_boost" : "local",
    locale: nonEmptyString(projRaw.locale) ?? "en-US",
    content_domain: nonEmptyString(projRaw.content_domain),
  };
  let workspace: ProjectWorkspaceState | null = null;
  if (file.workspace !== undefined && file.workspace !== null) {
    if (!isPlainObject(file.workspace)) {
      notes.push(
        "Ignored a malformed workspace section — the project imported without its saved edits."
      );
    } else {
      const w = file.workspace;
      const shieldConfig = sanitizeShieldConfig(w.shield_config);
      if (!isPlainObject(w.shield_config)) {
        notes.push("Imported the default shield settings in place of the file's unusable ones.");
      }
      workspace = {
        project_id: newId,
        transcript: sanitizeTranscript(w.transcript, notes),
        tracks: sanitizeTracks(w.tracks, notes),
        shield_config: shieldConfig,
        beeped_segment_ids: Array.isArray(w.beeped_segment_ids)
          ? w.beeped_segment_ids.filter(
              (s): s is string => typeof s === "string" && s.length > 0
            )
          : [],
        cut_spans: sanitizeCutSpans(w.cut_spans, notes),
        spoken_pii_overrides: Array.isArray(w.spoken_pii_overrides)
          ? (w.spoken_pii_overrides.filter(
              (o): o is SpokenPiiOverride =>
                isPlainObject(o) &&
                typeof o.segment_id === "string" &&
                (o.pii_kind === null || typeof o.pii_kind === "string")
            ) as SpokenPiiOverride[])
          : [],
        manual_track_ids: Array.isArray(w.manual_track_ids)
          ? w.manual_track_ids.filter(
              (n): n is number => nonNegativeInt(n) !== null
            )
          : [],
      };
    }
  } else {
    notes.push(
      "The file carried no saved workspace, so the project opens without a transcript or edits."
    );
  }
  return { ok: true, error: null, project, workspace, notes };
}

// ============================================================================
// Personal Glossary apply report (which terms a cleanup actually rewrote)
// ============================================================================

const GLOSSARY_WORD_CHAR = /[\p{L}\p{N}_]/u;

/**
 * Mirrors the Rust `apply_glossary_single_pass` closely enough for the storeless
 * browser demo: one left-to-right pass, longest spoken variant first, spans
 * masked once matched so a shorter term can never re-match inside text an
 * earlier (longer) term already claimed. The Tauri path gets the exact report
 * from `glossaryApplyReport` instead.
 */
export function glossaryHitsInText(
  text: string,
  glossary: GlossaryEntry[]
): GlossaryApplyHit[] {
  const usable = glossary
    .map((g) => ({
      variant: g.spoken_variant.trim(),
      preferred: g.preferred_term,
    }))
    .filter((g) => g.variant.length > 0)
    .sort((a, b) => [...b.variant].length - [...a.variant].length);
  if (usable.length === 0 || text.trim().length === 0) return [];

  // Fold through the length-safe search fold: a length-changing case fold
  // (`İ` → `i` + combining dot) would otherwise drift every `indexOf` offset
  // onto the wrong characters of `text`, mis-judging the word boundaries and
  // masking the wrong units — the same drift the search path had to fix.
  const { hay: lower, origStart, origEnd } = foldForSearch(text);
  const masked = new Array<boolean>(text.length).fill(false);
  const counts = new Map<string, GlossaryApplyHit>();
  for (const { variant, preferred } of usable) {
    const needle = variant.toLowerCase();
    const leadingIsWord = GLOSSARY_WORD_CHAR.test(variant[0] ?? "");
    const trailingIsWord = GLOSSARY_WORD_CHAR.test(
      [...variant].at(-1) ?? ""
    );
    let from = 0;
    for (;;) {
      const idx = lower.indexOf(needle, from);
      if (idx < 0) break;
      from = idx + 1;
      // Map the hay match [idx, end) back onto the original string's units.
      const start = origStart[idx];
      const end = origEnd[idx + needle.length - 1];
      const prev = start > 0 ? text[start - 1] : undefined;
      const next = end < text.length ? text[end] : undefined;
      const leadingOk =
        !leadingIsWord || prev === undefined || !GLOSSARY_WORD_CHAR.test(prev);
      const trailingOk =
        !trailingIsWord || next === undefined || !GLOSSARY_WORD_CHAR.test(next);
      if (!leadingOk || !trailingOk) continue;
      let overlapped = false;
      for (let i = start; i < end; i += 1) {
        if (masked[i]) {
          overlapped = true;
          break;
        }
      }
      if (overlapped) continue;
      for (let i = start; i < end; i += 1) masked[i] = true;
      const key = `${variant}\u0000${preferred}`;
      const hit =
        counts.get(key) ??
        { spoken_variant: variant, preferred_term: preferred, hits: 0 };
      hit.hits += 1;
      counts.set(key, hit);
    }
  }
  return sortGlossaryHits([...counts.values()]);
}

/** Aggregates [`glossaryHitsInText`] across a whole transcript, one row per term. */
export function glossaryHitsAcrossTranscript(
  transcript: Transcript,
  glossary: GlossaryEntry[]
): GlossaryApplyHit[] {
  const merged = new Map<string, GlossaryApplyHit>();
  for (const seg of transcript.segments) {
    for (const hit of glossaryHitsInText(seg.text, glossary)) {
      const key = `${hit.spoken_variant}\u0000${hit.preferred_term}`;
      const existing = merged.get(key);
      if (existing) existing.hits += hit.hits;
      else merged.set(key, { ...hit });
    }
  }
  return sortGlossaryHits([...merged.values()]);
}

function sortGlossaryHits(hits: GlossaryApplyHit[]): GlossaryApplyHit[] {
  return hits.sort(
    (a, b) => b.hits - a.hits || a.spoken_variant.localeCompare(b.spoken_variant)
  );
}

/**
 * Appends the glossary apply report to a cleanup toast: names up to three terms
 * actually rewritten with their replacement counts, says so explicitly when the
 * glossary matched nothing (so the creator knows their terms need re-wording),
 * and leaves the base message untouched when there is no report to append.
 */
export function formatGlossaryAppliedToast(
  base: string,
  hits: GlossaryApplyHit[]
): string {
  if (hits.length === 0) {
    return `${base} — no Personal Glossary terms matched`;
  }
  const terms = hits.length;
  const total = hits.reduce((sum, h) => sum + h.hits, 0);
  const named = hits
    .slice(0, 3)
    .map((h) => `${h.spoken_variant} → ${h.preferred_term}`)
    .join(", ");
  const more = hits.length > 3 ? ", …" : "";
  const termWord = terms === 1 ? "term" : "terms";
  const hitWord = total === 1 ? "hit" : "hits";
  return `${base} — Personal Glossary applied ${terms} ${termWord} (${total} ${hitWord}): ${named}${more}`;
}
