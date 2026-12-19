import { For, Show, createEffect, createMemo, createSignal, type Component } from "solid-js";
import type {
  CutReason,
  CutSpan,
  RedactionKind,
  RedactionTrack,
  Transcript,
  TranscriptSegment,
} from "../bindings";
import { commands, isTauriRuntime } from "../bridge";
import {
  computeFollowScrollLeft,
  computeSeekRevealScrollLeft,
  dragRedactionTrack,
  dragTranscriptSegment,
  formatSegTime,
  frameToMs,
  hasOverlappingCutSpans,
  msToFrame,
  REDACTION_CLIP_DRAG_THRESHOLD_PX,
  replaceCutSpan,
  resizeSubtitleClipEdge,
  resolveSpokenPii,
  resolveTimelineInsertClick,
  resolveZoomReset,
  safeFrameRate,
  subtitleClipNeighbors,
  SUBTITLE_CLIP_DRAG_THRESHOLD_PX,
  type SubtitleClipClamp,
  type SubtitleClipEdge,
  TIMELINE_HEADER_WIDTH_PX,
  totalEnabledCutMs,
  trackFrameBounds,
} from "../domainExt";
import { sampleSilences, useStudio } from "../state";
import { spokenPiiOptionsFromSettings } from "../settings";
import {
  IconChevronDown,
  IconClose,
  IconEdit,
  IconFace,
  IconMagnet,
  IconMerge,
  IconMonitor,
  IconPlate,
  IconPlus,
  IconScissors,
  IconSubtitles,
  IconWave,
  IconZoomIn,
  IconZoomOut,
} from "./Icons";
import { FeedbackConsentPill } from "./ManualEditBanner";

function cutReasonLabel(reason: CutReason): string {
  switch (reason) {
    case "silence":
      return "Silence";
    case "repeated_take":
      return "Repeated Take";
    case "manual":
      return "Manual Cut";
  }
}

function normalizeTakeWords(text: string): string[] {
  return text
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s]+/gu, " ")
    .split(/\s+/)
    .filter((w) => w.length > 0);
}

function detectRepeatedTakesFallback(transcript: Transcript): CutSpan[] {
  const segs = transcript.segments;
  const spans: CutSpan[] = [];
  for (let i = 0; i + 1 < segs.length; i++) {
    const a = segs[i];
    const b = segs[i + 1];
    if (a.end_ms <= a.start_ms) continue;
    const wa = normalizeTakeWords(a.text);
    const wb = normalizeTakeWords(b.text);
    if (wa.length < 2 || wb.length < 2) continue;

    let prefixMatch = 0;
    const maxPrefix = Math.min(wa.length, wb.length, 4);
    while (prefixMatch < maxPrefix && wa[prefixMatch] === wb[prefixMatch]) {
      prefixMatch++;
    }
    const setB = new Set(wb);
    const overlap = wa.filter((w) => setB.has(w)).length / wa.length;
    if (prefixMatch >= 2 || overlap >= 0.6) {
      spans.push({
        start_ms: a.start_ms,
        end_ms: a.end_ms,
        reason: "repeated_take",
        enabled: true,
      });
    }
  }
  return spans;
}

function mergeCutSpans(
  existing: CutSpan[],
  incoming: CutSpan[],
  replaceReason: CutReason
): CutSpan[] {
  const kept = existing.filter((c) => c.reason !== replaceReason);
  return [...kept, ...incoming].sort((a, b) => a.start_ms - b.start_ms);
}

/**
 * Seconds the enabled cut list actually removes, counting a region covered by two overlapping
 * spans only once. Summing per span would double-count the overlap a detected silence and a bad
 * take share, advertising savings the exporter never delivers.
 */
function totalCutSeconds(spans: CutSpan[], durationMs?: number): number {
  return totalEnabledCutMs(spans, durationMs) / 1000;
}

type RedactionLaneKey = "plate" | "face" | "pii";

interface PositionedTrack {
  track: RedactionTrack;
  sMs: number;
  eMs: number;
  psMs: number;
  peMs: number;
  leftPx: number;
  widthPx: number;
  rightPx: number;
  padLeftPx: number;
  padWidthPx: number;
}

interface PackedTrack extends PositionedTrack {
  row: number;
}

interface TrackCluster {
  leftPx: number;
  rightPx: number;
  widthPx: number;
  sMs: number;
  eMs: number;
  items: PositionedTrack[];
  density: number[];
}

interface RedactionLaneLayout {
  packed: PackedTrack[];
  rowCount: number;
  clusters: TrackCluster[];
}

const RED_LANE_COLLAPSED_H = 32;
const RED_SUBLANE_H = 22;
const RED_SUBLANE_PAD_Y = 4;
const RED_MIN_BAR_PX = 8;

function redactionKindLabel(kind: RedactionKind): string {
  switch (kind) {
    case "license_plate":
      return "Plate";
    case "face":
      return "Face";
    case "screen_pii":
      return "Screen PII";
    case "qr_code":
      return "QR Code";
  }
}

function redactionLaneDisplayName(lane: RedactionLaneKey): string {
  switch (lane) {
    case "plate":
      return "Plates";
    case "face":
      return "Faces";
    case "pii":
      return "Screen PII";
  }
}

function computeRedactionLaneLayout(
  tracks: RedactionTrack[],
  shieldCfg: ReturnType<ReturnType<typeof useStudio>["shieldCfg"]>,
  totalFrames: number,
  fps: number,
  pxPerMs: number
): RedactionLaneLayout {
  const positioned: PositionedTrack[] = [];
  for (const track of tracks) {
    const b = trackFrameBounds(track, shieldCfg, totalFrames);
    if (!b) continue;
    const sMs = frameToMs(b[0], fps);
    const eMs = Math.max(sMs + 150, frameToMs(b[1], fps));
    const psMs = frameToMs(b[2], fps);
    const peMs = Math.max(eMs, frameToMs(b[3], fps));
    const leftPx = sMs * pxPerMs;
    const widthPx = Math.max(RED_MIN_BAR_PX, (eMs - sMs) * pxPerMs);
    const padLeftPx = psMs * pxPerMs;
    const padWidthPx = Math.max(widthPx, (peMs - psMs) * pxPerMs);
    positioned.push({
      track,
      sMs,
      eMs,
      psMs,
      peMs,
      leftPx,
      widthPx,
      rightPx: leftPx + widthPx,
      padLeftPx,
      padWidthPx,
    });
  }

  positioned.sort((a, b) => a.leftPx - b.leftPx || a.rightPx - b.rightPx);

  // 1. Greedy interval packing into minimal non-overlapping sub-lanes
  const rowEnds: number[] = [];
  const packed: PackedTrack[] = [];
  const PACK_GAP_PX = 3;
  for (const item of positioned) {
    let row = rowEnds.findIndex((end) => end + PACK_GAP_PX <= item.leftPx);
    if (row === -1) {
      row = rowEnds.length;
      rowEnds.push(item.rightPx);
    } else {
      rowEnds[row] = item.rightPx;
    }
    packed.push({ ...item, row });
  }
  const rowCount = Math.max(1, rowEnds.length);

  // 2. Merge overlapping intervals into clean clusters for collapsed view
  const CLUSTER_GAP_PX = 2;
  const rawClusters: Array<{
    leftPx: number;
    rightPx: number;
    sMs: number;
    eMs: number;
    items: PositionedTrack[];
  }> = [];

  for (const item of positioned) {
    const last = rawClusters[rawClusters.length - 1];
    if (!last || item.leftPx > last.rightPx + CLUSTER_GAP_PX) {
      rawClusters.push({
        leftPx: item.leftPx,
        rightPx: item.rightPx,
        sMs: item.sMs,
        eMs: item.eMs,
        items: [item],
      });
    } else {
      last.rightPx = Math.max(last.rightPx, item.rightPx);
      last.eMs = Math.max(last.eMs, item.eMs);
      last.items.push(item);
    }
  }

  const DENSITY_BINS = 8;
  const clusters: TrackCluster[] = rawClusters.map((c) => {
    const widthPx = Math.max(RED_MIN_BAR_PX, c.rightPx - c.leftPx);
    let density: number[] = [];
    if (c.items.length > 1) {
      const span = Math.max(1, c.rightPx - c.leftPx);
      const counts: number[] = [];
      let peak = 1;
      for (let i = 0; i < DENSITY_BINS; i++) {
        const sampleX = c.leftPx + ((i + 0.5) / DENSITY_BINS) * span;
        let active = 0;
        for (const it of c.items) {
          if (sampleX >= it.leftPx && sampleX <= it.rightPx) active++;
        }
        counts.push(active);
        if (active > peak) peak = active;
      }
      density = counts.map((cnt) => cnt / peak);
    }
    return {
      leftPx: c.leftPx,
      rightPx: c.rightPx,
      widthPx,
      sMs: c.sMs,
      eMs: c.eMs,
      items: c.items,
      density,
    };
  });

  return { packed, rowCount, clusters };
}

/** In-flight drag-to-retime of one timeline redaction track bar. */
interface RedClipDragState {
  pointerId: number;
  trackId: number;
  /** Client X where the press landed, so the offset stays absolute. */
  startClientX: number;
  /** The track exactly as it was when the drag began (never re-read mid-drag). */
  origTrack: RedactionTrack;
  /** False until the pointer travels past the click threshold. */
  active: boolean;
  /** Set once the first real retime landed, so undo captures the pre-drag state. */
  undoPushed: boolean;
  /** Frame offset actually applied after clamping to the media bounds. */
  appliedDeltaFrames: number;
  /** True when the drag stopped at t=0 or at the end of the media. */
  clamped: boolean;
}

/** In-flight drag-to-retime of one timeline subtitle clip. */
interface SubClipDragState {
  pointerId: number;
  segmentId: string;
  /** Client X where the press landed, so the offset stays absolute. */
  startClientX: number;
  /** The cue exactly as it was when the drag began (never re-read mid-drag). */
  origSeg: TranscriptSegment;
  /** False until the pointer travels past the click threshold. */
  active: boolean;
  /** Set once the first real retime landed, so undo captures the pre-drag state. */
  undoPushed: boolean;
  /** Offset actually applied after clamping to the timeline edges. */
  appliedDeltaMs: number;
  /** True when the drag stopped at t=0 or at the end of the media. */
  clamped: boolean;
}

/** In-flight drag-to-resize of one edge (in / out point) of a subtitle clip. */
interface SubClipEdgeDragState {
  pointerId: number;
  segmentId: string;
  edge: SubtitleClipEdge;
  /** Client X where the press landed, so the offset stays absolute. */
  startClientX: number;
  /** The cue exactly as it was when the drag began (never re-read mid-drag). */
  origSeg: TranscriptSegment;
  /** False until the pointer travels past the click threshold. */
  active: boolean;
  /** Set once the first real resize landed, so undo captures the pre-drag state. */
  undoPushed: boolean;
  /** Signed ms the dragged edge actually moved. */
  appliedDeltaMs: number;
  /** Why the edge stopped short of the pointer, when it stopped at all. */
  clamp: SubtitleClipClamp | null;
}

export const Timeline: Component = () => {
  const state = useStudio();
  let sectionEl: HTMLElement | undefined;
  let bodyEl: HTMLDivElement | undefined;
  let canvasEl: HTMLDivElement | undefined;
  let dragging = false;
  let timelineResizeDrag: {
    pointerId: number;
    startY: number;
    startHeight: number;
  } | null = null;

  const [expandedLanes, setExpandedLanes] = createSignal<
    Record<RedactionLaneKey, boolean>
  >({
    plate: false,
    face: false,
    pii: false,
  });
  const [hoveredTrackId, setHoveredTrackId] = createSignal<number | null>(null);
  const [resizingTimeline, setResizingTimeline] = createSignal(false);

  function toggleLaneExpanded(lane: RedactionLaneKey): void {
    setExpandedLanes((prev) => ({ ...prev, [lane]: !prev[lane] }));
  }

  function setTimelineHeightPx(heightPx: number): void {
    const clamped = Math.max(180, Math.min(520, Math.round(heightPx)));
    const studio = sectionEl?.closest(".tc-studio") as HTMLElement | null;
    if (studio) {
      studio.style.setProperty("--timeline-h", `${clamped}px`);
    }
  }

  const [newCutReason, setNewCutReason] = createSignal<CutReason>("silence");
  const [cutDrawDraft, setCutDrawDraft] = createSignal<{
    pointerId: number;
    anchorMs: number;
    curMs: number;
  } | null>(null);
  let cutResizeDrag: {
    pointerId: number;
    index: number;
    edge: "start" | "end" | "move";
    grabOffsetMs: number;
    origStart: number;
    origEnd: number;
    undoPushed: boolean;
  } | null = null;

  // Drag-to-retime of a timeline subtitle clip: the press is armed here and only
  // becomes a drag after `SUBTITLE_CLIP_DRAG_THRESHOLD_PX` of travel, so a plain
  // click still selects the cue. Pointer capture lives on the (stable) subtitle
  // lane rather than the clip, because each live retime replaces the clip's DOM
  // node — the same trick the cut-span resize uses on the audio lane.
  let subClipDrag: SubClipDragState | null = null;
  const [draggingSegmentId, setDraggingSegmentId] = createSignal<string | null>(
    null
  );
  let suppressClipClick = false;

  // Drag-to-resize of a subtitle clip's in / out point: the pointer analogue of
  // the `[` / `]` playhead trim, aimed at the edge the creator is looking at.
  // Same click-threshold arming as the retime drag, and pointer capture lives on
  // the (stable) subtitle lane for the same reason.
  let subClipEdgeDrag: SubClipEdgeDragState | null = null;
  const [resizingClipKey, setResizingClipKey] = createSignal<string | null>(
    null
  );

  // Drag-to-retime of a redaction track bar on the Privacy Shield lanes: the
  // press is armed here and only becomes a drag after
  // `REDACTION_CLIP_DRAG_THRESHOLD_PX` of travel, so a plain click still
  // selects the track. Pointer capture lives on the redaction lane (not the
  // bar) because each live retime replaces the bar's DOM node.
  let redClipDrag: RedClipDragState | null = null;
  const [draggingTrackId, setDraggingTrackId] = createSignal<number | null>(
    null
  );
  let suppressTrackBarClick = false;

  const selectedCut = createMemo(() => {
    const idx = state.selectedCutIndex();
    if (idx === null) return null;
    const cut = state.cutSpans()[idx];
    return cut ? { cut, idx } : null;
  });

  const [cutStartDraft, setCutStartDraft] = createSignal("");
  const [cutEndDraft, setCutEndDraft] = createSignal("");
  let editingCutStart = false;
  let editingCutEnd = false;

  createEffect(() => {
    const sel = selectedCut();
    if (!sel) return;
    if (!editingCutStart) setCutStartDraft((sel.cut.start_ms / 1000).toFixed(2));
    if (!editingCutEnd) setCutEndDraft((sel.cut.end_ms / 1000).toFixed(2));
  });

  function cutModelVersionForReason(reason: CutReason): string {
    switch (reason) {
      case "silence":
        return "silero-vad-v5";
      case "repeated_take":
        return "repeated-take-v1";
      case "manual":
        return "manual";
    }
  }

  function clientXToTimelineMs(clientX: number): number {
    if (!canvasEl) return 0;
    const rect = canvasEl.getBoundingClientRect();
    if (rect.width <= 0) return 0;
    const x = Math.max(0, Math.min(rect.width, clientX - rect.left));
    const rawMs = Math.round(x / pxPerMs());
    const clamped = Math.max(0, Math.min(durMs(), rawMs));
    return state.timelineSnap()
      ? Math.round(clamped / Math.max(1, 1000 / fps())) * Math.max(1, 1000 / fps())
      : clamped;
  }

  function addManualCutRange(startMs: number, endMs: number, reason: CutReason): void {
    const dur = durMs();
    const s = Math.max(0, Math.min(dur, Math.round(Math.min(startMs, endMs))));
    const e = Math.max(s + 150, Math.min(dur, Math.round(Math.max(startMs, endMs))));
    if (e <= s) return;
    const added: CutSpan = { start_ms: s, end_ms: e, reason, enabled: true };
    state.pushUndo("Add cut span");
    let newIndex = 0;
    state.setCutSpans((prev) => {
      const next = [...prev, added].sort((a, b) => a.start_ms - b.start_ms);
      newIndex = next.findIndex(
        (c) => c.start_ms === added.start_ms && c.end_ms === added.end_ms && c.reason === added.reason
      );
      return next;
    });
    state.setSelectedCutIndex(newIndex >= 0 ? newIndex : null);
    state.recordLabelCorrection({
      feature: "auto_cut",
      correction: "missing_label",
      machine_label: null,
      user_label: reason,
      user_start_ms: s,
      user_end_ms: e,
      model_version: cutModelVersionForReason(reason),
    });
    state.notify(
      "success",
      `Added missed ${cutReasonLabel(reason)} cut (${formatSegTime(s)} – ${formatSegTime(e)})`
    );
  }

  function commitSelectedCutTimes(): void {
    const sel = selectedCut();
    if (!sel) return;
    const sSec = Number.parseFloat(cutStartDraft().trim());
    const eSec = Number.parseFloat(cutEndDraft().trim());
    if (!Number.isFinite(sSec) || !Number.isFinite(eSec) || sSec < 0 || eSec <= sSec) {
      setCutStartDraft((sel.cut.start_ms / 1000).toFixed(2));
      setCutEndDraft((sel.cut.end_ms / 1000).toFixed(2));
      return;
    }
    const nextStart = Math.max(0, Math.min(durMs(), Math.round(sSec * 1000)));
    const nextEnd = Math.max(nextStart + 100, Math.min(durMs(), Math.round(eSec * 1000)));
    if (nextStart === sel.cut.start_ms && nextEnd === sel.cut.end_ms) return;
    const orig = sel.cut;
    state.pushUndo("Retime cut span");
    // Re-time the span in place and re-resolve the selection: the re-sort below can move this
    // cut to a different index, and keeping the stale index would make the strip show (and
    // silently re-edit) whichever span the sort landed on instead.
    const edited: CutSpan = { ...orig, start_ms: nextStart, end_ms: nextEnd };
    const replaced = replaceCutSpan(state.cutSpans(), sel.idx, edited);
    state.setCutSpans(replaced.spans);
    state.setSelectedCutIndex(replaced.selectedIndex);
    state.recordLabelCorrection({
      feature: "auto_cut",
      correction: "adjusted_bounds",
      machine_label: orig.reason,
      user_label: orig.reason,
      machine_start_ms: orig.start_ms,
      machine_end_ms: orig.end_ms,
      user_start_ms: nextStart,
      user_end_ms: nextEnd,
      model_version: cutModelVersionForReason(orig.reason),
    });
  }

  function removeCutSpan(idx: number, markFalse: boolean): void {
    const target = state.cutSpans()[idx];
    if (!target) return;
    state.pushUndo(markFalse ? "Mark cut span false" : "Remove cut span");
    state.setCutSpans((prev) => prev.filter((_, j) => j !== idx));
    state.setSelectedCutIndex(null);
    if (markFalse && target.reason !== "manual") {
      state.recordLabelCorrection({
        feature: "auto_cut",
        correction: "false_label",
        machine_label: target.reason,
        user_label: null,
        machine_start_ms: target.start_ms,
        machine_end_ms: target.end_ms,
        model_version: cutModelVersionForReason(target.reason),
      });
    }
    state.notify(
      "info",
      markFalse && target.reason !== "manual"
        ? `Removed false ${cutReasonLabel(target.reason)} cut`
        : "Removed cut span"
    );
  }

  const durMs = () => Math.max(1, state.project().media.duration_ms);
  const fps = () => safeFrameRate(state.project().media.fps);
  const totalFrames = () => Math.max(1, msToFrame(durMs(), fps()));
  const pxPerSec = () => state.timelineZoom();
  const pxPerMs = () => pxPerSec() / 1000;
  const contentWidthPx = () => Math.max(600, durMs() * pxPerMs());
  const playheadPx = () =>
    Math.max(0, Math.min(contentWidthPx(), state.currentMs() * pxPerMs()));

  // Playhead follow: while playing, keep the playhead inside the visible scroll
  // band of the timeline body so long playback never scrolls off-screen. A
  // recent manual wheel/zoom on the body suspends following briefly so the user
  // can freely inspect other parts of the timeline mid-playback.
  let lastManualScrollAt = 0;
  createEffect(() => {
    if (!state.playing()) return;
    // Reactive reads: re-evaluate on every playhead tick, zoom change, and
    // play/pause toggle.
    state.currentMs();
    state.timelineZoom();
    const body = bodyEl;
    if (!body) return;
    if (Date.now() - lastManualScrollAt < 1_500) return;
    const contentX = TIMELINE_HEADER_WIDTH_PX + playheadPx();
    const next = computeFollowScrollLeft(
      body.scrollLeft,
      body.clientWidth,
      contentX
    );
    if (next !== null) body.scrollLeft = next;
  });

  // Seek reveal: clicking a cue, a subtitle row, arrow-key transport, or a
  // palette jump moves the playhead in a single step, and playback follow does
  // not run while paused — so without this the playhead (and the cue you just
  // picked) stays off-screen. Unlike playback follow, which eases forward in
  // ~60% strides, a discrete seek resolves the scroll in one jump. Suppressed
  // while drag-scrubbing the canvas, where scrolling would fight the pointer.
  let lastRevealNonce = state.seekNonce();
  createEffect(() => {
    const nonce = state.seekNonce();
    if (nonce === lastRevealNonce) return;
    lastRevealNonce = nonce;
    if (dragging) return;
    const body = bodyEl;
    if (!body) return;
    const contentX = TIMELINE_HEADER_WIDTH_PX + playheadPx();
    const next = computeSeekRevealScrollLeft(
      body.scrollLeft,
      body.clientWidth,
      contentX
    );
    if (next !== null) body.scrollLeft = next;
  });

  const silences = createMemo(() => {
    const segs = state.transcript().segments;
    const out: [number, number][] = [];
    let cursor = 0;
    for (const seg of segs) {
      if (seg.start_ms > cursor + 250) {
        out.push([cursor, seg.start_ms]);
      }
      cursor = Math.max(cursor, seg.end_ms);
    }
    if (durMs() > cursor + 250) {
      out.push([cursor, durMs()]);
    }
    return out;
  });

  const ticks = createMemo(() => {
    const z = pxPerSec();
    const majorStep = z >= 140 ? 1_000 : z >= 65 ? 2_000 : 5_000;
    const minorStep = majorStep / 2;
    const major: number[] = [];
    const minor: number[] = [];
    const total = durMs();
    for (let t = 0; t <= total; t += majorStep) {
      major.push(t);
      if (t + minorStep < total) {
        minor.push(t + minorStep);
      }
    }
    return { major, minor };
  });

  // Mirrored SVG waveform path: real peaks from extract_waveform when available, realistic demo fallback otherwise
  const wavPath = createMemo(() => {
    const realPeaks = state.waveformPeaks();
    const segs = state.transcript().segments;
    const total = durMs();

    const samples =
      realPeaks && realPeaks.length > 1 ? realPeaks.length - 1 : 140;
    const topPts: string[] = [];
    const botPts: string[] = [];

    for (let i = 0; i <= samples; i++) {
      const ratio = i / samples;
      const x = ratio * 1000;
      let amp: number;
      if (realPeaks && realPeaks.length > 1) {
        const peak = Math.max(0, Math.min(1, realPeaks[i] ?? 0));
        amp = 2 + peak * 42;
      } else {
        const tMs = Math.round(ratio * total);
        const inSpeech = segs.some((s) => tMs >= s.start_ms && tMs <= s.end_ms);
        amp = inSpeech
          ? 10 + ((i * 37 + 13) % 24)
          : 2 + ((i * 19 + 5) % 4);
      }
      topPts.push(`${x.toFixed(1)},${(50 - amp).toFixed(1)}`);
      botPts.push(`${x.toFixed(1)},${(50 + amp).toFixed(1)}`);
    }
    botPts.reverse();
    return `M ${topPts.join(" L ")} L ${botPts.join(" L ")} Z`;
  });

  /**
   * Arms a drag-to-retime on a subtitle clip. Nothing moves until the pointer
   * travels past the click threshold, so clicking a cue keeps selecting it.
   */
  function beginSubClipDrag(e: PointerEvent, segmentId: string): void {
    e.stopPropagation();
    if (e.button !== 0) return;
    const seg = state.transcript().segments.find((s) => s.id === segmentId);
    if (!seg) return;
    suppressClipClick = false;
    subClipDrag = {
      pointerId: e.pointerId,
      segmentId,
      startClientX: e.clientX,
      origSeg: seg,
      active: false,
      undoPushed: false,
      appliedDeltaMs: 0,
      clamped: false,
    };
  }

  function moveSubClipDrag(e: PointerEvent): void {
    const drag = subClipDrag;
    if (!drag || drag.pointerId !== e.pointerId) return;
    const dxPx = e.clientX - drag.startClientX;
    if (!drag.active) {
      if (Math.abs(dxPx) < SUBTITLE_CLIP_DRAG_THRESHOLD_PX) return;
      drag.active = true;
      state.setSelectedSegmentId(drag.segmentId);
      setDraggingSegmentId(drag.segmentId);
      (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    }
    e.stopPropagation();
    e.preventDefault();
    // Always retime from the segment as it was when the drag started, so
    // successive pointer moves stay absolute instead of compounding.
    const rawDeltaMs = dxPx / pxPerMs();
    const frameMs = 1000 / Math.max(1, fps());
    const deltaMs = state.timelineSnap()
      ? Math.round(rawDeltaMs / frameMs) * frameMs
      : Math.round(rawDeltaMs);
    const result = dragTranscriptSegment(drag.origSeg, deltaMs, durMs());
    drag.appliedDeltaMs = result.appliedDeltaMs;
    drag.clamped = result.clamped;
    if (!result.changed) return;
    // Undo is pushed on the first frame that really moves the cue, so a drag
    // that only bumps into a timeline edge costs no history step.
    if (!drag.undoPushed) {
      state.pushUndo("Move subtitle clip");
      drag.undoPushed = true;
    }
    state.setTranscript((tr) => ({
      ...tr,
      segments: tr.segments.map((s) =>
        s.id === drag.segmentId ? result.segment : s
      ),
    }));
  }

  /**
   * Double-clicking empty space on the subtitle lane drops a new cue right
   * there — the pointer analogue of the `I` key, aimed at the gap the creator
   * is looking at instead of wherever the playhead happens to be. Cue chips
   * keep their own click-to-select / drag-to-retime behaviour.
   */
  function onSubtitleLaneDblClick(e: MouseEvent): void {
    const clickMs = clientXToTimelineMs(e.clientX);
    const target = e.target as HTMLElement | null;
    const decision = resolveTimelineInsertClick({
      button: e.button,
      onCueChip: target?.closest(".tc-tl-sub-clip") != null,
      clickMs,
      durationMs: durMs(),
    });
    if (decision !== "insert") return;
    e.preventDefault();
    state.insertSubtitleCueAtTime(clickMs, "timeline");
  }

  function endSubClipDrag(e: PointerEvent): void {
    const drag = subClipDrag;
    if (!drag || drag.pointerId !== e.pointerId) return;
    const target = e.currentTarget as HTMLElement;
    if (drag.active) {
      suppressClipClick = true;
      e.stopPropagation();
      if (target.hasPointerCapture?.(e.pointerId)) {
        target.releasePointerCapture(e.pointerId);
      }
      if (drag.appliedDeltaMs === 0) {
        state.notify(
          "info",
          "That subtitle clip is already pinned to the edge of the timeline"
        );
      } else {
        const seg = draggedSegment(drag);
        const sign = drag.appliedDeltaMs > 0 ? "+" : "−";
        state.notify(
          "success",
          `Retimed subtitle to ${formatSegTime(seg.start_ms)} → ${formatSegTime(
            seg.end_ms
          )} (${sign}${Math.abs(Math.round(drag.appliedDeltaMs))} ms)${
            drag.clamped ? " — stopped at the timeline edge" : ""
          } — Ctrl/⌘+Z to undo`
        );
      }
    }
    subClipDrag = null;
    setDraggingSegmentId(null);
  }

  function cancelSubClipDrag(): void {
    subClipDrag = null;
    setDraggingSegmentId(null);
  }

  /** Human reason a clip-edge drag stopped short of the pointer. */
  function subClipClampNote(clamp: SubtitleClipClamp | null): string {
    switch (clamp) {
      case "start":
        return " — stopped at the start of the timeline";
      case "end":
        return " — stopped at the end of the media";
      case "neighbor":
        return " — stopped at the neighbouring line";
      case "min-duration":
        return " — kept the minimum cue length";
      case null:
        return "";
    }
  }

  /**
   * Arms a drag-to-resize on one edge of a subtitle clip — the pointer analogue
   * of the `[` / `]` playhead trim. Nothing resizes until the pointer travels
   * past the click threshold, so a plain click on a handle still selects the cue
   * and seeks to it.
   */
  function beginSubClipEdgeDrag(
    e: PointerEvent,
    segmentId: string,
    edge: SubtitleClipEdge
  ): void {
    e.stopPropagation();
    if (e.button !== 0) return;
    const seg = state.transcript().segments.find((s) => s.id === segmentId);
    if (!seg) return;
    suppressClipClick = false;
    subClipDrag = null;
    subClipEdgeDrag = {
      pointerId: e.pointerId,
      segmentId,
      edge,
      startClientX: e.clientX,
      origSeg: seg,
      active: false,
      undoPushed: false,
      appliedDeltaMs: 0,
      clamp: null,
    };
    setResizingClipKey(`${segmentId}:${edge}`);
    // Capture on the stable lane, not on the handle: the clip is re-created as
    // its geometry changes, exactly like the cut-span resize on the audio lane.
    const lane = (e.currentTarget as HTMLElement).closest(".tc-tl-lane--sub");
    lane?.setPointerCapture(e.pointerId);
  }

  function moveSubClipEdgeDrag(e: PointerEvent): void {
    const drag = subClipEdgeDrag;
    if (!drag || drag.pointerId !== e.pointerId) return;
    const dxPx = e.clientX - drag.startClientX;
    if (!drag.active) {
      if (Math.abs(dxPx) < SUBTITLE_CLIP_DRAG_THRESHOLD_PX) return;
      drag.active = true;
      state.setSelectedSegmentId(drag.segmentId);
    }
    e.stopPropagation();
    e.preventDefault();
    // Always resize from the segment as it was when the drag started, so
    // successive pointer moves stay absolute instead of compounding.
    const frameMs = 1000 / Math.max(1, fps());
    const rawDeltaMs = dxPx / pxPerMs();
    const deltaMs = state.timelineSnap()
      ? Math.round(rawDeltaMs / frameMs) * frameMs
      : Math.round(rawDeltaMs);
    const { prevEndMs, nextStartMs } = subtitleClipNeighbors(
      state.transcript().segments,
      drag.segmentId
    );
    const result = resizeSubtitleClipEdge({
      segment: drag.origSeg,
      edge: drag.edge,
      deltaMs,
      minStartMs: 0,
      maxEndMs: durMs(),
      prevEndMs,
      nextStartMs,
    });
    drag.appliedDeltaMs = result.appliedDeltaMs;
    drag.clamp = result.clamp;
    if (!result.changed) return;
    // Undo is pushed on the first frame that really moves the edge, so a drag
    // that only bumps into a bound costs no history step.
    if (!drag.undoPushed) {
      state.pushUndo(
        drag.edge === "in" ? "Resize subtitle in-point" : "Resize subtitle out-point"
      );
      drag.undoPushed = true;
    }
    state.setTranscript((tr) => ({
      ...tr,
      segments: tr.segments.map((s) =>
        s.id === drag.segmentId ? result.segment : s
      ),
    }));
  }

  function endSubClipEdgeDrag(e: PointerEvent): void {
    const drag = subClipEdgeDrag;
    if (!drag || drag.pointerId !== e.pointerId) return;
    const lane = (e.currentTarget as HTMLElement).closest(".tc-tl-lane--sub");
    if (lane?.hasPointerCapture?.(e.pointerId)) {
      lane.releasePointerCapture(e.pointerId);
    }
    if (!drag.active) {
      // A plain click on a handle is a click on the cue: narrow clips are mostly
      // handle, so it must still select and seek. Suppress the clip's own click
      // so the browser cannot run the same work twice (or not at all, when the
      // captured pointer retargets the click to the lane).
      suppressClipClick = true;
      state.setSelectedSegmentId(drag.segmentId);
      const seg = state.transcript().segments.find((s) => s.id === drag.segmentId);
      if (seg) {
        state.seekMs(seg.start_ms);
        state.setMode("subtitles");
      }
      subClipEdgeDrag = null;
      setResizingClipKey(null);
      return;
    }
    // A completed resize must not also fire the clip's click-to-seek.
    suppressClipClick = true;
    e.stopPropagation();
    const seg = state.transcript().segments.find((s) => s.id === drag.segmentId);
    if (drag.appliedDeltaMs === 0) {
      state.notify(
        "info",
        drag.edge === "in"
          ? "That line's in-point is already pinned — the cue before it ends right there"
          : "That line's out-point is already pinned — the next cue starts right there"
      );
    } else {
      const edgeLabel = drag.edge === "in" ? "in" : "out";
      const sign = drag.appliedDeltaMs > 0 ? "+" : "−";
      const edgeMs =
        drag.edge === "in"
          ? (seg?.start_ms ?? drag.origSeg.start_ms)
          : (seg?.end_ms ?? drag.origSeg.end_ms);
      state.notify(
        "success",
        `Set subtitle ${edgeLabel}-point to ${formatSegTime(edgeMs)} (${sign}${Math.abs(
          Math.round(drag.appliedDeltaMs)
        )} ms)${subClipClampNote(drag.clamp)} — Ctrl/⌘+Z to undo`
      );
    }
    subClipEdgeDrag = null;
    setResizingClipKey(null);
  }

  function cancelSubClipEdgeDrag(): void {
    subClipEdgeDrag = null;
    setResizingClipKey(null);
  }

  /** Shared teardown for the subtitle lane's cancel / lost-capture events. */
  function cancelSubClipDrags(): void {
    cancelSubClipDrag();
    cancelSubClipEdgeDrag();
  }

  /**
   * Arms a drag-to-retime on a redaction track bar. Nothing moves until the
   * pointer travels past the click threshold, so clicking a track keeps
   * selecting it and seeking to its start.
   */
  function beginRedClipDrag(e: PointerEvent, trackId: number): void {
    e.stopPropagation();
    if (e.button !== 0) return;
    const track = state.tracks().find((t) => t.track_id === trackId);
    if (!track || track.keyframes.length === 0) return;
    suppressTrackBarClick = false;
    redClipDrag = {
      pointerId: e.pointerId,
      trackId,
      startClientX: e.clientX,
      origTrack: track,
      active: false,
      undoPushed: false,
      appliedDeltaFrames: 0,
      clamped: false,
    };
  }

  function moveRedClipDrag(e: PointerEvent): void {
    const drag = redClipDrag;
    if (!drag || drag.pointerId !== e.pointerId) return;
    const dxPx = e.clientX - drag.startClientX;
    if (!drag.active) {
      if (Math.abs(dxPx) < REDACTION_CLIP_DRAG_THRESHOLD_PX) return;
      drag.active = true;
      state.setSelectedTrackId(drag.trackId);
      setDraggingTrackId(drag.trackId);
      (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    }
    e.stopPropagation();
    e.preventDefault();
    // Always retime from the track as it was when the drag started, so
    // successive pointer moves stay absolute instead of compounding.
    const rawDeltaMs = dxPx / pxPerMs();
    const frameMs = 1000 / Math.max(1, fps());
    const deltaMs = state.timelineSnap()
      ? Math.round(rawDeltaMs / frameMs) * frameMs
      : Math.round(rawDeltaMs);
    const result = dragRedactionTrack(drag.origTrack, deltaMs / frameMs, totalFrames());
    drag.appliedDeltaFrames = result.appliedDeltaFrames;
    drag.clamped = result.clamped;
    if (!result.changed) return;
    // Undo is pushed on the first frame that really moves the track, so a drag
    // that only bumps into a media edge costs no history step.
    if (!drag.undoPushed) {
      state.pushUndo("Move privacy track");
      drag.undoPushed = true;
    }
    state.setTracks((prev) =>
      prev.map((t) => (t.track_id === drag.trackId ? result.track : t))
    );
  }

  function endRedClipDrag(e: PointerEvent): void {
    const drag = redClipDrag;
    if (!drag || drag.pointerId !== e.pointerId) return;
    const target = e.currentTarget as HTMLElement;
    if (drag.active) {
      suppressTrackBarClick = true;
      e.stopPropagation();
      if (target.hasPointerCapture?.(e.pointerId)) {
        target.releasePointerCapture(e.pointerId);
      }
      if (drag.appliedDeltaFrames === 0) {
        state.notify(
          "info",
          "That privacy track is already pinned to the edge of the timeline"
        );
      } else {
        const live =
          state.tracks().find((t) => t.track_id === drag.trackId) ??
          drag.origTrack;
        const lastKf = live.keyframes[live.keyframes.length - 1];
        const sMs = frameToMs(live.keyframes[0].frame_index, fps());
        const eMs = frameToMs(lastKf.frame_index, fps());
        const sign = drag.appliedDeltaFrames > 0 ? "+" : "−";
        const deltaSec = (Math.abs(drag.appliedDeltaFrames) / fps()).toFixed(2);
        state.notify(
          "success",
          `Retimed ${redactionKindLabel(live.kind)} #${live.track_id} to ${formatSegTime(
            sMs
          )} → ${formatSegTime(eMs)} (${sign}${deltaSec}s)${
            drag.clamped ? " — stopped at the timeline edge" : ""
          } — Ctrl/⌘+Z to undo`
        );
      }
    }
    redClipDrag = null;
    setDraggingTrackId(null);
  }

  function cancelRedClipDrag(): void {
    redClipDrag = null;
    setDraggingTrackId(null);
  }

  /** The dragged cue as it sits after the last live drag frame. */
  function draggedSegment(drag: SubClipDragState): TranscriptSegment {
    const live = state.transcript().segments.find((s) => s.id === drag.segmentId);
    return live ?? drag.origSeg;
  }

  function scrubAtClientX(clientX: number): void {
    if (!canvasEl) return;
    const rect = canvasEl.getBoundingClientRect();
    if (rect.width <= 0) return;
    const x = Math.max(0, Math.min(rect.width, clientX - rect.left));
    const rawMs = Math.round(x / pxPerMs());
    const target = state.timelineSnap()
      ? Math.round(rawMs / Math.max(1, 1000 / fps())) * Math.max(1, 1000 / fps())
      : rawMs;
    state.seekMs(target);
  }

  const busy = () => state.busyJob() !== null;
  const enabledCutCount = createMemo(
    () => state.cutSpans().filter((c) => c.enabled).length
  );
  const enabledCutSec = createMemo(() =>
    totalCutSeconds(state.cutSpans(), durMs())
  );
  const cutsNeedTidy = createMemo(() =>
    hasOverlappingCutSpans(state.cutSpans())
  );

  function deriveSilencesFromTranscript(minMs = 400): CutSpan[] {
    const segs = state.transcript().segments;
    const out: CutSpan[] = [];
    let cursor = 0;
    for (const seg of segs) {
      if (seg.start_ms - cursor >= minMs) {
        out.push({
          start_ms: cursor,
          end_ms: seg.start_ms,
          reason: "silence",
          enabled: true,
        });
      }
      cursor = Math.max(cursor, seg.end_ms);
    }
    if (durMs() - cursor >= minMs) {
      out.push({
        start_ms: cursor,
        end_ms: durMs(),
        reason: "silence",
        enabled: true,
      });
    }
    return out;
  }

  async function onDetectSilences(): Promise<void> {
    if (!state.settings().enableSilenceDetection) {
      state.notify("info", "Silence detection is disabled in Settings");
      return;
    }
    const minMs = state.settings().minSilenceMs;
    state.setBusyJob("Detect Silences");
    try {
      let detected: CutSpan[];
      if (isTauriRuntime() && !state.isDemoMedia()) {
        detected = await commands.detectSilencesLocal(
          state.project().media,
          minMs
        );
      } else if (state.isDemoMedia()) {
        detected = sampleSilences();
      } else {
        detected = deriveSilencesFromTranscript(minMs);
      }
      if (detected.length === 0) {
        state.notify(
          "info",
          `No silence spans >= ${(minMs / 1000).toFixed(2)}s detected`
        );
        return;
      }
      state.pushUndo("Detect silence spans");
      const merged = mergeCutSpans(state.cutSpans(), detected, "silence");
      state.setCutSpans(merged);
      const savedSec = totalCutSeconds(merged, durMs());
      state.notify(
        "success",
        `Detected ${detected.length} silence span(s) — ${savedSec.toFixed(1)}s cut in total`
      );
    } catch (e) {
      state.notify("error", `Silence detection failed: ${String(e)}`);
    } finally {
      state.clearBusyJob();
    }
  }

  async function onDetectBadTakes(): Promise<void> {
    if (!state.settings().enableBadTakeDetection) {
      state.notify("info", "Repeated take detection is disabled in Settings");
      return;
    }
    const tr = state.transcript();
    if (tr.segments.length < 2) return;
    state.setBusyJob("Detect Bad Takes");
    try {
      const detected = isTauriRuntime()
        ? await commands.detectRepeatedTakesLocal(tr)
        : detectRepeatedTakesFallback(tr);
      if (detected.length === 0) {
        state.notify("info", "No repeated takes detected in transcript");
        return;
      }
      state.pushUndo("Detect repeated takes");
      const merged = mergeCutSpans(
        state.cutSpans(),
        detected,
        "repeated_take"
      );
      state.setCutSpans(merged);
      const savedSec = totalCutSeconds(merged, durMs());
      state.notify(
        "success",
        `Detected ${detected.length} repeated take(s) — ${savedSec.toFixed(1)}s cut in total`
      );
    } catch (e) {
      state.notify("error", `Bad take detection failed: ${String(e)}`);
    } finally {
      state.clearBusyJob();
    }
  }

  function onClearCuts(): void {
    if (state.cutSpans().length === 0) return;
    state.pushUndo("Clear all cut spans");
    state.setCutSpans([]);
    state.setSelectedCutIndex(null);
    state.setSkipCutsOnPlayback(false);
    state.notify("info", "Cleared Smart Auto-Cut spans");
  }

  const plateTracks = createMemo(() =>
    state.tracks().filter((t) => t.kind === "license_plate")
  );
  const faceTracks = createMemo(() =>
    state.tracks().filter((t) => t.kind === "face")
  );
  const piiTracks = createMemo(() =>
    state
      .tracks()
      .filter((t) => t.kind === "screen_pii" || t.kind === "qr_code")
  );

  const plateLayout = createMemo(() =>
    computeRedactionLaneLayout(
      plateTracks(),
      state.shieldCfg(),
      totalFrames(),
      fps(),
      pxPerMs()
    )
  );
  const faceLayout = createMemo(() =>
    computeRedactionLaneLayout(
      faceTracks(),
      state.shieldCfg(),
      totalFrames(),
      fps(),
      pxPerMs()
    )
  );
  const piiLayout = createMemo(() =>
    computeRedactionLaneLayout(
      piiTracks(),
      state.shieldCfg(),
      totalFrames(),
      fps(),
      pxPerMs()
    )
  );

  const laneLayout = (lane: RedactionLaneKey): RedactionLaneLayout => {
    switch (lane) {
      case "plate":
        return plateLayout();
      case "face":
        return faceLayout();
      case "pii":
        return piiLayout();
    }
  };

  const isLaneExpanded = (lane: RedactionLaneKey): boolean =>
    expandedLanes()[lane] && laneLayout(lane).rowCount > 1;

  const laneHeightPx = (lane: RedactionLaneKey): number => {
    const layout = laneLayout(lane);
    if (!expandedLanes()[lane] || layout.rowCount <= 1) {
      return RED_LANE_COLLAPSED_H;
    }
    return layout.rowCount * RED_SUBLANE_H + RED_SUBLANE_PAD_Y * 2;
  };

  const overlappingLaneKeys = createMemo<RedactionLaneKey[]>(() => {
    const keys: RedactionLaneKey[] = [];
    if (plateLayout().rowCount > 1) keys.push("plate");
    if (faceLayout().rowCount > 1) keys.push("face");
    if (piiLayout().rowCount > 1) keys.push("pii");
    return keys;
  });

  const allOverlappingExpanded = createMemo(() => {
    const keys = overlappingLaneKeys();
    return keys.length > 0 && keys.every((k) => expandedLanes()[k]);
  });

  function trackBarClasses(track: RedactionTrack): [string, string] {
    const isRejected = state.trackVerdicts()[track.track_id] === "not_pii";
    if (isRejected) {
      return ["tc-tl-rbar tc-tl-rbar--rejected", ""];
    }
    if (track.whitelisted) {
      return ["tc-tl-rbar tc-tl-rbar--whitelist", ""];
    }
    switch (track.kind) {
      case "license_plate":
        return [
          "tc-tl-rbar tc-tl-rbar--plate",
          "tc-tl-rbar-pad tc-tl-rbar-pad--plate",
        ];
      case "face":
        return [
          "tc-tl-rbar tc-tl-rbar--face",
          "tc-tl-rbar-pad tc-tl-rbar-pad--face",
        ];
      case "screen_pii":
      case "qr_code":
        return [
          "tc-tl-rbar tc-tl-rbar--pii",
          "tc-tl-rbar-pad tc-tl-rbar-pad--pii",
        ];
    }
  }

  function adaptiveTrackLabel(track: RedactionTrack, widthPx: number): string {
    const isRejected = state.trackVerdicts()[track.track_id] === "not_pii";
    const full = track.whitelisted
      ? `Creator #${track.track_id}`
      : isRejected
        ? `Not PII #${track.track_id}`
        : `#${track.track_id}`;
    const short = `#${track.track_id}`;
    if (widthPx >= full.length * 6.4 + 12) return full;
    if (widthPx >= short.length * 6.4 + 10) return short;
    return "";
  }

  function trackTooltip(item: PositionedTrack): string {
    const { track, sMs, eMs } = item;
    const isRejected = state.trackVerdicts()[track.track_id] === "not_pii";
    const status = track.whitelisted
      ? " · Whitelisted"
      : isRejected
        ? " · Not PII"
        : "";
    const durSec = ((eMs - sMs) / 1000).toFixed(2);
    return `${redactionKindLabel(track.kind)} #${track.track_id}${status} · ${formatSegTime(sMs)} – ${formatSegTime(eMs)} (${durSec}s) · drag to retime, click to select`;
  }

  function renderSingleTrackBar(
    item: PositionedTrack,
    topPx: number,
    heightPx: number
  ) {
    const track = item.track;
    const isSelected = () => state.selectedTrackId() === track.track_id;
    const isHovered = () => hoveredTrackId() === track.track_id;
    const isAtPlayhead = () => {
      const cur = state.currentMs();
      return cur >= item.sMs && cur <= item.eMs;
    };
    const isDragging = () => draggingTrackId() === track.track_id;
    const classes = () => trackBarClasses(track);
    const label = () => adaptiveTrackLabel(track, item.widthPx);

    return (
      <>
        <Show
          when={
            state.shieldCfg().temporal_padding_frames > 0 &&
            classes()[1] !== "" &&
            (isSelected() || isHovered())
          }
        >
          <div
            class={classes()[1]}
            style={{
              left: `${item.padLeftPx.toFixed(1)}px`,
              width: `${item.padWidthPx.toFixed(1)}px`,
              top: `${Math.max(1, topPx - 1)}px`,
              height: `${heightPx + 2}px`,
            }}
          />
        </Show>
        <div
          class={[
            classes()[0],
            isSelected() ? "tc-tl-rbar--selected" : "",
            isAtPlayhead() ? "tc-tl-rbar--playhead" : "",
            isDragging() ? "tc-tl-rbar--dragging" : "",
          ]
            .filter(Boolean)
            .join(" ")}
          style={{
            left: `${item.leftPx.toFixed(1)}px`,
            width: `${item.widthPx.toFixed(1)}px`,
            top: `${topPx}px`,
            height: `${heightPx}px`,
          }}
          title={trackTooltip(item)}
          aria-label={`${redactionKindLabel(track.kind)} track ${track.track_id}, ${formatSegTime(
            item.sMs
          )} to ${formatSegTime(item.eMs)}. Drag to retime, click to select.`}
          onMouseEnter={() => setHoveredTrackId(track.track_id)}
          onMouseLeave={() => {
            if (hoveredTrackId() === track.track_id) {
              setHoveredTrackId(null);
            }
          }}
          onPointerDown={(e) => beginRedClipDrag(e, track.track_id)}
          onClick={(e) => {
            e.stopPropagation();
            if (suppressTrackBarClick) {
              suppressTrackBarClick = false;
              return;
            }
            state.setSelectedTrackId(track.track_id);
            state.seekMs(item.sMs);
            state.setMode("shield");
          }}
        >
          {label()}
        </div>
      </>
    );
  }

  function renderRedactionHeader(
    lane: RedactionLaneKey,
    count: () => number,
    icon: () => ReturnType<Component>
  ) {
    const layout = () => laneLayout(lane);
    const hasOverlaps = () => layout().rowCount > 1;
    const expanded = () => isLaneExpanded(lane);
    const swatchClass = `tc-tl-swatch tc-tl-swatch--${lane}`;

    return (
      <div
        class={[
          "tc-tl-header-cell tc-tl-header-cell--red",
          hasOverlaps() ? "tc-tl-header-cell--expandable" : "",
          expanded() ? "tc-tl-header-cell--expanded" : "",
        ]
          .filter(Boolean)
          .join(" ")}
        style={{ height: `${laneHeightPx(lane)}px` }}
        title={
          hasOverlaps()
            ? expanded()
              ? `Collapse ${redactionLaneDisplayName(lane)} into merged overlap clusters`
              : `Expand ${redactionLaneDisplayName(lane)} into ${layout().rowCount} packed sub-lanes`
            : redactionLaneDisplayName(lane)
        }
        onClick={() => {
          if (hasOverlaps()) toggleLaneExpanded(lane);
        }}
      >
        <span class={swatchClass} />
        <span
          class={
            hasOverlaps()
              ? expanded()
                ? "tc-tl-chev tc-tl-chev--open"
                : "tc-tl-chev"
              : "tc-tl-chev tc-tl-chev--hidden"
          }
          aria-hidden="true"
        >
          <IconChevronDown />
        </span>
        <div class="tc-tl-header-stack">
          <div class="tc-tl-header-top">
            {icon()}
            <span class="tc-tl-header-name">
              {redactionLaneDisplayName(lane)}
            </span>
            <span class="tc-tl-header-count tc-mono">{count()}</span>
          </div>
          <Show when={expanded()}>
            <span class="tc-tl-header-sub">
              {layout().rowCount} packed rows
            </span>
          </Show>
        </div>
      </div>
    );
  }

  function renderRedactionLane(lane: RedactionLaneKey, altBg: boolean) {
    const layout = () => laneLayout(lane);
    const expanded = () => isLaneExpanded(lane);
    const sublaneDividers = () => {
      const n = layout().rowCount;
      const out: number[] = [];
      for (let r = 1; r < n; r++) out.push(r);
      return out;
    };

    return (
      <div
        class={
          altBg
            ? "tc-tl-lane tc-tl-lane--alt tc-tl-lane--red"
            : "tc-tl-lane tc-tl-lane--red"
        }
        style={{ height: `${laneHeightPx(lane)}px` }}
        onPointerMove={moveRedClipDrag}
        onPointerUp={endRedClipDrag}
        onPointerCancel={cancelRedClipDrag}
        onLostPointerCapture={cancelRedClipDrag}
      >
        <Show
          when={expanded()}
          fallback={
            <For each={layout().clusters}>
              {(cluster) => {
                if (cluster.items.length === 1) {
                  return renderSingleTrackBar(
                    cluster.items[0],
                    4,
                    RED_LANE_COLLAPSED_H - 8
                  );
                }
                const selectedInCluster = () =>
                  cluster.items.find(
                    (it) => it.track.track_id === state.selectedTrackId()
                  ) ?? null;
                const isAtPlayhead = () => {
                  const cur = state.currentMs();
                  return cur >= cluster.sMs && cur <= cluster.eMs;
                };
                const idsPreview = () => {
                  const first = cluster.items[0].track.track_id;
                  const last =
                    cluster.items[cluster.items.length - 1].track.track_id;
                  return `#${first}–#${last}`;
                };
                const clusterTitle = () => {
                  const idList = cluster.items
                    .slice(0, 8)
                    .map((it) => `#${it.track.track_id}`)
                    .join(", ");
                  const more =
                    cluster.items.length > 8
                      ? ` +${cluster.items.length - 8} more`
                      : "";
                  return `${cluster.items.length} overlapping ${redactionLaneDisplayName(lane).toLowerCase()} (${idList}${more}) · ${formatSegTime(cluster.sMs)} – ${formatSegTime(cluster.eMs)} — Click to expand`;
                };
                const compact = () => cluster.widthPx < 36;
                const tiny = () => cluster.widthPx < 20;

                return (
                  <div
                    class={[
                      `tc-tl-cluster tc-tl-cluster--${lane}`,
                      compact() ? "tc-tl-cluster--compact" : "",
                      isAtPlayhead() ? "tc-tl-cluster--playhead" : "",
                      selectedInCluster() ? "tc-tl-cluster--has-selected" : "",
                    ]
                      .filter(Boolean)
                      .join(" ")}
                    style={{
                      left: `${cluster.leftPx.toFixed(1)}px`,
                      width: `${cluster.widthPx.toFixed(1)}px`,
                    }}
                    title={clusterTitle()}
                    onPointerDown={(e) => e.stopPropagation()}
                    onClick={(e) => {
                      e.stopPropagation();
                      const clickMs = clientXToTimelineMs(e.clientX);
                      const hit =
                        cluster.items.find(
                          (it) => clickMs >= it.sMs && clickMs <= it.eMs
                        ) ?? cluster.items[0];
                      setExpandedLanes((prev) => ({ ...prev, [lane]: true }));
                      if (hit) {
                        state.setSelectedTrackId(hit.track.track_id);
                        state.seekMs(hit.sMs);
                        state.setMode("shield");
                      }
                    }}
                  >
                    <Show when={!tiny()}>
                      <Show
                        when={!compact()}
                        fallback={
                          <span class="tc-tl-cluster__mini tc-mono">
                            ×{cluster.items.length}
                          </span>
                        }
                      >
                        <span class="tc-tl-cluster__badge tc-mono">
                          ×{cluster.items.length}
                        </span>
                        <Show when={cluster.widthPx >= 78}>
                          <span class="tc-tl-cluster__ids tc-mono">
                            {idsPreview()}
                          </span>
                        </Show>
                      </Show>
                    </Show>

                    <Show when={selectedInCluster()}>
                      {(sel) => (
                        <div
                          class="tc-tl-cluster__sel-span"
                          style={{
                            left: `${Math.max(0, sel().leftPx - cluster.leftPx).toFixed(1)}px`,
                            width: `${Math.max(4, sel().widthPx).toFixed(1)}px`,
                          }}
                        />
                      )}
                    </Show>

                    <div class="tc-tl-density" aria-hidden="true">
                      <For each={cluster.density}>
                        {(intensity) => (
                          <span
                            class={`tc-tl-density__bin tc-tl-density__bin--${lane}`}
                            style={{
                              opacity: (0.2 + intensity * 0.8).toFixed(2),
                            }}
                          />
                        )}
                      </For>
                    </div>
                  </div>
                );
              }}
            </For>
          }
        >
          <>
            <For each={sublaneDividers()}>
              {(rowIdx) => (
                <div
                  class="tc-tl-sublane-sep"
                  style={{
                    top: `${RED_SUBLANE_PAD_Y + rowIdx * RED_SUBLANE_H}px`,
                  }}
                />
              )}
            </For>
            <For each={layout().packed}>
              {(item) =>
                renderSingleTrackBar(
                  item,
                  RED_SUBLANE_PAD_Y + item.row * RED_SUBLANE_H + 2,
                  RED_SUBLANE_H - 4
                )
              }
            </For>
          </>
        </Show>
      </div>
    );
  }

  return (
    <section ref={sectionEl} class="tc-timeline">
      {/* Top Drag-Splitter Handle for Resizing Timeline Drawer */}
      <div
        class={
          resizingTimeline()
            ? "tc-tl-resizer tc-tl-resizer--active"
            : "tc-tl-resizer"
        }
        title="Drag to resize timeline height · Double-click to reset"
        onDblClick={() => setTimelineHeightPx(240)}
        onPointerDown={(e) => {
          if (e.button !== 0) return;
          e.preventDefault();
          const currentH = sectionEl?.getBoundingClientRect().height ?? 240;
          timelineResizeDrag = {
            pointerId: e.pointerId,
            startY: e.clientY,
            startHeight: currentH,
          };
          setResizingTimeline(true);
          e.currentTarget.setPointerCapture(e.pointerId);
        }}
        onPointerMove={(e) => {
          if (!timelineResizeDrag || timelineResizeDrag.pointerId !== e.pointerId) {
            return;
          }
          const deltaY = timelineResizeDrag.startY - e.clientY;
          setTimelineHeightPx(timelineResizeDrag.startHeight + deltaY);
        }}
        onPointerUp={(e) => {
          if (timelineResizeDrag && timelineResizeDrag.pointerId === e.pointerId) {
            timelineResizeDrag = null;
            setResizingTimeline(false);
            if (e.currentTarget.hasPointerCapture(e.pointerId)) {
              e.currentTarget.releasePointerCapture(e.pointerId);
            }
          }
        }}
        onPointerCancel={() => {
          timelineResizeDrag = null;
          setResizingTimeline(false);
        }}
      />

      {/* Slim NLE Timeline Toolbar */}
      <div class="tc-tl-topbar">
        <div class="tc-tl-topbar__group">
          <button aria-label="Zoom out (Ctrl/⌘+-)"
            class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
            title="Zoom out (Ctrl/⌘+-)"
            onClick={() =>
              state.setTimelineZoom(Math.max(32, state.timelineZoom() - 20))
            }
          >
            <IconZoomOut />
          </button>
          <input
            class="tc-zoom-slider"
            type="range"
            min="32"
            max="240"
            step="4"
            value={Math.round(pxPerSec())}
            title={`Timeline zoom (${Math.round(pxPerSec())} px/s)`}
            onInput={(e) => {
              const v = Number(e.currentTarget.value);
              if (!Number.isNaN(v)) {
                state.setTimelineZoom(Math.max(32, Math.min(240, v)));
              }
            }}
          />
          <button aria-label="Zoom in (Ctrl/⌘++)"
            class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
            title="Zoom in (Ctrl/⌘++)"
            onClick={() =>
              state.setTimelineZoom(Math.min(240, state.timelineZoom() + 20))
            }
          >
            <IconZoomIn />
          </button>
          <button
            aria-label="Reset zoom to default (Ctrl/⌘+0)"
            class="tc-btn tc-btn--ghost tc-btn--sm"
            title="Reset zoom to default (Ctrl/⌘+0)"
            onClick={() =>
              state.setTimelineZoom(
                resolveZoomReset(state.settings().defaultTimelineZoom)
              )
            }
          >
            Reset
          </button>
          <button
            aria-label="Fit whole timeline to view (0)"
            class="tc-btn tc-btn--ghost tc-btn--sm"
            title="Fit whole timeline to view (0)"
            onClick={() => state.fitTimelineToView()}
          >
            Fit
          </button>
          <span class="tc-sep-v" />
          <button aria-label="Toggle frame-snapped scrubbing"
            class={
              state.timelineSnap()
                ? "tc-btn tc-btn--sm tc-btn--active"
                : "tc-btn tc-btn--ghost tc-btn--sm"
            }
            title="Toggle frame-snapped scrubbing"
            aria-pressed={state.timelineSnap()}
            onClick={() => state.setTimelineSnap(!state.timelineSnap())}
          >
            <IconMagnet />
            Snap
          </button>
          <Show when={overlappingLaneKeys().length > 0}>
            <button
              class={
                allOverlappingExpanded()
                  ? "tc-btn tc-btn--sm tc-btn--active"
                  : "tc-btn tc-btn--ghost tc-btn--sm"
              }
              title={
                allOverlappingExpanded()
                  ? "Collapse overlapping redaction lanes back into compact ×N clusters"
                  : "Expand overlapping redaction lanes into non-overlapping sub-rows"
              }
              aria-pressed={allOverlappingExpanded()}
              onClick={() => {
                const next = !allOverlappingExpanded();
                setExpandedLanes({ plate: next, face: next, pii: next });
              }}
            >
              {allOverlappingExpanded() ? "Collapse Lanes" : "Expand Lanes"}
            </button>
          </Show>
        </div>

        <div class="tc-tl-topbar__group">
          <button aria-label="Toggle Manual Edit Mode for Smart Auto-Cut: add missed silence/take cuts, resize bounds, or dismiss false cuts"
            class={
              state.autoCutManualEdit()
                ? "tc-btn tc-btn--sm tc-btn--active"
                : "tc-btn tc-btn--ghost tc-btn--sm"
            }
            aria-pressed={state.autoCutManualEdit()}
            title="Toggle Manual Edit Mode for Smart Auto-Cut: add missed silence/take cuts, resize bounds, or dismiss false cuts"
            onClick={() => {
              const next = !state.autoCutManualEdit();
              state.setAutoCutManualEdit(next);
              if (!next) {
                state.setSelectedCutIndex(null);
                setCutDrawDraft(null);
              }
            }}
          >
            <IconEdit />
            Manual Cuts
          </button>

          <Show when={state.settings().enableSilenceDetection}>
            <button
              class="tc-btn tc-btn--ghost tc-btn--sm"
              disabled={busy()}
              title={`Detect silence spans (>= ${(state.settings().minSilenceMs / 1000).toFixed(2)}s) with local Silero VAD`}
              onClick={() => void onDetectSilences()}
            >
              <IconScissors />
              Detect Silences
            </button>
          </Show>

          <Show
            when={
              state.settings().enableBadTakeDetection &&
              state.transcript().segments.length >= 2
            }
          >
            <button
              class="tc-btn tc-btn--ghost tc-btn--sm"
              disabled={busy()}
              title="Detect repeated / false-start takes from transcript"
              onClick={() => void onDetectBadTakes()}
            >
              Bad Takes
            </button>
          </Show>

          <Show when={state.cutSpans().length > 0}>
            <span class="tc-sep-v" />
            <button
              class={
                state.skipCutsOnPlayback()
                  ? "tc-btn tc-btn--sm tc-btn--active"
                  : "tc-btn tc-btn--ghost tc-btn--sm"
              }
              title="Automatically jump over enabled cut regions during playback"
              aria-pressed={state.skipCutsOnPlayback()}
              onClick={() =>
                state.setSkipCutsOnPlayback(!state.skipCutsOnPlayback())
              }
            >
              Skip Cuts ({enabledCutCount()} · {enabledCutSec().toFixed(1)}s)
            </button>
            <Show when={cutsNeedTidy()}>
              <button
                class="tc-btn tc-btn--ghost tc-btn--sm"
                title="Merge cut spans that overlap so each region shows one chip and the seconds cut match the export (undoable)"
                onClick={() => state.tidyAutoCutSpans()}
              >
                <IconMerge />
                Tidy Cuts
              </button>
            </Show>
            <button
              class="tc-btn tc-btn--ghost tc-btn--sm"
              title="Clear all Smart Auto-Cut spans (undoable)"
              onClick={() => onClearCuts()}
            >
              <IconClose />
              Clear Cuts
            </button>
          </Show>
        </div>
      </div>

      {/* Smart Auto-Cut Manual Edit Mode Strip */}
      <Show when={state.autoCutManualEdit()}>
        <div class="tc-cut-bar">
          <div class="tc-cut-bar__group">
            <span class="tc-manual-bar__label">
              <IconEdit />
              <span>Auto-Cut Manual</span>
            </span>
            <select
              class="tc-select"
              aria-label="New Cut Reason"
              value={newCutReason()}
              onFocus={() => state.setEditingText(true)}
              onBlur={() => state.setEditingText(false)}
              onChange={(e) =>
                setNewCutReason(e.currentTarget.value as CutReason)
              }
            >
              <option value="silence">Missed Silence</option>
              <option value="repeated_take">Missed Bad Take</option>
              <option value="manual">Manual Cut</option>
            </select>
            <button
              class="tc-btn tc-btn--sm"
              title="Add a 1.0s cut span starting at the playhead (or drag directly on the Audio lane)"
              onClick={() => {
                const start = Math.round(state.currentMs());
                addManualCutRange(start, start + 1_000, newCutReason());
              }}
            >
              <IconPlus />
              Add Cut
            </button>
            <Show
              when={selectedCut()}
              fallback={
                <span class="tc-muted tc-cut-bar__hint">
                  Drag on Audio lane to paint a missed cut · click a cut to edit or dismiss
                </span>
              }
            >
              {(sel) => (
                <>
                  <span class="tc-sep-v" />
                  <label class="tc-cut-bar__field">
                    <span>In</span>
                    <input
                      type="number"
                      step="0.1"
                      min="0"
                      class="tc-input tc-timing-input tc-mono"
                      value={cutStartDraft()}
                      onFocus={() => {
                        editingCutStart = true;
                        state.setEditingText(true);
                      }}
                      onInput={(e) => setCutStartDraft(e.currentTarget.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" && !e.isComposing)
                          e.currentTarget.blur();
                      }}
                      onBlur={() => {
                        editingCutStart = false;
                        commitSelectedCutTimes();
                        state.setEditingText(false);
                      }}
                    />
                  </label>
                  <label class="tc-cut-bar__field">
                    <span>Out</span>
                    <input
                      type="number"
                      step="0.1"
                      min="0"
                      class="tc-input tc-timing-input tc-mono"
                      value={cutEndDraft()}
                      onFocus={() => {
                        editingCutEnd = true;
                        state.setEditingText(true);
                      }}
                      onInput={(e) => setCutEndDraft(e.currentTarget.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" && !e.isComposing)
                          e.currentTarget.blur();
                      }}
                      onBlur={() => {
                        editingCutEnd = false;
                        commitSelectedCutTimes();
                        state.setEditingText(false);
                      }}
                    />
                  </label>
                  <select
                    class="tc-select"
                    aria-label="Selected Cut Label"
                    value={sel().cut.reason}
                    onFocus={() => state.setEditingText(true)}
                    onBlur={() => state.setEditingText(false)}
                    onChange={(e) => {
                      const nextReason = e.currentTarget.value as CutReason;
                      const prevCut = sel().cut;
                      if (nextReason === prevCut.reason) return;
                      state.pushUndo("Reclassify cut span");
                      state.setCutSpans((prev) =>
                        prev.map((c, j) =>
                          j === sel().idx ? { ...c, reason: nextReason } : c
                        )
                      );
                      state.recordLabelCorrection({
                        feature: "auto_cut",
                        correction: "reclassified_label",
                        machine_label: prevCut.reason,
                        user_label: nextReason,
                        machine_start_ms: prevCut.start_ms,
                        machine_end_ms: prevCut.end_ms,
                        user_start_ms: prevCut.start_ms,
                        user_end_ms: prevCut.end_ms,
                        model_version: cutModelVersionForReason(prevCut.reason),
                      });
                    }}
                  >
                    <option value="silence">Silence</option>
                    <option value="repeated_take">Repeated Take</option>
                    <option value="manual">Manual</option>
                  </select>
                  <button
                    class="tc-btn tc-btn--ghost tc-btn--sm"
                    onClick={() => {
                      const prevCut = sel().cut;
                      const nextEnabled = !prevCut.enabled;
                      state.pushUndo(nextEnabled ? "Enable cut span" : "Disable cut span");
                      state.setCutSpans((prev) =>
                        prev.map((c, j) =>
                          j === sel().idx ? { ...c, enabled: nextEnabled } : c
                        )
                      );
                      if (!nextEnabled && prevCut.reason !== "manual") {
                        state.recordLabelCorrection({
                          feature: "auto_cut",
                          correction: "false_label",
                          machine_label: prevCut.reason,
                          user_label: null,
                          machine_start_ms: prevCut.start_ms,
                          machine_end_ms: prevCut.end_ms,
                          model_version: cutModelVersionForReason(prevCut.reason),
                        });
                      }
                    }}
                  >
                    {sel().cut.enabled ? "Disable" : "Enable"}
                  </button>
                  <button
                    class="tc-btn tc-btn--danger tc-btn--sm"
                    title="Mark as false cut and remove"
                    onClick={() => removeCutSpan(sel().idx, true)}
                  >
                    False Cut
                  </button>
                </>
              )}
            </Show>
          </div>

          <FeedbackConsentPill />
        </div>
      </Show>

      <div
        ref={bodyEl}
        class="tc-tl-body"
        onWheel={(e) => {
          // Any manual wheel interaction (scroll or zoom) suspends follow.
          lastManualScrollAt = Date.now();
          if (!(e.ctrlKey || e.metaKey || e.altKey)) return;
          e.preventDefault();
          const prevZoom = state.timelineZoom();
          const step = e.deltaY < 0 ? 16 : -16;
          const nextZoom = Math.max(32, Math.min(240, prevZoom + step));
          if (nextZoom === prevZoom) return;

          // Keep the timestamp under the cursor anchored while zooming
          const scrollContainer = bodyEl;
          const canvas = canvasEl;
          let anchorMs: number | null = null;
          let viewportOffsetX = 0;
          if (scrollContainer && canvas) {
            const canvasRect = canvas.getBoundingClientRect();
            const cursorCanvasX = Math.max(0, e.clientX - canvasRect.left);
            anchorMs = cursorCanvasX / (prevZoom / 1000);
            viewportOffsetX = e.clientX - scrollContainer.getBoundingClientRect().left - 156;
          }

          state.setTimelineZoom(nextZoom);

          if (scrollContainer && anchorMs !== null) {
            const nextAnchorX = anchorMs * (nextZoom / 1000);
            scrollContainer.scrollLeft = Math.max(0, nextAnchorX - viewportOffsetX);
          }
        }}
      >
        <div class="tc-tl-grid">
          {/* Sticky-Left 156px Track Headers */}
          <div class="tc-tl-headers">
            <div class="tc-tl-header-cell tc-tl-header-cell--ruler tc-mono">
              Timecode
            </div>
            <Show when={state.settings().showTimelineSubtitlesLane}>
              <div class="tc-tl-header-cell tc-tl-header-cell--sub">
                <span class="tc-tl-swatch tc-tl-swatch--sub" />
                <span class="tc-tl-chev tc-tl-chev--hidden" aria-hidden="true" />
                <IconSubtitles />
                <span class="tc-tl-header-name">Subtitles</span>
                <span class="tc-tl-header-count tc-mono">
                  {state.transcript().segments.length}
                </span>
              </div>
            </Show>
            <Show when={state.settings().showTimelineAudioLane}>
              <div class="tc-tl-header-cell tc-tl-header-cell--wav">
                <span class="tc-tl-swatch tc-tl-swatch--wav" />
                <span class="tc-tl-chev tc-tl-chev--hidden" aria-hidden="true" />
                <IconWave />
                <span class="tc-tl-header-name">Audio</span>
              </div>
            </Show>
            <Show when={state.settings().showTimelinePlatesLane}>
              {renderRedactionHeader("plate", () => plateTracks().length, () => <IconPlate />)}
            </Show>
            <Show when={state.settings().showTimelineFacesLane}>
              {renderRedactionHeader("face", () => faceTracks().length, () => <IconFace />)}
            </Show>
            <Show when={state.settings().showTimelinePiiLane}>
              {renderRedactionHeader("pii", () => piiTracks().length, () => <IconMonitor />)}
            </Show>
          </div>

          {/* Multi-Track Canvas with Drag Scrubbing */}
          <div
            ref={canvasEl}
            id="tc-timeline-canvas"
            class="tc-tl-canvas"
            style={{ width: `${Math.round(contentWidthPx())}px` }}
            onPointerDown={(e) => {
              if (e.button !== 0) return;
              dragging = true;
              e.currentTarget.setPointerCapture(e.pointerId);
              scrubAtClientX(e.clientX);
            }}
            onPointerMove={(e) => {
              if (dragging) {
                scrubAtClientX(e.clientX);
              }
            }}
            onPointerUp={(e) => {
              if (dragging) {
                dragging = false;
                if (e.currentTarget.hasPointerCapture(e.pointerId)) {
                  e.currentTarget.releasePointerCapture(e.pointerId);
                }
              }
            }}
            onPointerCancel={() => {
              dragging = false;
            }}
            onLostPointerCapture={() => {
              dragging = false;
            }}
          >
            {/* 1. Zoom-Adaptive Ruler */}
            <div class="tc-tl-ruler">
              <For each={ticks().major}>
                {(tickMs) => (
                  <div
                    class="tc-tl-tick tc-mono"
                    style={{ left: `${(tickMs * pxPerMs()).toFixed(1)}px` }}
                  >
                    {formatSegTime(tickMs)}
                  </div>
                )}
              </For>
              <For each={ticks().minor}>
                {(tickMs) => (
                  <div
                    class="tc-tl-tick tc-tl-tick--minor"
                    style={{ left: `${(tickMs * pxPerMs()).toFixed(1)}px` }}
                  />
                )}
              </For>
            </div>

            {/* 2. Subtitle Lane */}
            <Show when={state.settings().showTimelineSubtitlesLane}>
              <div
                class="tc-tl-lane tc-tl-lane--sub"
                title="Double-click an empty spot to add a subtitle line here · drag a clip to retime it · drag its edges to set the in / out point"
                onPointerMove={(e) => {
                  // An armed edge resize owns the pointer; the retime drag does not.
                  if (subClipEdgeDrag) {
                    moveSubClipEdgeDrag(e);
                    return;
                  }
                  moveSubClipDrag(e);
                }}
                onPointerUp={(e) => {
                  if (subClipEdgeDrag) {
                    endSubClipEdgeDrag(e);
                    return;
                  }
                  endSubClipDrag(e);
                }}
                onPointerCancel={cancelSubClipDrags}
                onLostPointerCapture={cancelSubClipDrags}
                onDblClick={onSubtitleLaneDblClick}
              >
                <For each={state.transcript().segments}>
                  {(seg) => {
                    const left = () => seg.start_ms * pxPerMs();
                    const width = () =>
                      Math.max(16, (seg.end_ms - seg.start_ms) * pxPerMs());
                    const isActive = () =>
                      state.selectedSegmentId() === seg.id ||
                      (state.currentMs() >= seg.start_ms &&
                        state.currentMs() <= seg.end_ms);
                    const isDragging = () => draggingSegmentId() === seg.id;
                    const isResizingIn = () =>
                      resizingClipKey() === `${seg.id}:in`;
                    const isResizingOut = () =>
                      resizingClipKey() === `${seg.id}:out`;
                    return (
                      <div
                        class={[
                          "tc-tl-sub-clip",
                          isActive() ? "tc-tl-sub-clip--active" : "",
                          isDragging() ? "tc-tl-sub-clip--dragging" : "",
                          isResizingIn() || isResizingOut()
                            ? "tc-tl-sub-clip--resizing"
                            : "",
                        ]
                          .filter(Boolean)
                          .join(" ")}
                        style={{
                          left: `${left().toFixed(1)}px`,
                          width: `${width().toFixed(1)}px`,
                        }}
                        title={`${seg.text}\n${formatSegTime(seg.start_ms)} → ${formatSegTime(
                          seg.end_ms
                        )} · drag to retime, drag the edges to trim, click to select`}
                        aria-label={`Subtitle cue ${formatSegTime(seg.start_ms)} to ${formatSegTime(
                          seg.end_ms
                        )}: ${seg.text}. Drag to retime, drag its edges to trim, click to select.`}
                        onPointerDown={(e) => beginSubClipDrag(e, seg.id)}
                        onClick={(e) => {
                          e.stopPropagation();
                          if (suppressClipClick) {
                            suppressClipClick = false;
                            return;
                          }
                          state.setSelectedSegmentId(seg.id);
                          state.seekMs(seg.start_ms);
                          state.setMode("subtitles");
                        }}
                      >
                        {/* Ellipsis lives on the inner span: `text-overflow` is ignored
                            on the flex clip container itself, so narrow cues used to be
                            sliced mid-word with no truncation cue. */}
                        <span class="tc-tl-sub-clip__text">{seg.text}</span>
                        {/* Edge handles: drag the in / out point by hand instead of
                            parking the playhead and pressing `[` / `]`. */}
                        <span
                          class="tc-tl-sub-handle tc-tl-sub-handle--in"
                          title="Drag to set the in-point ( [ trims it at the playhead )"
                          aria-hidden="true"
                          onPointerDown={(e) => beginSubClipEdgeDrag(e, seg.id, "in")}
                        />
                        <span
                          class="tc-tl-sub-handle tc-tl-sub-handle--out"
                          title="Drag to set the out-point ( ] trims it at the playhead )"
                          aria-hidden="true"
                          onPointerDown={(e) =>
                            beginSubClipEdgeDrag(e, seg.id, "out")
                          }
                        />
                      </div>
                    );
                  }}
                </For>
              </div>
            </Show>

            {/* 3. Audio Waveform + Interactive Cut Spans / Silence Hints + Spoken PII Pins */}
            <Show when={state.settings().showTimelineAudioLane}>
              <div
                class={
                  state.autoCutManualEdit()
                    ? "tc-tl-lane tc-tl-lane--alt tc-tl-lane--wav tc-tl-lane--cut-draw"
                    : "tc-tl-lane tc-tl-lane--alt tc-tl-lane--wav"
                }
                onPointerDown={(e) => {
                  if (!state.autoCutManualEdit() || e.button !== 0) return;
                  e.stopPropagation();
                  const ms = clientXToTimelineMs(e.clientX);
                  setCutDrawDraft({
                    pointerId: e.pointerId,
                    anchorMs: ms,
                    curMs: ms,
                  });
                  e.currentTarget.setPointerCapture(e.pointerId);
                }}
                onPointerMove={(e) => {
                  const draft = cutDrawDraft();
                  if (draft && draft.pointerId === e.pointerId) {
                    e.stopPropagation();
                    setCutDrawDraft({
                      ...draft,
                      curMs: clientXToTimelineMs(e.clientX),
                    });
                  }
                  if (cutResizeDrag && cutResizeDrag.pointerId === e.pointerId) {
                    e.stopPropagation();
                    const drag = cutResizeDrag;
                    const ms = clientXToTimelineMs(e.clientX);
                    if (!drag.undoPushed) {
                      state.pushUndo(drag.edge === "move" ? "Move cut span" : "Resize cut span");
                      drag.undoPushed = true;
                    }
                    state.setCutSpans((prev) =>
                      prev.map((c, j) => {
                        if (j !== drag.index) return c;
                        if (drag.edge === "move") {
                          const spanMs = drag.origEnd - drag.origStart;
                          const ns = Math.max(
                            0,
                            Math.min(durMs() - spanMs, ms - drag.grabOffsetMs)
                          );
                          return { ...c, start_ms: ns, end_ms: ns + spanMs };
                        }
                        if (drag.edge === "start") {
                          return {
                            ...c,
                            start_ms: Math.max(0, Math.min(c.end_ms - 150, ms)),
                          };
                        }
                        return {
                          ...c,
                          end_ms: Math.min(durMs(), Math.max(c.start_ms + 150, ms)),
                        };
                      })
                    );
                  }
                }}
                onPointerUp={(e) => {
                  const draft = cutDrawDraft();
                  if (draft && draft.pointerId === e.pointerId) {
                    e.stopPropagation();
                    setCutDrawDraft(null);
                    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
                      e.currentTarget.releasePointerCapture(e.pointerId);
                    }
                    const spanMs = Math.abs(draft.curMs - draft.anchorMs);
                    if (spanMs >= 150) {
                      addManualCutRange(draft.anchorMs, draft.curMs, newCutReason());
                    } else {
                      state.setSelectedCutIndex(null);
                      state.seekMs(draft.anchorMs);
                    }
                  }
                  if (cutResizeDrag && cutResizeDrag.pointerId === e.pointerId) {
                    e.stopPropagation();
                    const drag = cutResizeDrag;
                    cutResizeDrag = null;
                    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
                      e.currentTarget.releasePointerCapture(e.pointerId);
                    }
                    if (drag.undoPushed) {
                      const updated = state.cutSpans()[drag.index];
                      if (updated) {
                        state.recordLabelCorrection({
                          feature: "auto_cut",
                          correction: "adjusted_bounds",
                          machine_label: updated.reason,
                          user_label: updated.reason,
                          machine_start_ms: drag.origStart,
                          machine_end_ms: drag.origEnd,
                          user_start_ms: updated.start_ms,
                          user_end_ms: updated.end_ms,
                          model_version: cutModelVersionForReason(updated.reason),
                        });
                      }
                    }
                  }
                }}
                onPointerCancel={() => {
                  setCutDrawDraft(null);
                  cutResizeDrag = null;
                }}
              >
                <Show when={state.settings().showTimelineWaveform}>
                  <svg
                    class="tc-tl-wav-svg"
                    style={{ width: `${(durMs() * pxPerMs()).toFixed(1)}px` }}
                    viewBox="0 0 1000 100"
                    preserveAspectRatio="none"
                  >
                    <path d={wavPath()} fill="currentColor" />
                  </svg>
                </Show>
                <Show
                  when={state.cutSpans().length > 0}
                  fallback={
                    <Show when={state.settings().showSilenceHints}>
                      <For each={silences()}>
                        {([sStart, sEnd]) => (
                          <div
                            class="tc-tl-silence"
                            style={{
                              left: `${(sStart * pxPerMs()).toFixed(1)}px`,
                              width: `${((sEnd - sStart) * pxPerMs()).toFixed(1)}px`,
                            }}
                            title="Silence span"
                          />
                        )}
                      </For>
                    </Show>
                  }
                >
                <For each={state.cutSpans()}>
                  {(cut, idx) => {
                    const leftPx = () => cut.start_ms * pxPerMs();
                    const widthPx = () =>
                      Math.max(8, (cut.end_ms - cut.start_ms) * pxPerMs());
                    const durSec = () =>
                      Math.max(0, (cut.end_ms - cut.start_ms) / 1000).toFixed(2);
                    const reasonText = () => cutReasonLabel(cut.reason);
                    const cutStyle = () => {
                      const isMovingThisCut = () =>
                        cutResizeDrag !== null &&
                        cutResizeDrag.index === idx() &&
                        cutResizeDrag.edge === "move";
                      const base = {
                        position: "absolute" as const,
                        left: `${leftPx().toFixed(1)}px`,
                        width: `${widthPx().toFixed(1)}px`,
                        cursor: state.autoCutManualEdit()
                          ? isMovingThisCut() ? "grabbing" : "grab"
                          : "pointer",
                        display: "flex",
                        "align-items": "flex-start",
                        "justify-content": "center",
                        overflow: "hidden",
                        "box-sizing": "border-box" as const,
                      };
                      if (cut.enabled) {
                        const hatch =
                          cut.reason === "repeated_take"
                            ? "repeating-linear-gradient(-45deg, rgba(255, 69, 58, 0.36) 0 5px, rgba(255, 159, 10, 0.18) 5px 10px)"
                            : "repeating-linear-gradient(-45deg, rgba(255, 69, 58, 0.34) 0 5px, rgba(255, 69, 58, 0.12) 5px 10px)";
                        return {
                          ...base,
                          top: "0px",
                          bottom: "0px",
                          "z-index": 3,
                          background: hatch,
                          "border-left": "1px solid var(--danger)",
                          "border-right": "1px solid var(--danger)",
                        };
                      }
                      return {
                        ...base,
                        top: "2px",
                        bottom: "2px",
                        "z-index": 2,
                        background: "transparent",
                        border: "1px dashed rgba(255, 69, 58, 0.55)",
                        "border-radius": "3px",
                        opacity: 0.72,
                      };
                    };

                    const isSelectedCut = () =>
                      state.autoCutManualEdit() && state.selectedCutIndex() === idx();

                    return (
                      <div
                        style={{
                          ...cutStyle(),
                          outline: isSelectedCut()
                            ? "1.5px solid var(--accent)"
                            : undefined,
                          "outline-offset": isSelectedCut() ? "-1px" : undefined,
                        }}
                        title={
                          state.autoCutManualEdit()
                            ? `${reasonText()} · ${durSec()}s — Drag to move, click to select & edit bounds or dismiss`
                            : `${reasonText()} · ${durSec()}s (${cut.enabled ? "Cut active" : "Cut disabled"}) — Click to toggle cut`
                        }
                        onPointerDown={(e) => {
                          e.stopPropagation();
                          if (e.button !== 0 || !state.autoCutManualEdit()) return;
                          const i = idx();
                          state.setSelectedCutIndex(i);
                          cutResizeDrag = {
                            pointerId: e.pointerId,
                            index: i,
                            edge: "move",
                            grabOffsetMs:
                              clientXToTimelineMs(e.clientX) - cut.start_ms,
                            origStart: cut.start_ms,
                            origEnd: cut.end_ms,
                            undoPushed: false,
                          };
                          (e.currentTarget.closest(".tc-tl-lane--wav") as HTMLElement | null)?.setPointerCapture(
                            e.pointerId
                          );
                        }}
                        onClick={(e) => {
                          e.stopPropagation();
                          const i = idx();
                          if (state.autoCutManualEdit()) {
                            state.setSelectedCutIndex(i);
                            state.seekMs(cut.start_ms);
                            return;
                          }
                          const nextEnabled = !cut.enabled;
                          state.pushUndo(nextEnabled ? "Enable cut span" : "Disable cut span");
                          state.setCutSpans((prev) =>
                            prev.map((c, j) =>
                              j === i ? { ...c, enabled: nextEnabled } : c
                            )
                          );
                          if (!nextEnabled && cut.reason !== "manual") {
                            state.recordLabelCorrection({
                              feature: "auto_cut",
                              correction: "false_label",
                              machine_label: cut.reason,
                              user_label: null,
                              machine_start_ms: cut.start_ms,
                              machine_end_ms: cut.end_ms,
                              model_version: cutModelVersionForReason(cut.reason),
                            });
                          }
                        }}
                      >
                        <Show when={state.autoCutManualEdit()}>
                          <div
                            class="tc-tl-cut-handle tc-tl-cut-handle--left"
                            title="Drag to adjust cut start"
                            onPointerDown={(e) => {
                              e.stopPropagation();
                              const i = idx();
                              state.setSelectedCutIndex(i);
                              cutResizeDrag = {
                                pointerId: e.pointerId,
                                index: i,
                                edge: "start",
                                grabOffsetMs: 0,
                                origStart: cut.start_ms,
                                origEnd: cut.end_ms,
                                undoPushed: false,
                              };
                              (e.currentTarget.closest(".tc-tl-lane--wav") as HTMLElement | null)?.setPointerCapture(
                                e.pointerId
                              );
                            }}
                          />
                          <div
                            class="tc-tl-cut-handle tc-tl-cut-handle--right"
                            title="Drag to adjust cut end"
                            onPointerDown={(e) => {
                              e.stopPropagation();
                              const i = idx();
                              state.setSelectedCutIndex(i);
                              cutResizeDrag = {
                                pointerId: e.pointerId,
                                index: i,
                                edge: "end",
                                grabOffsetMs: 0,
                                origStart: cut.start_ms,
                                origEnd: cut.end_ms,
                                undoPushed: false,
                              };
                              (e.currentTarget.closest(".tc-tl-lane--wav") as HTMLElement | null)?.setPointerCapture(
                                e.pointerId
                              );
                            }}
                          />
                        </Show>
                        <Show when={widthPx() >= 34}>
                          <span
                            class="tc-mono"
                            style={{
                              "font-size": "9px",
                              "font-weight": 600,
                              "line-height": "14px",
                              padding: "0 3px",
                              color: cut.enabled
                                ? "var(--danger)"
                                : "var(--fg-3)",
                              "pointer-events": "none",
                              "white-space": "nowrap",
                            }}
                          >
                            {cut.reason === "repeated_take" ? "TAKE" : "CUT"}
                          </span>
                        </Show>
                      </div>
                    );
                  }}
                </For>
              </Show>
              <Show when={cutDrawDraft()}>
                {(draft) => {
                  const s = () => Math.min(draft().anchorMs, draft().curMs);
                  const e = () => Math.max(draft().anchorMs, draft().curMs);
                  return (
                    <div
                      class="tc-tl-cut-preview"
                      style={{
                        left: `${(s() * pxPerMs()).toFixed(1)}px`,
                        width: `${Math.max(4, (e() - s()) * pxPerMs()).toFixed(1)}px`,
                      }}
                    />
                  );
                }}
              </Show>
              <Show when={state.settings().showTimelinePiiPins}>
                <For each={state.transcript().segments}>
                  {(seg) => {
                    const resolved = () =>
                      resolveSpokenPii(
                        seg.id,
                        seg.text,
                        state.spokenPiiOverrides(),
                        spokenPiiOptionsFromSettings(state.settings())
                      );
                    return (
                      <Show when={resolved().kind !== null}>
                        <div
                          class="tc-tl-pii-pin"
                          style={{
                            left: `${(seg.start_ms * pxPerMs()).toFixed(1)}px`,
                            width: `${Math.max(8, (seg.end_ms - seg.start_ms) * pxPerMs()).toFixed(1)}px`,
                          }}
                          title={
                            state.beepedSegments().has(seg.id)
                              ? `Spoken PII Auto-Beep armed (${resolved().kind})`
                              : resolved().source === "manual_added"
                                ? `Manual Spoken PII (${resolved().kind})`
                                : `Spoken PII detected (${resolved().kind})`
                          }
                        />
                      </Show>
                    );
                  }}
                </For>
              </Show>
            </div>
            </Show>

            {/* 4. License Plate Lane */}
            <Show when={state.settings().showTimelinePlatesLane}>
              {renderRedactionLane("plate", false)}
            </Show>

            {/* 5. Face Lane */}
            <Show when={state.settings().showTimelineFacesLane}>
              {renderRedactionLane("face", true)}
            </Show>

            {/* 6. Screen PII / QR Lane */}
            <Show when={state.settings().showTimelinePiiLane}>
              {renderRedactionLane("pii", false)}
            </Show>

            {/* Playhead Needle */}
            <div
              class="tc-playhead"
              style={{ left: `${playheadPx().toFixed(1)}px` }}
            >
              <div class="tc-playhead__head" />
            </div>
          </div>
        </div>
      </div>
    </section>
  );
};
