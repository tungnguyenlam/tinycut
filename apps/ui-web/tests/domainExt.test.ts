import assert from "node:assert/strict";
import test from "node:test";
import {
  adjustTrackFrameRange,
  advancePlayheadMs,
  clampSeekMs,
  pageSeekMs,
  collectUnarmedSpokenPii,
  collectArmedSpokenPii,
  collectUnblurredShieldTracks,
  collectBlurredShieldTracks,
  computeFollowScrollLeft,
  computeSeekRevealScrollLeft,
  CUT_SKIP_BRIDGE_MS,
  hasOverlappingCutSpans,
  mergeEnabledCutSpans,
  netNewCutMs,
  replaceCutSpan,
  tidyCutSpans,
  totalEnabledCutMs,
  computeSubtitleCps,
  computeThreeWayDiff,
  computeVideoContentRect,
  countConsecutiveDuplicateLines,
  countLongSubtitleLines,
  countOverlappingSubtitles,
  computePlannedCueDurationMs,
  countTooShortSubtitles,
  countTooFastSubtitles,
  capitalizeLineText,
  capitalizeTranscriptSegments,
  countCapitalizableLines,
  dedupeTranscriptSegments,
  dragRedactionTrack,
  dragTranscriptSegment,
  findOverlappingSubtitlePairs,
  deleteTranscriptSegment,
  detectSpokenPii,
  findAdjacentSpokenPiiSegment,
  duplicateTranscriptSegment,
  findSearchMatches,
  formatSmpte,
  formatTransportTimecode,
  hexToAssColor,
  normalizeHexColor,
  sanitizeAssFontName,
  insertSubtitleCueAtMs,
  interpolateTrackAt,
  expandBox,
  mergeTranscriptSegments,
  moveTranscriptSegment,
  splitTranscriptSegment,
  splitTranscriptSegmentAtMs,
  prepareExportTranscript,
  formatHasNativeSpeaker,
  RECOMMENDED_MAX_CPS,
  RECOMMENDED_MAX_LINE_CHARS,
  remapTranscriptForCuts,
  resolveCpsTooFast,
  resolveCmdCopyShortcut,
  resolveEscapeStep,
  resizeSegmentToReadingSpeed,
  resizeSubtitleClipEdge,
  subtitleClipNeighbors,
  resolveLineTooLong,
  parseSubtitleImport,
  renderExportLocal,
  resolveExportPreviewWindow,
  EXPORT_PREVIEW_MAX_LINES,
  resolveLongSubtitleLines,
  resolveOverlappingSubtitles,
  resolveTelemetryErasureNotice,
  resolveModelIntegrityBadge,
  resolveModelIntegrityNotice,
  summarizeModelIntegrity,
  isCueTooShort,
  resolveTooShortSubtitleDurations,
  RECOMMENDED_MIN_CUE_DURATION_MS,
  resolveTooFastSubtitleDurations,
  resolveSegmentPreview,
  resolveTimelineEndMs,
  resolveTimelineInsertClick,
  resolveZoomToFit,
  resolveZoomReset,
  resolveSpokenPii,
  sanitizeFileTitle,
  sanitizeSpeakerLabel,
  scrubPiiLocal,
  shiftAllTranscriptTimes,
  shiftTranscriptSegment,
  smartCutExportPlan,
  stepFrameSeek,
  stepMatchCursor,
  trimTranscriptSegmentEdge,
  MAX_FILE_TITLE_CHARS,
  MAX_PROJECT_TITLE_CHARS,
  normalizeProjectTitle,
  MIN_SUBTITLE_TRIM_DURATION_MS,
  SUBTITLE_CLIP_DRAG_THRESHOLD_PX,
  TIMELINE_HEADER_WIDTH_PX,
  TIMELINE_INSERT_PRIMARY_BUTTON,
  toggleSpokenPiiMarker,
  wrapSubtitleLine,
  isFillerToken,
  countFillersInText,
  planFillerCleanup,
  stripFillersText,
} from "../src/domainExt.ts";
import type {
  CutSpan,
  ModelIntegrityLike,
  RedactionTrack,
  TelemetryErasureReceipt,
  Transcript,
  TranscriptSegment,
} from "../src/bindings.ts";
import {
  createDefaultStudioSettings,
  normalizeStudioSettings,
  spokenPiiOptionsFromSettings,
  subtitleStyleBinding,
} from "../src/settings.ts";
import { DEFAULT_INSERT_CUE_DURATION_MS } from "../src/domainExt.ts";

function cut(
  start_ms: number,
  end_ms: number,
  reason: CutSpan["reason"] = "silence",
  enabled = true
): CutSpan {
  return { start_ms, end_ms, reason, enabled };
}

test("totalEnabledCutMs counts an overlapping cut region only once, like the exporter", () => {
  // Silence + bad take + hand-painted cut all cover [3000, 5500]; a naive per-span sum would
  // report 4.2s here and advertise seconds the Cut EDL never removes.
  const cuts = [
    cut(4_000, 5_500, "silence"),
    cut(3_000, 4_200, "repeated_take"),
    cut(5_500, 6_000, "manual"),
    cut(1_000, 2_000, "silence", false),
    cut(9_000, 12_000, "silence"),
  ];

  assert.equal(totalEnabledCutMs(cuts), 6_000);
  // Clamped to the media, only 9s-10s of the over-long span is really cut.
  assert.equal(totalEnabledCutMs(cuts, 10_000), 4_000);
  assert.equal(totalEnabledCutMs([], 10_000), 0);
  assert.equal(totalEnabledCutMs([cut(0, 40_000, "manual")], 10_000), 10_000);
  // Degenerate and disabled spans remove nothing.
  assert.equal(totalEnabledCutMs([cut(500, 500), cut(0, 9_000, "silence", false)]), 0);

  // mergeEnabledCutSpans is the same merge the exporter runs.
  assert.deepEqual(mergeEnabledCutSpans(cuts, { durationMs: 10_000 }), [
    [3_000, 6_000],
    [9_000, 10_000],
  ]);
  // With no duration the spans are used verbatim.
  assert.deepEqual(mergeEnabledCutSpans(cuts), [
    [3_000, 6_000],
    [9_000, 12_000],
  ]);
});

test("CUT_SKIP_BRIDGE_MS bridges neighbouring cuts without changing the exported ranges", () => {
  const pair = [cut(1_000, 2_000), cut(2_000 + CUT_SKIP_BRIDGE_MS - 1, 3_000)];
  // Playback skip treats the 19ms sliver as one run so a single seek clears both...
  assert.deepEqual(mergeEnabledCutSpans(pair, { bridgeMs: CUT_SKIP_BRIDGE_MS }), [
    [1_000, 3_000],
  ]);
  // ...but the exporter still keeps that sliver, so the readout stays honest.
  assert.deepEqual(mergeEnabledCutSpans(pair), [
    [1_000, 2_000],
    [2_019, 3_000],
  ]);
  assert.equal(totalEnabledCutMs(pair), 1_000 + 981);
});

test("netNewCutMs ignores cut time an earlier detection pass already covered", () => {
  const existing = [cut(1_000, 5_000)];

  // A bad take entirely inside the existing silence adds nothing.
  assert.equal(netNewCutMs(existing, [cut(2_000, 3_000, "repeated_take")], 10_000), 0);
  // An overhanging span contributes only its new tail.
  assert.equal(netNewCutMs(existing, [cut(4_000, 7_000)], 10_000), 2_000);
  // Re-running a detector on unchanged media never inflates the reported savings.
  assert.equal(netNewCutMs(existing, existing, 10_000), 0);
  assert.equal(netNewCutMs([], [cut(0, 2_000)], 10_000), 2_000);
});

test("tidyCutSpans folds overlapping runs and keeps the strongest provenance", () => {
  const report = tidyCutSpans([
    cut(4_000, 5_500, "silence"),
    cut(3_000, 4_200, "repeated_take"),
    // Touching the merged [3000, 5500] run, so it folds in too and wins on provenance.
    cut(5_500, 6_000, "manual"),
    // Disjoint: untouched.
    cut(7_000, 8_000, "silence"),
  ]);

  assert.equal(report.collapsed, 2);
  assert.deepEqual(report.spans, [
    cut(3_000, 6_000, "manual"),
    cut(7_000, 8_000, "silence"),
  ]);
  assert.equal(hasOverlappingCutSpans(report.spans), false);
  // Tidying changes what the list shows, never what the export removes.
  assert.equal(
    totalEnabledCutMs(report.spans, 10_000),
    totalEnabledCutMs(
      [cut(4_000, 5_500), cut(3_000, 4_200, "repeated_take"), cut(5_500, 6_000, "manual"), cut(7_000, 8_000)],
      10_000
    )
  );
});

test("tidyCutSpans leaves disabled and degenerate spans intact and is idempotent", () => {
  const input = [
    cut(1_000, 2_000, "silence", false),
    cut(2_500, 2_500, "manual"),
    cut(3_000, 5_000, "repeated_take"),
    cut(4_000, 6_000, "silence"),
  ];
  assert.equal(hasOverlappingCutSpans(input), true);

  const report = tidyCutSpans(input);
  assert.equal(report.collapsed, 1);
  assert.equal(report.spans.length, 3);
  assert.deepEqual(report.spans, [
    cut(1_000, 2_000, "silence", false),
    cut(2_500, 2_500, "manual"),
    cut(3_000, 6_000, "repeated_take"),
  ]);

  const again = tidyCutSpans(report.spans);
  assert.equal(again.collapsed, 0);
  assert.deepEqual(again.spans, report.spans);
  assert.equal(hasOverlappingCutSpans([]), false);
  assert.equal(tidyCutSpans([]).collapsed, 0);
  // Input is never mutated in place.
  assert.deepEqual(input[2], cut(3_000, 5_000, "repeated_take"));
});

test("replaceCutSpan re-resolves the selection after the list re-sorts", () => {
  const cuts = [cut(1_000, 2_000), cut(5_000, 6_000)];

  // Re-timing the second cut earlier moves it to index 0; the caller must follow it there
  // instead of keeping index 1, which would now point at the other span.
  const moved = replaceCutSpan(cuts, 1, cut(5_000, 5_400));
  assert.deepEqual(
    moved.spans.map((c) => c.start_ms),
    [1_000, 5_000]
  );
  assert.equal(moved.selectedIndex, 1);

  const jumped = replaceCutSpan(cuts, 0, cut(9_000, 9_500));
  assert.equal(jumped.selectedIndex, 1);
  assert.deepEqual(
    jumped.spans.map((c) => c.start_ms),
    [5_000, 9_000]
  );

  // An out-of-range index clears the selection rather than pointing somewhere arbitrary.
  assert.deepEqual(replaceCutSpan(cuts, 7, cut(0, 100)), {
    spans: cuts,
    selectedIndex: null,
  });
});

test("computeVideoContentRect maps 16:9, 9:16 vertical, 4:3, and 21:9 accurately", () => {
  // Exact 16:9 fit fills container
  const same = computeVideoContentRect(1600, 900, 3840, 2160);
  assert.deepEqual(same, { x: 0, y: 0, w: 1600, h: 900 });

  // 9:16 vertical TikTok/Reels inside 16:9 viewport -> pillarboxed horizontally
  const vertical = computeVideoContentRect(1600, 900, 1080, 1920);
  assert.equal(vertical.y, 0);
  assert.equal(vertical.h, 900);
  assert.ok(Math.abs(vertical.w - 506.25) < 1e-3);
  assert.ok(Math.abs(vertical.x - (1600 - 506.25) / 2) < 1e-3);

  // 21:9 ultrawide inside 16:9 viewport -> letterboxed vertically
  const ultra = computeVideoContentRect(1600, 900, 2560, 1080);
  assert.equal(ultra.x, 0);
  assert.equal(ultra.w, 1600);
  assert.ok(Math.abs(ultra.h - 675) < 1e-3);
  assert.ok(Math.abs(ultra.y - 112.5) < 1e-3);

  // Invalid video dimensions fall back safely to full container
  const fallback = computeVideoContentRect(800, 450, 0, 0);
  assert.deepEqual(fallback, { x: 0, y: 0, w: 800, h: 450 });
});

test("remapTranscriptForCuts mirrors Rust Smart Auto-Cut timestamp compaction", () => {
  const transcript = {
    locale: "vi-VN",
    asr_model_version: "whisper-base-q5_1",
    llm_model_version: null,
    segments: [
      {
        id: "seg-1",
        start_ms: 0,
        end_ms: 2000,
        raw_asr: "xin chao",
        llm_draft: null,
        text: "Xin chào",
        speaker: "Host",
        words: [
          { word: "Xin", start_ms: 0, end_ms: 800, confidence: 0.98 },
          { word: "chào", start_ms: 900, end_ms: 2000, confidence: 0.96 },
        ],
      },
      {
        id: "seg-2",
        start_ms: 2000,
        end_ms: 4000,
        raw_asr: "bad take",
        llm_draft: null,
        text: "Bad take",
        speaker: null,
        words: [],
      },
      {
        id: "seg-3",
        start_ms: 4500,
        end_ms: 7000,
        raw_asr: "good take",
        llm_draft: null,
        text: "Good take",
        speaker: null,
        words: [
          { word: "Good", start_ms: 4600, end_ms: 4900, confidence: 0.9 },
          { word: "take", start_ms: 5200, end_ms: 6800, confidence: 0.95 },
        ],
      },
    ],
  };

  const cuts = [
    { start_ms: 2000, end_ms: 3700, reason: "repeated_take" as const, enabled: true },
    { start_ms: 4500, end_ms: 5000, reason: "silence" as const, enabled: true },
    { start_ms: 0, end_ms: 1000, reason: "manual" as const, enabled: false },
  ];

  const remapped = remapTranscriptForCuts(transcript, cuts);
  assert.equal(remapped.segments.length, 2);
  assert.equal(remapped.segments[0].id, "seg-1");
  assert.equal(remapped.segments[0].start_ms, 0);
  assert.equal(remapped.segments[0].end_ms, 2000);

  assert.equal(remapped.segments[1].id, "seg-3");
  assert.equal(remapped.segments[1].start_ms, 2800);
  assert.equal(remapped.segments[1].end_ms, 4800);
  // Like the Rust exporter, a word completely covered by a cut is dropped, not shifted:
  // "Good" (4600–4900) sits 100% inside the 4500–5000 cut, so only "take" survives.
  assert.equal(remapped.segments[1].words.length, 1);
  assert.equal(remapped.segments[1].words[0].word, "take");
  assert.equal(remapped.segments[1].words[0].start_ms, 3000);
  assert.equal(remapped.segments[1].words[0].end_ms, 4600);
});

test("remapTranscriptForCuts keeps sub-threshold words clamped inside the remapped segment", () => {
  const transcript = {
    locale: "en-US",
    asr_model_version: "whisper-base-q5_1",
    llm_model_version: null,
    segments: [
      {
        id: "seg-1",
        start_ms: 0,
        end_ms: 6000,
        raw_asr: "hello world again",
        llm_draft: null,
        text: "hello world again",
        speaker: null,
        words: [
          // 60% inside the cut (300/500 ms) — below the 80% drop threshold, survives.
          { word: "hello", start_ms: 1800, end_ms: 2300, confidence: 0.9 },
          // Exactly 80% inside (400/500 ms) — at the threshold the Rust exporter drops.
          { word: "world", start_ms: 1900, end_ms: 2400, confidence: 0.9 },
          // Zero-length word inside the cut — dropped like Rust drops it.
          { word: "blink", start_ms: 2600, end_ms: 2600, confidence: 0.5 },
          // Fully surviving word — remapped untouched.
          { word: "again", start_ms: 5200, end_ms: 5900, confidence: 0.95 },
        ],
      },
    ],
  };
  const cuts = [
    { start_ms: 2000, end_ms: 3000, reason: "silence" as const, enabled: true },
  ];

  const remapped = remapTranscriptForCuts(transcript, cuts);
  assert.equal(remapped.segments.length, 1);
  assert.equal(remapped.segments[0].start_ms, 0);
  assert.equal(remapped.segments[0].end_ms, 5000);
  assert.deepEqual(
    remapped.segments[0].words.map((w) => w.word),
    ["hello", "again"]
  );
  // "hello" straddles the cut: shifted by the 1000 ms removed before its end.
  assert.equal(remapped.segments[0].words[0].start_ms, 1800);
  assert.equal(remapped.segments[0].words[0].end_ms, 2000);
  assert.equal(remapped.segments[0].words[1].start_ms, 4200);
  assert.equal(remapped.segments[0].words[1].end_ms, 4900);
  for (const w of remapped.segments[0].words) {
    assert.ok(w.end_ms > w.start_ms);
    assert.ok(w.start_ms >= remapped.segments[0].start_ms);
    assert.ok(w.end_ms <= remapped.segments[0].end_ms);
  }
});

test("remapTranscriptForCuts drops words whose surviving sliver cannot fit the segment window", () => {
  // Mirrors Rust `remap_transcript_for_cuts`: the straddler word stays under the 80%
  // coverage drop threshold (106/134 ms = 79.1%) but extends past the segment end, so the
  // segment's compressed window [3159, 3255] ends exactly where the word's remapped start
  // clamps to. Both sides must drop it instead of emitting a zero-length [3255, 3255] timing.
  const transcript = {
    locale: "en-US",
    asr_model_version: "whisper-base-q5_1",
    llm_model_version: null,
    segments: [
      {
        id: "seg-1",
        start_ms: 3159,
        end_ms: 3327,
        raw_asr: "seg text",
        llm_draft: null,
        text: "seg text",
        speaker: null,
        words: [
          { word: "kept", start_ms: 3162, end_ms: 3184, confidence: 0.9 },
          { word: "straddler", start_ms: 3260, end_ms: 3394, confidence: 0.9 },
        ],
      },
    ],
  };
  const cuts = [
    { start_ms: 3255, end_ms: 3366, reason: "manual" as const, enabled: true },
  ];

  const remapped = remapTranscriptForCuts(transcript, cuts);
  assert.equal(remapped.segments.length, 1);
  const seg = remapped.segments[0];
  assert.equal(seg.start_ms, 3159);
  assert.equal(seg.end_ms, 3255);
  assert.deepEqual(
    seg.words.map((w) => w.word),
    ["kept"]
  );
  for (const w of seg.words) {
    assert.ok(w.end_ms > w.start_ms);
    assert.ok(w.start_ms >= seg.start_ms);
    assert.ok(w.end_ms <= seg.end_ms);
  }
});

test("computeThreeWayDiff extracts Vietnamese/English glossary candidates", () => {
  const { tokens, candidates } = computeThreeWayDiff(
    "ờ, hôm nay mình dùng cơ sơ trên mác búc",
    "Hôm nay mình dùng Cursor trên MacBook.",
    "Hôm nay mình dùng Cursor trên MacBook Air."
  );
  assert.ok(tokens.some((t) => t.origin === "deleted_asr" && t.is_filler));
  assert.ok(tokens.some((t) => t.origin === "inserted_llm" && t.text === "Cursor"));
  assert.ok(tokens.some((t) => t.origin === "inserted_user" && t.text === "Air."));
  assert.ok(
    candidates.some(
      (c) => c.spoken_variant === "cơ sơ" && c.preferred_term === "Cursor"
    )
  );
});

test("computeThreeWayDiff keeps standalone punctuation out of glossary candidates", () => {
  // Punctuation-restoring ASR emits standalone ` . ` / ` - ` pause tokens as
  // whitespace-delimited words. They normalize to the empty string, so they
  // never pair with a final-text word and always land in a change hunk — but
  // they are not something the user *said*, so they must never pollute the
  // spoken variant with leading/trailing spaces. A polluted candidate (" big"
  // instead of "big") would be saved untrimmed by the web-side pill click
  // while the Tauri store trims, desyncing the pill's saved state, and the
  // toast/pill labels would carry invisible padding.
  const { tokens, candidates } = computeThreeWayDiff(
    "hello . big world",
    null,
    "hello . great brave world"
  );
  // The diff display still shows every token — only the candidate strings are
  // cleaned, so the punctuation deletions/insertions remain visible.
  assert.ok(tokens.some((t) => t.origin === "deleted_asr" && t.text === "."));
  assert.ok(tokens.some((t) => t.origin === "deleted_asr" && t.text === "big"));
  assert.equal(candidates.length, 1);
  assert.equal(candidates[0].spoken_variant, "big");
  assert.equal(candidates[0].preferred_term, "great brave");
  for (const cand of candidates) {
    assert.equal(cand.spoken_variant, cand.spoken_variant.trim());
    assert.equal(cand.preferred_term, cand.preferred_term.trim());
    assert.ok(cand.spoken_variant.length > 0);
    assert.ok(cand.preferred_term.length > 0);
  }

  // A hunk whose deleted and inserted sides are punctuation-only carries no
  // spoken content at all: before the empty-span entries were dropped it
  // produced the garbage candidate { spoken_variant: " ", preferred_term:
  // " great" } (a whitespace-only spoken variant joined through an empty
  // string), which the no-op gate could not catch.
  const punctOnly = computeThreeWayDiff(
    "hello . ! world",
    null,
    "hello . great world"
  );
  assert.deepEqual(punctOnly.candidates, []);
  assert.ok(
    punctOnly.tokens.some(
      (t) => t.origin === "deleted_asr" && (t.text === "." || t.text === "!")
    )
  );
});

test("computeThreeWayDiff never attributes a punctuation insertion to the LLM draft", () => {
  // A standalone punctuation token in the LLM draft normalizes to the empty
  // string; if that empty string rode along in the LLM word set, every
  // punctuation-only insertion in the user's edit would be mislabelled
  // `inserted_llm` (a different diff color) even though punctuation carries
  // no LLM authorship. Real words must still attribute correctly.
  const result = computeThreeWayDiff(
    "hello world",
    "hello . brave world",
    "hello . brave world"
  );
  const punct = result.tokens.find(
    (t) => t.text === "." && t.origin !== "unchanged"
  );
  assert.ok(punct !== undefined);
  assert.equal(punct.origin, "inserted_user");
  assert.ok(
    result.tokens.some(
      (t) => t.text === "brave" && t.origin === "inserted_llm"
    )
  );
});

test("interpolateTrackAt applies spatial and temporal zero-leak padding", () => {
  const track = {
    track_id: 1,
    kind: "license_plate" as const,
    enabled: true,
    whitelisted: false,
    keyframes: [
      { frame_index: 10, bbox: { x: 0.2, y: 0.4, w: 0.2, h: 0.1 }, confidence: 0.9 },
      { frame_index: 20, bbox: { x: 0.4, y: 0.4, w: 0.2, h: 0.1 }, confidence: 0.8 },
    ],
  };
  const cfg = {
    detect_plates: true,
    detect_faces: true,
    detect_screen_pii: false,
    detect_qr: true,
    blur_style: "gaussian" as const,
    spatial_padding_ratio: 0.1,
    temporal_padding_frames: 3,
  };

  assert.equal(interpolateTrackAt(track, 6, cfg), null);
  const lead = interpolateTrackAt(track, 7, cfg);
  assert.ok(lead !== null);
  assert.ok(Math.abs(lead.raw.x - 0.2) < 1e-5);
  assert.ok(Math.abs(lead.padded.w - 0.22) < 1e-5);

  const mid = interpolateTrackAt(track, 15, cfg);
  assert.ok(mid !== null);
  assert.ok(Math.abs(mid.raw.x - 0.3) < 1e-5);
  assert.ok(Math.abs(mid.confidence - 0.85) < 1e-5);

  assert.ok(interpolateTrackAt(track, 23, cfg) !== null);
  assert.equal(interpolateTrackAt(track, 24, cfg), null);
});

test("expandBox never shrinks or corrupts a privacy box on hostile shield config", () => {
  const box = { x: 0.2, y: 0.4, w: 0.2, h: 0.1 };
  const honest = expandBox(box, 0.1);
  assert.ok(honest.w > box.w && honest.h > box.h);

  // A corrupted saved workspace can carry a negative or non-finite
  // spatial_padding_ratio past the SQLite row into interpolateTrackAt: parity
  // with Rust `NormalizedBox::expand` says padding never shrinks the box, so a
  // hostile ratio must behave exactly like ratio 0 — never below the raw box.
  for (const hostile of [-0.5, -1e9, Number.NaN, Number.POSITIVE_INFINITY]) {
    const grown = expandBox(box, hostile);
    const zero = expandBox(box, 0);
    assert.deepEqual(grown, zero, `ratio ${hostile} must equal ratio 0`);
    assert.ok(Math.abs(grown.w - box.w) < 1e-9);
    assert.ok(Math.abs(grown.h - box.h) < 1e-9);
    for (const v of [grown.x, grown.y, grown.w, grown.h]) {
      assert.ok(Number.isFinite(v));
    }
  }

  // Corrupt keyframe geometry (non-finite fields) must not leak NaN into the
  // Stage canvas: every output field stays finite and non-negative.
  const corrupt = expandBox(
    { x: Number.NaN, y: Number.POSITIVE_INFINITY, w: -0.3, h: Number.NaN },
    0.1
  );
  for (const v of [corrupt.x, corrupt.y, corrupt.w, corrupt.h]) {
    assert.ok(Number.isFinite(v) && v >= 0);
  }
  assert.equal(corrupt.w, 0);
  assert.equal(corrupt.h, 0);
});

test("interpolateTrackAt with a hostile padding ratio still never shrinks the box", () => {
  const track = {
    track_id: 1,
    kind: "face" as const,
    enabled: true,
    whitelisted: false,
    keyframes: [
      { frame_index: 0, bbox: { x: 0.3, y: 0.3, w: 0.2, h: 0.2 }, confidence: 0.9 },
    ],
  };
  const base = {
    detect_plates: true,
    detect_faces: true,
    detect_screen_pii: false,
    detect_qr: true,
    blur_style: "gaussian" as const,
    spatial_padding_ratio: 0,
    temporal_padding_frames: 0,
  };
  const honest = interpolateTrackAt(track, 0, base);
  const hostile = interpolateTrackAt(track, 0, {
    ...base,
    spatial_padding_ratio: -0.25,
  });
  assert.ok(honest !== null && hostile !== null);
  assert.deepEqual(hostile.padded, honest.padded);
  assert.ok(Math.abs(hostile.padded.w - 0.2) < 1e-9);
});

test("detectSpokenPii and prepareExportTranscript handle PII and SRT rendering", () => {
  assert.equal(detectSpokenPii("nhắn qua số 0901 234 567 nha"), "Phone #");
  assert.equal(detectSpokenPii("gọi +84 90 123 4567 nhé"), "Phone #");
  assert.equal(detectSpokenPii("gửi mail alice@tinycut.dev"), "Email");
  assert.equal(detectSpokenPii("key sk-1234567890"), "API Key");
  assert.equal(detectSpokenPii("token ghp_secret123456"), "API Key");
  assert.equal(detectSpokenPii("Xin chào Sài Gòn"), null);
  // Scattered non-PII numbers in normal speech must not false-positive
  assert.equal(
    detectSpokenPii("Năm 2026 mình test 100 clip ở 60fps với giá 50000 đồng"),
    null
  );

  const tr = prepareExportTranscript(
    {
      locale: "vi-VN",
      asr_model_version: "whisper-base-q5_1",
      llm_model_version: null,
      segments: [
        {
          id: "1",
          start_ms: 1000,
          end_ms: 3500,
          raw_asr: "ờ, xin chào mọi người",
          llm_draft: null,
          text: "ờ, xin chào mọi người",
          speaker: "Host",
          words: [],
        },
      ],
    },
    true,
    true,
    42
  );
  const srt = renderExportLocal(
    tr,
    { id: "m1", path: "/tmp/a.mp4", duration_ms: 5000, width: 1920, height: 1080, fps: 30 },
    "srt"
  );
  assert.ok(srt.includes("00:00:01,000 --> 00:00:03,500"));
  assert.ok(srt.includes("[Host] Xin chào mọi người"));
});

test("prepareExportTranscript never double-labels speakers in native-speaker formats", () => {
  const transcript = {
    locale: "en-US",
    asr_model_version: "whisper-base-q5_1",
    llm_model_version: null,
    segments: [
      {
        id: "1",
        start_ms: 1000,
        end_ms: 3500,
        raw_asr: "hello world",
        llm_draft: null,
        text: "hello world",
        speaker: "Host",
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/a.mp4",
    duration_ms: 5000,
    width: 1920,
    height: 1080,
    fps: 30,
  };

  // The native-speaker set: these renderers print seg.speaker themselves.
  for (const fmt of ["ass", "txt", "markdown", "vtt", "csv", "json"]) {
    assert.ok(formatHasNativeSpeaker(fmt), `${fmt} should carry a native speaker`);
  }
  for (const fmt of ["srt", "edl", "fcpxml", "premiere_xml"]) {
    assert.ok(!formatHasNativeSpeaker(fmt), `${fmt} has no speaker field`);
  }

  // Native-speaker formats: no `[Speaker] ` baked into the text, and exactly
  // one native label per rendered line (no `[Host] Host:` doubling).
  for (const fmt of ["txt", "markdown", "vtt", "csv", "json", "ass"]) {
    const tr = prepareExportTranscript(transcript, false, true, 0, fmt);
    assert.equal(tr.segments[0].text, "hello world", `${fmt} text stays clean`);
    assert.equal(tr.segments[0].speaker, "Host", `${fmt} keeps the speaker field`);
    const out = renderExportLocal(tr, media, fmt);
    assert.ok(!out.includes("[Host]"), `${fmt} must not carry the baked prefix`);
    assert.ok(out.includes("Host"), `${fmt} still labels the speaker natively`);
    if (fmt === "txt" || fmt === "markdown") {
      assert.ok(!out.includes("Host: [Host]") && !out.includes("Host:** [Host"), `${fmt} not doubled`);
    }
    if (fmt === "vtt") {
      assert.ok(out.includes("<v Host>hello world"), "vtt voice span intact");
    }
  }

  // Non-native formats keep the baked `[Speaker] ` prefix (SRT default and
  // the new explicit argument agree).
  const bakedDefault = prepareExportTranscript(transcript, false, true, 0);
  const bakedSrt = prepareExportTranscript(transcript, false, true, 0, "srt");
  const bakedEdl = prepareExportTranscript(transcript, false, true, 0, "edl");
  assert.equal(bakedDefault.segments[0].text, "[Host] hello world");
  assert.equal(bakedSrt.segments[0].text, "[Host] hello world");
  assert.equal(bakedEdl.segments[0].text, "[Host] hello world");

  // Toggle off: no prefix anywhere, native formats still render the speaker.
  const off = prepareExportTranscript(transcript, false, false, 0, "srt");
  assert.equal(off.segments[0].text, "hello world");
});

test("resolveSpokenPii supports dismissing false positives and adding missed PII labels", () => {
  const piiText = "Call me at 0901 234 567";
  const cleanText = "Meet me at 742 Evergreen Terrace";

  // Machine detection without override
  assert.deepEqual(resolveSpokenPii("seg-1", piiText, {}), {
    kind: "Phone #",
    machineKind: "Phone #",
    source: "machine",
  });

  // Dismiss false positive via explicit null override
  assert.deepEqual(resolveSpokenPii("seg-1", piiText, { "seg-1": null }), {
    kind: null,
    machineKind: "Phone #",
    source: "manual_dismissed",
  });

  // Flag missed spoken PII manually
  assert.deepEqual(
    resolveSpokenPii("seg-2", cleanText, { "seg-2": "Address / Name" }),
    {
      kind: "Address / Name",
      machineKind: null,
      source: "manual_added",
    }
  );
});

test("toggleSpokenPiiMarker arms and disarms the censorship marker per segment", () => {
  // Arming an un-beeped segment adds its id and reports `added: true`.
  const armed = toggleSpokenPiiMarker(["seg-a", "seg-b"], "seg-c");
  assert.equal(armed.added, true);
  assert.deepEqual([...armed.beepedIds].sort(), ["seg-a", "seg-b", "seg-c"]);

  // Disarming removes the id and reports `added: false`.
  const cleared = toggleSpokenPiiMarker(armed.beepedIds, "seg-a");
  assert.equal(cleared.added, false);
  assert.deepEqual([...cleared.beepedIds].sort(), ["seg-b", "seg-c"]);

  // Empty state arms cleanly, and toggling never duplicates ids.
  const fresh = toggleSpokenPiiMarker([], "seg-x");
  assert.deepEqual(fresh, { beepedIds: ["seg-x"], added: true });
  const again = toggleSpokenPiiMarker(["seg-x", "seg-x"], "seg-x");
  assert.equal(again.added, false);
  assert.deepEqual(again.beepedIds, []);

  // The input array is never mutated.
  const input = ["seg-a"];
  toggleSpokenPiiMarker(input, "seg-b");
  assert.deepEqual(input, ["seg-a"]);
});

test("collectUnarmedSpokenPii lists only the sensitive lines still playing real audio", () => {
  const seg = (id: string, text: string): TranscriptSegment => ({
    id,
    start_ms: 0,
    end_ms: 1000,
    raw_asr: text,
    llm_draft: null,
    text,
    speaker: null,
    words: [],
  });
  const segments = [
    seg("a", "Call me at 0901 234 567"),
    seg("b", "gửi mail alice@tinycut.dev"),
    seg("c", "Meet me at 742 Evergreen Terrace"),
    seg("d", "and the price is 12 dong"),
  ];

  // Nothing armed yet: only machine-detected lines are pending, in transcript order.
  assert.deepEqual(collectUnarmedSpokenPii(segments, {}, []), ["a", "b"]);

  // Already-armed lines drop out, so the pending count shrinks as the user works.
  assert.deepEqual(collectUnarmedSpokenPii(segments, {}, ["a"]), ["b"]);
  assert.deepEqual(collectUnarmedSpokenPii(segments, {}, ["a", "b"]), []);
  assert.deepEqual(collectUnarmedSpokenPii(segments, {}, ["a", "a"]), ["b"]);

  // Dismissing a false positive removes the line; a manual flag adds a missed one.
  assert.deepEqual(collectUnarmedSpokenPii(segments, { a: null }, []), ["b"]);
  assert.deepEqual(
    collectUnarmedSpokenPii(segments, { c: "Address / Name" }, []),
    ["a", "b", "c"]
  );

  // Detector settings are honoured: an off detector hides its line, but a manual
  // flag on that same line still counts.
  assert.deepEqual(
    collectUnarmedSpokenPii(segments, {}, [], { email: false }),
    ["a"]
  );
  assert.deepEqual(
    collectUnarmedSpokenPii(segments, { b: "Email" }, [], { email: false }),
    ["a", "b"]
  );

  // The armed input list is never mutated.
  const armed = ["a"];
  collectUnarmedSpokenPii(segments, {}, armed);
  assert.deepEqual(armed, ["a"]);

  // An empty transcript is a no-op.
  assert.deepEqual(collectUnarmedSpokenPii([], {}, []), []);
});

test("collectArmedSpokenPii mirrors Beep-all for the one-click Disarm-all reversal", () => {
  const seg = (id: string, text: string): TranscriptSegment => ({
    id,
    start_ms: 0,
    end_ms: 1000,
    raw_asr: text,
    llm_draft: null,
    text,
    speaker: null,
    words: [],
  });
  const segments = [
    seg("a", "Call me at 0901 234 567"),
    seg("b", "gửi mail alice@tinycut.dev"),
    seg("c", "Meet me at 742 Evergreen Terrace"),
    seg("d", "and the price is 12 dong"),
  ];

  // Nothing armed: Disarm-all is a no-op.
  assert.deepEqual(collectArmedSpokenPii(segments, {}, []), []);

  // Only lines that are BOTH armed and still speak PII are listed, in transcript
  // order — a manual beep on a clean line (d) survives a Beep-all reversal.
  assert.deepEqual(collectArmedSpokenPii(segments, {}, ["a", "d"]), ["a"]);
  assert.deepEqual(collectArmedSpokenPii(segments, {}, ["a", "b", "d"]), [
    "a",
    "b",
  ]);
  assert.deepEqual(collectArmedSpokenPii(segments, {}, ["b", "a"]), ["a", "b"]);

  // Duplicate armed ids collapse to one entry.
  assert.deepEqual(collectArmedSpokenPii(segments, {}, ["a", "a"]), ["a"]);

  // Dismissing a false positive keeps the line out of the disarm list even
  // though it is still armed; a manual flag pulls an armed line back in.
  assert.deepEqual(collectArmedSpokenPii(segments, { a: null }, ["a"]), []);
  assert.deepEqual(
    collectArmedSpokenPii(segments, { c: "Address / Name" }, ["a", "c"]),
    ["a", "c"]
  );

  // Detector settings are honoured: an off detector hides its line from the
  // disarm list, but a manual flag on that same line still counts.
  assert.deepEqual(
    collectArmedSpokenPii(segments, {}, ["a", "b"], { email: false }),
    ["a"]
  );
  assert.deepEqual(
    collectArmedSpokenPii(segments, { b: "Email" }, ["b"], { email: false }),
    ["b"]
  );

  // The armed input list is never mutated.
  const armedInput = ["a", "b"];
  collectArmedSpokenPii(segments, {}, armedInput);
  assert.deepEqual(armedInput, ["a", "b"]);

  // An empty transcript is a no-op.
  assert.deepEqual(collectArmedSpokenPii([], {}, ["a"]), []);
});

test("findAdjacentSpokenPiiSegment jumps between lines that still speak PII", () => {
  const seg = (
    id: string,
    start: number,
    end: number,
    text: string
  ): TranscriptSegment => ({
    id,
    start_ms: start,
    end_ms: end,
    raw_asr: text,
    llm_draft: null,
    text,
    speaker: null,
    words: [],
  });
  const segments = [
    seg("a", 0, 2_000, "Call me at 0901 234 567"), // Phone #
    seg("b", 2_000, 4_000, "and the price is 12 dong"), // clean
    seg("c", 4_000, 6_000, "gửi mail alice@tinycut.dev"), // Email
    seg("d", 6_000, 8_000, "see you tomorrow"), // clean
    seg("e", 8_000, 10_000, "4111 1111 1111 1111"), // Card #
  ];

  // A cue that has already started — even at t=0 — is the "current" line, so
  // forward skips it and lands on the next flagged line after it.
  assert.equal(findAdjacentSpokenPiiSegment(segments, {}, 0, 1)?.id, "c");
  assert.equal(findAdjacentSpokenPiiSegment(segments, {}, 1_000, 1)?.id, "c");
  assert.equal(findAdjacentSpokenPiiSegment(segments, {}, 3_000, 1)?.id, "c");
  assert.equal(findAdjacentSpokenPiiSegment(segments, {}, 6_500, 1)?.id, "e");
  // From before the first flag (a later-starting transcript) forward lands on it.
  const lateFirstFlag = [
    seg("z", 0, 1_000, "see you tomorrow"),
    seg("a", 1_000, 3_000, "Call me at 0901 234 567"),
  ];
  assert.equal(findAdjacentSpokenPiiSegment(lateFirstFlag, {}, 0, 1)?.id, "a");
  // Forward stops (never wraps) once the last flag is behind the playhead.
  assert.equal(findAdjacentSpokenPiiSegment(segments, {}, 9_000, 1), null);

  // Backward finds the nearest earlier flag, excluding the cue being played
  // (one that is still sounding when the key is pressed).
  assert.equal(findAdjacentSpokenPiiSegment(segments, {}, 5_000, -1)?.id, "a");
  assert.equal(findAdjacentSpokenPiiSegment(segments, {}, 7_000, -1)?.id, "c");
  assert.equal(findAdjacentSpokenPiiSegment(segments, {}, 10_000, -1)?.id, "e");
  // A cue ending exactly at the playhead counts as "before" it.
  assert.equal(findAdjacentSpokenPiiSegment(segments, {}, 2_000, -1)?.id, "a");
  // Backward stops at the top instead of wrapping to the end.
  assert.equal(findAdjacentSpokenPiiSegment(segments, {}, 0, -1), null);

  // Dismissed false positives are never jumped to, armed or not.
  assert.equal(
    findAdjacentSpokenPiiSegment(segments, { a: null, e: null }, 0, 1)?.id,
    "c"
  );
  // Manually flagged lines become jump targets too.
  assert.equal(
    findAdjacentSpokenPiiSegment(segments, { d: "Address / Name" }, 5_500, 1)?.id,
    "d"
  );
  // Detector settings are honoured: an off detector hides its line, so forward
  // from the gap skips the (now-invisible) email and lands on the card.
  assert.equal(
    findAdjacentSpokenPiiSegment(segments, {}, 2_500, 1, { email: false })?.id,
    "e"
  );
  // With the email detector on, the same playhead lands on the email line.
  assert.equal(
    findAdjacentSpokenPiiSegment(segments, {}, 2_500, 1)?.id,
    "c"
  );

  // An empty transcript is a no-op.
  assert.equal(findAdjacentSpokenPiiSegment([], {}, 0, 1), null);
  assert.equal(findAdjacentSpokenPiiSegment([], {}, 0, -1), null);
});

test("findAdjacentSpokenPiiSegment forward lands on the temporally nearest line after a reorder", () => {
  const seg = (
    id: string,
    start: number,
    end: number,
    text: string
  ): TranscriptSegment => ({
    id,
    start_ms: start,
    end_ms: end,
    raw_asr: text,
    llm_draft: null,
    text,
    speaker: null,
    words: [],
  });
  // The same sorted fixture the neighbour test above uses.
  const sorted: TranscriptSegment[] = [
    seg("a", 0, 2_000, "Call me at 0901 234 567"), // Phone #
    seg("b", 2_000, 4_000, "and the price is 12 dong"), // clean
    seg("c", 4_000, 6_000, "gửi mail alice@tinycut.dev"), // Email
    seg("d", 6_000, 8_000, "see you tomorrow"), // clean
    seg("e", 8_000, 10_000, "4111 1111 1111 1111"), // Card #
  ];

  // Reorder with the real Alt+↑ primitive: the card line walks to the top of
  // the list. `moveTranscriptSegment` keeps each line's own timings, so list
  // order and time order are now independent — the module's own contract says
  // anything reasoning about temporal neighbours must select by timing, not
  // by array adjacency.
  let reordered: Transcript = {
    locale: "en-US",
    asr_model_version: "whisper-base-q5_1",
    llm_model_version: null,
    segments: sorted,
  };
  for (let i = 0; i < 4; i += 1) {
    const moved = moveTranscriptSegment(reordered, "e", -1);
    assert.ok(moved);
    reordered = moved.transcript;
  }
  assert.deepEqual(
    reordered.segments.map((s) => s.id),
    ["e", "a", "b", "c", "d"]
  );

  // Forward from the gap between the phone and the email line: the nearest
  // flagged line after the playhead is the email cue (4 s), even though the
  // card cue (8 s) now leads the array. Forward must not leap over the closer
  // line just because a farther one sits earlier in the list.
  assert.equal(
    findAdjacentSpokenPiiSegment(reordered.segments, {}, 3_000, 1)?.id,
    "c"
  );
  // The same playhead backward still lands on the phone line — the backward
  // branch always selected by timing; both directions agree on one fixture.
  assert.equal(
    findAdjacentSpokenPiiSegment(reordered.segments, {}, 3_000, -1)?.id,
    "a"
  );
  // Past the last flag forward stops instead of wrapping, same as before.
  assert.equal(findAdjacentSpokenPiiSegment(reordered.segments, {}, 9_500, 1), null);

  // Two flagged cues sharing a start time: the tie resolves to the line that
  // leads the list, keeping the walk deterministic (mirrors the sorted
  // findAdjacentShieldTrack scan).
  const tied: TranscriptSegment[] = [
    seg("x", 5_000, 6_000, "Call me at 0901 234 567"),
    seg("y", 5_000, 7_000, "4111 1111 1111 1111"),
  ];
  assert.equal(findAdjacentSpokenPiiSegment(tied, {}, 4_000, 1)?.id, "x");
});

test("scrubPiiLocal redacts emails, URLs, API keys, and spaced phone numbers", () => {
  assert.equal(
    scrubPiiLocal("Email alice@tinycut.dev or call 0901 234 567 with token=sk-1234567890abcd"),
    "Email [REDACTED_EMAIL] or call [REDACTED_NUMBER] with token=[REDACTED_KEY]"
  );
  assert.equal(
    scrubPiiLocal("Visit https://internal.example.com/secret"),
    "Visit [REDACTED_URL]"
  );
});

test("scrubPiiLocal redacts digit-by-digit dictated numbers", () => {
  // A read-aloud phone number collapses to one marker, matching the detector that flags it.
  assert.equal(
    scrubPiiLocal("my number is zero nine one two triple four five six seven eight nine"),
    "my number is [REDACTED_NUMBER]"
  );

  // "double"/"triple" repetitions and a spoken "+" dial-in are consumed with the run.
  assert.equal(
    scrubPiiLocal("call plus one four one five five five one two three four now"),
    "call [REDACTED_NUMBER] now"
  );
  assert.equal(
    scrubPiiLocal("card double oh nine one two three four five six seven please"),
    "card [REDACTED_NUMBER] please"
  );

  // A spoken separator does not break the run.
  assert.equal(
    scrubPiiLocal("read zero nine dash one two separator three four five six seven eight"),
    "read [REDACTED_NUMBER]"
  );

  // A dictation next to a written number scrubs both, each as its own span.
  assert.equal(
    scrubPiiLocal("zero zero zero one two three four five six seven or 0912345678"),
    "[REDACTED_NUMBER] or [REDACTED_NUMBER]"
  );

  // Short runs and ordinary sentences survive untouched.
  for (const safe of [
    "I counted one two three items",
    "oh no the double oh is gone",
    "plus minus equals zero",
    "double check the separator",
  ]) {
    assert.equal(scrubPiiLocal(safe), safe, `must not scrub: ${safe}`);
  }
});

test("scrubPiiLocal preserves digit-dense certificate and public-key bodies", () => {
  // 10 of the 64 base64 characters are digits, so a realistic wrapped PEM body routinely
  // carries 9+ digits. `redactArmoredPrivateKeys` deliberately preserves certificates and
  // public keys, so the bare-number rule must not re-destroy that body (mirrors the Rust
  // `scrubs_pem_private_key_blocks_end_to_end` regression).
  const certBody = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA1234567890";
  const cert = scrubPiiLocal(
    `-----BEGIN CERTIFICATE-----\n${certBody}\n-----END CERTIFICATE-----`
  );
  assert.ok(
    !cert.includes("[REDACTED"),
    `a public certificate body must not be scrubbed as a number: ${cert}`
  );
  assert.ok(
    cert.includes(certBody),
    `the certificate base64 body must survive verbatim: ${cert}`
  );
  assert.ok(cert.includes("BEGIN"));

  // A digit-dense public-key body is preserved the same way.
  const pubkey = scrubPiiLocal(
    "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA987654321\n-----END PUBLIC KEY-----"
  );
  assert.ok(
    !pubkey.includes("[REDACTED"),
    `a public key body must not be scrubbed as a number: ${pubkey}`
  );
  assert.ok(pubkey.includes("BEGIN"));

  // Regression guard: a bare run of 9+ digits (phone, card, CCCD) is still a number and must
  // still be scrubbed — the base64 exemption only covers letter-bearing armor bodies.
  assert.equal(
    scrubPiiLocal("call 1234567890123456 now"),
    "call [REDACTED_NUMBER] now"
  );
});

test("scrubPiiLocal redacts spoken email addresses", () => {
  // An address read word by word collapses to one marker, matching the detector that flags it.
  assert.equal(
    scrubPiiLocal("reach me john dot doe at gmail dot com please"),
    "reach me [REDACTED_EMAIL] please"
  );

  // Underscore-joined runs some ASR engines emit are split onto word boundaries first.
  assert.equal(
    scrubPiiLocal("email john_doe_at_gmail_dot_com ok"),
    "email [REDACTED_EMAIL] ok"
  );
  assert.equal(
    scrubPiiLocal("write john_dot_doe_at_gmail_dot_com now"),
    "write [REDACTED_EMAIL] now"
  );

  // A domain ASR writes with literal dots is the written equivalent of the spoken "dot" form
  // and must scrub too, or the address leaks. Multi-label written domains qualify; decimals,
  // versions and unknown dotted TLDs are not addresses.
  assert.equal(
    scrubPiiLocal("reach me john dot doe at gmail.com"),
    "reach me [REDACTED_EMAIL]"
  );
  assert.equal(scrubPiiLocal("john_doe_at_gmail.com"), "[REDACTED_EMAIL]");
  assert.equal(scrubPiiLocal("contact at info.tinycut.dev"), "[REDACTED_EMAIL]");
  for (const safe of [
    "read it at 12.25 pm",
    "i at tinycut.co.zzzz",
    "the version is 1.2",
  ]) {
    assert.equal(scrubPiiLocal(safe), safe, `must not scrub: ${safe}`);
  }

  // Matching is case-insensitive, and a written address next to a spoken one scrubs both.
  assert.equal(
    scrubPiiLocal("John Dot Doe At Gmail Dot Com or me@tinycut.dev"),
    "[REDACTED_EMAIL] or [REDACTED_EMAIL]"
  );

  // A spoken email and a spoken digit dictation in one line each collapse to their own marker.
  assert.equal(
    scrubPiiLocal(
      "write to john dot doe at gmail dot com or call zero nine one two triple four five six seven eight nine"
    ),
    "write to [REDACTED_EMAIL] or call [REDACTED_NUMBER]"
  );

  // Ordinary sentences and unknown TLDs survive untouched (the TLD guard does its job).
  for (const safe of [
    "meet at the office",
    "dropped at five dot five dollars",
    "john dot doe at gmail dot zzzz",
    "my_var_name and other_words stay",
    "the office at corner dot",
  ]) {
    assert.equal(scrubPiiLocal(safe), safe, `must not scrub: ${safe}`);
  }
});

test("scrubPiiLocal collapses PEM private-key blocks end to end", () => {
  // A complete multi-line PEM block collapses to one marker: no base64 line survives.
  assert.equal(
    scrubPiiLocal(
      "here is the key\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAxq\n7v3Rt9Lm0PwQ2Za1\n-----END RSA PRIVATE KEY-----\nafter the key"
    ),
    "here is the key [REDACTED_KEY] after the key"
  );

  // A truncated paste (no END marker) still carries secret material, so the tail is redacted too.
  assert.equal(
    scrubPiiLocal(
      "key start -----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\nG1tYWxlZmljdGlvbnM="
    ),
    "key start [REDACTED_KEY]"
  );

  // A one-line marker with no key body under it is replaced alone, keeping the sentence.
  assert.equal(
    scrubPiiLocal("the file starts with -----BEGIN PRIVATE KEY----- and stays valid"),
    "the file starts with [REDACTED_KEY] and stays valid"
  );

  // Certificates are not secrets and must survive untouched.
  const cert = scrubPiiLocal(
    "-----BEGIN CERTIFICATE-----\nMIIDdzCCAl\n2CFjky6\n-----END CERTIFICATE-----"
  );
  assert.ok(!cert.includes("[REDACTED"));
  assert.ok(cert.includes("CERTIFICATE"));
});

test("scrubPiiLocal redacts JWTs, credential assignments, and credential URLs", () => {
  const jwt =
    "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NSIsIm5hbWUiOiJKb2huIn0.SflKxwRJSMeKKF2QT4fwpM";
  assert.equal(scrubPiiLocal(`bearer ${jwt} expired`), "bearer [REDACTED_TOKEN] expired");

  // `=` glued, `:` spaced, and ` = ` spaced variants all redact the value only.
  assert.equal(
    scrubPiiLocal("password=hunter2 and api_key: abc12345 and pwd = Sup3rS3cret done"),
    "password=[REDACTED_KEY] and api_key=[REDACTED_KEY] and pwd=[REDACTED_KEY] done"
  );

  // The glued-colon single-token pair (`password:hunter2`, `api_key:sk-…`) is the
  // shape a log line or config paste carries; it redacts like every other form.
  assert.equal(
    scrubPiiLocal("config api_key:sk-proj-abcdefghijklmnop and password:hunter2 saved"),
    "config api_key=[REDACTED_KEY] and password=[REDACTED_KEY] saved"
  );
  // Colon splitting never touches URLs (their `scheme:` is not a credential key)
  // or ordinary prose around a non-credential label.
  assert.equal(
    scrubPiiLocal("visit postgres://admin:s3cret@db.internal:5432/analytics at 10:30"),
    "visit [REDACTED_URL] at 10:30"
  );
  assert.equal(
    scrubPiiLocal("note:the meeting starts at noon"),
    "note:the meeting starts at noon"
  );

  // Masked placeholders and prose mentions of a label are left intact.
  assert.equal(scrubPiiLocal("password: ******"), "password: ******");
  assert.equal(
    scrubPiiLocal("ask them for the password to log in"),
    "ask them for the password to log in"
  );

  // Connection strings with userinfo credentials scrub as URLs, not as vague emails.
  assert.equal(
    scrubPiiLocal("connect postgres://admin:s3cret@db.internal:5432/analytics now"),
    "connect [REDACTED_URL] now"
  );
  // Plain URLs and passwordless userinfo keep their existing behaviour.
  assert.equal(scrubPiiLocal("see https://user@site.com/docs"), "see [REDACTED_URL]");
});

test("adjustTrackFrameRange trims and extends RedactionTrack keyframes accurately", () => {
  const track = {
    track_id: 7,
    kind: "face" as const,
    enabled: true,
    whitelisted: false,
    keyframes: [
      { frame_index: 10, bbox: { x: 0.1, y: 0.2, w: 0.2, h: 0.2 }, confidence: 0.9 },
      { frame_index: 30, bbox: { x: 0.3, y: 0.2, w: 0.2, h: 0.2 }, confidence: 0.7 },
    ],
  };

  // Trim both ends inward -> interpolates boundary boxes cleanly
  const trimmed = adjustTrackFrameRange(track, 15, 25);
  assert.equal(trimmed.keyframes[0].frame_index, 15);
  assert.equal(trimmed.keyframes[trimmed.keyframes.length - 1].frame_index, 25);
  assert.ok(Math.abs(trimmed.keyframes[0].bbox.x - 0.15) < 1e-5);
  assert.ok(Math.abs(trimmed.keyframes[1].bbox.x - 0.25) < 1e-5);

  // Extend both ends outward -> preserves interior keyframes and clamps boundary boxes
  const extended = adjustTrackFrameRange(track, 5, 40);
  assert.equal(extended.keyframes.length, 4);
  assert.equal(extended.keyframes[0].frame_index, 5);
  assert.equal(extended.keyframes[3].frame_index, 40);
  assert.ok(Math.abs(extended.keyframes[0].bbox.x - 0.1) < 1e-5);
  assert.ok(Math.abs(extended.keyframes[3].bbox.x - 0.3) < 1e-5);
});

test("dragRedactionTrack shifts whole tracks and clamps to the media bounds", () => {
  const track = {
    track_id: 3,
    kind: "license_plate" as const,
    enabled: true,
    whitelisted: false,
    keyframes: [
      { frame_index: 20, bbox: { x: 0.1, y: 0.2, w: 0.2, h: 0.2 }, confidence: 0.9 },
      { frame_index: 40, bbox: { x: 0.3, y: 0.2, w: 0.2, h: 0.2 }, confidence: 0.8 },
      { frame_index: 60, bbox: { x: 0.5, y: 0.2, w: 0.2, h: 0.2 }, confidence: 0.7 },
    ],
  };

  // A mid-media shift moves every keyframe, preserving interior spacing and boxes.
  const shifted = dragRedactionTrack(track, 15, 300);
  assert.equal(shifted.changed, true);
  assert.equal(shifted.clamped, false);
  assert.equal(shifted.appliedDeltaFrames, 15);
  assert.deepEqual(
    shifted.track.keyframes.map((kf) => kf.frame_index),
    [35, 55, 75]
  );
  assert.deepEqual(shifted.track.keyframes[1].bbox, track.keyframes[1].bbox);
  // The source track is never mutated.
  assert.equal(track.keyframes[0].frame_index, 20);

  // Shifting left of t=0 clamps at the first frame instead of going negative.
  const left = dragRedactionTrack(track, -30, 300);
  assert.equal(left.changed, true);
  assert.equal(left.clamped, true);
  assert.equal(left.appliedDeltaFrames, -20);
  assert.equal(left.track.keyframes[0].frame_index, 0);

  // Shifting past the media end clamps the last keyframe at totalFrames.
  const right = dragRedactionTrack(track, 260, 300);
  assert.equal(right.changed, true);
  assert.equal(right.clamped, true);
  assert.equal(right.appliedDeltaFrames, 240);
  assert.equal(right.track.keyframes[right.track.keyframes.length - 1].frame_index, 300);

  // Already pinned at an edge: no history step is needed.
  const pinned = dragRedactionTrack(left.track, -5, 300);
  assert.equal(pinned.changed, false);
  assert.equal(pinned.clamped, true);
  assert.equal(pinned.appliedDeltaFrames, 0);

  // Zero / NaN deltas and keyframe-less tracks are no-ops.
  assert.equal(dragRedactionTrack(track, 0, 300).changed, false);
  assert.equal(dragRedactionTrack(track, Number.NaN, 300).changed, false);
  assert.equal(
    dragRedactionTrack({ ...track, keyframes: [] }, 10, 300).changed,
    false
  );

  // A track wider than the media pins to t=0 instead of a negative start.
  const tooWide = dragRedactionTrack(track, -100, 10);
  assert.equal(tooWide.changed, true);
  assert.equal(tooWide.clamped, true);
  assert.equal(tooWide.track.keyframes[0].frame_index, 0);
});

test("collectUnblurredShieldTracks and collectBlurredShieldTracks drive the bulk shield blur actions", () => {
  const track = (
    id: number,
    enabled: boolean,
    whitelisted = false
  ): RedactionTrack => ({
    track_id: id,
    kind: "license_plate",
    enabled,
    whitelisted,
    keyframes: [
      { frame_index: 10, bbox: { x: 0.1, y: 0.2, w: 0.2, h: 0.2 }, confidence: 0.9 },
    ],
  });
  const tracks = [
    track(1, true), // actively blurring
    track(2, false), // flagged but unblurred
    track(3, false, true), // whitelisted: keep unblurred, never swept
    track(4, true, true), // whitelisted face left enabled: still not "blurring"
  ];

  // "Blur all" only lists flagged tracks whose blur is off, in track order.
  assert.deepEqual(collectUnblurredShieldTracks(tracks, {}), [2]);

  // A Not-PII dismissal is a deliberate decision: it is never re-blurred en masse.
  assert.deepEqual(
    collectUnblurredShieldTracks(tracks, { 2: "not_pii" }),
    []
  );
  // Restoring the dismissal puts the track back in the pending set.
  assert.deepEqual(
    collectUnblurredShieldTracks(tracks, { 2: "whitelisted" }),
    [2]
  );

  // "Disarm all" mirrors it: exactly the tracks blurring right now.
  assert.deepEqual(collectBlurredShieldTracks(tracks, {}), [1]);
  assert.deepEqual(
    collectBlurredShieldTracks(tracks, { 1: "not_pii" }),
    []
  );

  // The verdict record and the track array are never mutated.
  const verdicts = { 2: "not_pii" as const };
  collectUnblurredShieldTracks(tracks, verdicts);
  collectBlurredShieldTracks(tracks, verdicts);
  assert.deepEqual(verdicts, { 2: "not_pii" });
  assert.equal(tracks[1].enabled, false);

  // An empty track list is a no-op.
  assert.deepEqual(collectUnblurredShieldTracks([], {}), []);
  assert.deepEqual(collectBlurredShieldTracks([], {}), []);
});

test("detectSpokenPii and resolveSpokenPii honor master and per-category disable options", () => {
  assert.equal(detectSpokenPii("nhắn qua số 0901 234 567", { enabled: false }), null);
  assert.equal(detectSpokenPii("nhắn qua số 0901 234 567", { phone: false }), null);
  assert.equal(detectSpokenPii("gửi mail alice@tinycut.dev", { email: false }), null);
  assert.equal(detectSpokenPii("key sk-live98abc765def", { apiKey: false }), null);
  assert.equal(detectSpokenPii("CCCD 012345678912", { idNumber: false }), null);
  // Disabling phone detection does not suppress unrelated email detection
  assert.equal(
    detectSpokenPii("mail alice@tinycut.dev", { phone: false, email: true }),
    "Email"
  );

  // Manual added overrides remain preserved even when automatic detection is disabled
  assert.deepEqual(
    resolveSpokenPii("seg-1", "nhắn qua số 0901 234 567", {}, { enabled: false }),
    { kind: null, machineKind: null, source: "none" }
  );
  assert.deepEqual(
    resolveSpokenPii(
      "seg-2",
      "clean text",
      { "seg-2": "Sensitive" },
      { enabled: false }
    ),
    { kind: "Sensitive", machineKind: null, source: "manual_added" }
  );
});

test("detectSpokenPii flags pasted secret leaks (JWT, PEM, credentials, connection strings)", () => {
  const jwt =
    "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0"
    + ".dGhpc0lzQVNpZ25hdHVyZU9TS0V4YW1wbGU";
  // A compact JWT pasted into a line is an access token → API Key.
  assert.equal(detectSpokenPii(`paste this ${jwt} please`), "API Key");
  // PEM private-key blocks (complete and clipped `BEGIN` pastes) → Sensitive.
  assert.equal(
    detectSpokenPii(
      "-----BEGIN PRIVATE KEY----- MIIBVADANBgkqhkiG9w0BAQEFAAOCAQ8 baselinekeymaterial"
    ),
    "Sensitive"
  );
  assert.equal(
    detectSpokenPii("-----BEGIN RSA PRIVATE KEY-----"),
    "Sensitive"
  );
  // Certificates and public keys are not private-key leaks.
  assert.equal(detectSpokenPii("-----BEGIN CERTIFICATE-----"), null);
  // Plaintext credential assignments, however they are punctuated.
  assert.equal(detectSpokenPii("set password: hunter2 right"), "Sensitive");
  assert.equal(detectSpokenPii("api_key = abc123xyz ok"), "Sensitive");
  assert.equal(detectSpokenPii("password=hunter2"), "Sensitive");
  // The glued-colon single-token pair (`password:hunter2`) is a log-line shape
  // and must label like the `=` form.
  assert.equal(detectSpokenPii("config password:hunter2 saved"), "Sensitive");
  assert.equal(
    detectSpokenPii("reload secret:Sup3rS3cret now"),
    "Sensitive"
  );
  // A time or a non-credential label before a colon is never a leak.
  assert.equal(detectSpokenPii("deploy at 10:30 sharp"), null);
  assert.equal(detectSpokenPii("note:the meeting starts at noon"), null);
  // Connection strings with `user:pass@` userinfo leak credentials even when
  // the host also matches the email shape — the leak label wins over Email.
  assert.equal(
    detectSpokenPii("postgres://admin:supersafe@dbhost:5432/app"),
    "Sensitive"
  );
  assert.equal(
    detectSpokenPii("connect mysql://root:rootpw@db.internal:3306/prod"),
    "Sensitive"
  );
  // Masked or already-redacted values are not leaks.
  assert.equal(detectSpokenPii("password: ****"), null);
  assert.equal(detectSpokenPii("password: [REDACTED]"), null);
  // Ordinary sentences that merely contain credential words are not leaks.
  assert.equal(detectSpokenPii("the secret is safe with me"), null);
  assert.equal(detectSpokenPii("my password is gone from my head"), null);
  assert.equal(detectSpokenPii("see https://tinycut.dev/docs for details"), null);
  // The API-key toggle governs secret-leak detection, and the master switch wins.
  assert.equal(detectSpokenPii("password=hunter2", { apiKey: false }), null);
  assert.equal(detectSpokenPii(`paste ${jwt}`, { apiKey: false }), null);
  assert.equal(detectSpokenPii("password=hunter2", { enabled: false }), null);
  // A spoken phone number on the same line as no secret still labels Phone #.
  assert.equal(detectSpokenPii("call me at 415 555 0132 tomorrow"), "Phone #");
});

test("detectSpokenPii flags email addresses spoken word by word", () => {
  // "dot"-joined local parts and domains.
  assert.equal(
    detectSpokenPii("reach me john dot doe at gmail dot com"),
    "Email"
  );
  assert.equal(
    detectSpokenPii("contact support at tinycut dot dev anytime"),
    "Email"
  );
  // Multi-label domains ending in a ccTLD.
  assert.equal(
    detectSpokenPii("her address is ann dot 92 at outlook dot co dot uk"),
    "Email"
  );
  // Underscore-joined token runs some ASR engines emit.
  assert.equal(
    detectSpokenPii("write to john_doe_at_gmail_dot_com please"),
    "Email"
  );
  // Mixed form: underscore-joined local part, spoken domain.
  assert.equal(
    detectSpokenPii("ping jane_doe at protonmail dot com"),
    "Email"
  );
  // A domain ASR writes with literal dots is the written equivalent of the spoken
  // "dot" form and must be flagged too, or the address is never beeped. Multi-label
  // written domains qualify; the final segment must be a known TLD.
  assert.equal(detectSpokenPii("reach me john dot doe at gmail.com"), "Email");
  assert.equal(detectSpokenPii("john_doe_at_gmail.com"), "Email");
  assert.equal(detectSpokenPii("contact at info.tinycut.dev"), "Email");
  // Ordinary sentences with "at" / "dot" are not flagged.
  assert.equal(detectSpokenPii("we met at the office near the store"), null);
  assert.equal(
    detectSpokenPii("the price dropped at five dot five dollars"),
    null
  );
  assert.equal(detectSpokenPii("type google dot com in the browser"), null);
  // Decimals and unknown dotted TLDs are not addresses.
  assert.equal(detectSpokenPii("read it at 12.25 pm"), null);
  assert.equal(detectSpokenPii("i at tinycut.co.zzzz"), null);
  // A spoken phone number is still labeled Phone #, not swallowed by email.
  assert.equal(detectSpokenPii("call me at 415 555 0132 tomorrow"), "Phone #");
  // The email toggle governs spoken addresses too.
  assert.equal(
    detectSpokenPii("reach me john dot doe at gmail dot com", { email: false }),
    null
  );
  assert.equal(
    detectSpokenPii("reach me john dot doe at gmail dot com", { enabled: false }),
    null
  );
});

test("detectSpokenPii flags numbers dictated digit by digit", () => {
  // Plain dictation, including "triple" repetition and the VN trunk pack.
  assert.equal(
    detectSpokenPii("call me zero nine one two triple four five six seven eight nine"),
    "Phone #"
  );
  // Spoken separators and the "oh" reading of zero.
  assert.equal(
    detectSpokenPii("zero nine zero one dash two three four five six seven"),
    "Phone #"
  );
  assert.equal(
    detectSpokenPii("oh nine one two three four five six seven eight nine oh"),
    "Phone #"
  );
  // Underscore-joined digit runs some ASR engines emit.
  assert.equal(
    detectSpokenPii("zero_nine_one_two_three_four_five_six_seven_eight_nine"),
    "Phone #"
  );
  // "plus" marks a spoken dial-in: +1 415 555 0132.
  assert.equal(
    detectSpokenPii("call plus one four one five five five five zero one three two"),
    "Phone #"
  );
  // A dictated Luhn-valid PAN earns Card # via "double" repetition.
  assert.equal(
    detectSpokenPii(
      "charge five five five five double five double five double five double five four four four four"
    ),
    "Card #"
  );
  // A 9+ digit dictated run that is not phone- or card-shaped is an identifier.
  assert.equal(
    detectSpokenPii("reference nine two zero four five six seven eight nine"),
    "ID / Number"
  );

  // Ordinary sentences never false-positive: short runs, breaks in the run,
  // and "ten" (not a single digit) all stop dictation.
  assert.equal(detectSpokenPii("I counted one two three items and re-read four five"), null);
  assert.equal(
    detectSpokenPii("zero nine one two dash the five six seven eight nine zero"),
    null
  );
  assert.equal(
    detectSpokenPii("one two three four five six seven eight ten one"),
    null
  );

  // The per-category toggles govern dictated numbers like written digits.
  assert.equal(
    detectSpokenPii("call me zero nine one two three four five six seven eight", { phone: false }),
    null
  );
  assert.equal(
    detectSpokenPii(
      "charge five five five five double five double five double five double five four four four four",
      { card: false }
    ),
    null
  );
  assert.equal(
    detectSpokenPii("reference nine two zero four five six seven eight nine", { idNumber: false }),
    null
  );
  assert.equal(
    detectSpokenPii("call me zero nine one two three four five six seven eight", { enabled: false }),
    null
  );
});

test("detectSpokenPii labels NANP, UK, AU/NZ, and international phone shapes as Phone #", () => {
  // US / Canada (NANP): area code and exchange both start 2-9, incl. toll-free.
  assert.equal(detectSpokenPii("call me at 415 555 0132 tomorrow"), "Phone #");
  assert.equal(detectSpokenPii("dial (416) 555-0198 for support"), "Phone #");
  assert.equal(detectSpokenPii("toll-free 1-800-555-0134"), "Phone #");
  // International dial-in forms keep the country code in the spoken span.
  assert.equal(detectSpokenPii("reach us +1 (415) 555-0132"), "Phone #");
  assert.equal(detectSpokenPii("London office +44 20 7946 0123"), "Phone #");
  assert.equal(detectSpokenPii("Sydney +61 412 345 678"), "Phone #");
  // Trunk-prefixed national shapes outside VN.
  assert.equal(detectSpokenPii("my mobile is 07946 012345"), "Phone #");
  assert.equal(detectSpokenPii("landline 020 7946 0123"), "Phone #");
  assert.equal(detectSpokenPii("aus mobile 0412 345 678"), "Phone #");

  // Long identifiers that are not phone-shaped stay classified as ID / Number.
  assert.equal(detectSpokenPii("my CCCD is 012345678912"), "ID / Number");
  // A Luhn-valid 16-digit PAN earns the dedicated Card # label instead.
  assert.equal(
    detectSpokenPii("card 4111 1111 1111 1111 declined"),
    "Card #"
  );
  // Unknown international codes are not guessed as phones.
  assert.equal(detectSpokenPii("office +998 1234 5678 901"), "ID / Number");

  // The phone toggle keeps governing the new shapes too.
  assert.equal(detectSpokenPii("call 415 555 0132", { phone: false }), null);
  assert.equal(
    detectSpokenPii("call 415 555 0132", { phone: false, idNumber: true }),
    null
  );

  // Scattered short numbers still never false-positive.
  assert.equal(detectSpokenPii("shot 4 of 12 at 60fps in 2026"), null);
});

test("detectSpokenPii flags Luhn-valid card numbers as Card # and keeps misses as ID / Number", () => {
  // Visa / Mastercard 16-digit PANs, spoken with spaces or hyphens.
  assert.equal(detectSpokenPii("card 4111 1111 1111 1111 declined"), "Card #");
  assert.equal(detectSpokenPii("charge 5555-5555-5555-4444 now"), "Card #");
  // Amex 15-digit PAN grouped 4-6-5 the way it is read aloud.
  assert.equal(detectSpokenPii("amex 3782 822463 10005 works"), "Card #");
  // A 15-digit span that starts with the VN `84` code is a card, not a phone.
  assert.equal(detectSpokenPii("ref 8412 3456 7890 122"), "Card #");
  // Failing the Luhn checksum keeps the vague ID / Number label.
  assert.equal(detectSpokenPii("card 4111 1111 1111 1112 declined"), "ID / Number");
  // 12-digit CCCD stays below the 13-19 digit card window.
  assert.equal(detectSpokenPii("my CCCD is 012345678912"), "ID / Number");
  // Phone shapes are unaffected: 9-12 digit spans never reach the card window.
  assert.equal(detectSpokenPii("call me at 415 555 0132"), "Phone #");
  assert.equal(detectSpokenPii("reach us +84 90 123 4567"), "Phone #");
  // `+`-prefixed spans are dial-ins, never cards, even when Luhn-valid.
  assert.equal(detectSpokenPii("office +1 4111 1111 1111 1111"), "ID / Number");
  // The card toggle governs the new label alone: off means the span stays unflagged
  // (mirroring the phone toggle), while other detectors keep working.
  assert.equal(detectSpokenPii("card 4111 1111 1111 1111", { card: false }), null);
  assert.equal(
    detectSpokenPii("card 4111 1111 1111 1111", { card: false, idNumber: true }),
    null
  );
  assert.equal(
    detectSpokenPii("card 4111 1111 1111 1111", { phone: false }),
    "Card #"
  );
});

test("normalizeStudioSettings clamps numeric bounds, validates enums, and preserves defaults", () => {
  const defaults = createDefaultStudioSettings();
  assert.equal(defaults.autoSaveWorkspace, true);
  assert.equal(defaults.enableSpokenPiiDetection, true);
  assert.equal(defaults.piiDetectCard, true);
  assert.equal(defaults.minSilenceMs, 400);

  const normalized = normalizeStudioSettings({
    autoSaveWorkspace: false,
    autoSaveDelayMs: 999_999,
    stageHudMode: "invalid-mode",
    minSilenceMs: 10,
    manualMaskDurationSec: 40,
    defaultExportMaxChars: 4,
    defaultShieldConfig: {
      detect_plates: false,
      blur_style: "pixelate",
      spatial_padding_ratio: 0.99,
      temporal_padding_frames: 99,
    },
  });

  assert.equal(normalized.autoSaveWorkspace, false);
  assert.equal(normalized.autoSaveDelayMs, 10_000);
  assert.equal(normalized.stageHudMode, "hover");
  assert.equal(normalized.minSilenceMs, 200);
  assert.equal(normalized.manualMaskDurationSec, 15);
  assert.equal(normalized.defaultExportMaxChars, 24);
  assert.equal(normalized.defaultShieldConfig.detect_plates, false);
  assert.equal(normalized.defaultShieldConfig.blur_style, "pixelate");
  assert.equal(normalized.defaultShieldConfig.spatial_padding_ratio, 0.3);
  assert.equal(normalized.defaultShieldConfig.temporal_padding_frames, 15);

  const piiOpts = spokenPiiOptionsFromSettings({
    ...defaults,
    piiDetectPhone: false,
  });
  assert.equal(piiOpts.enabled, true);
  assert.equal(piiOpts.phone, false);
  assert.equal(piiOpts.email, true);
  assert.equal(piiOpts.card, true);
  assert.equal(
    spokenPiiOptionsFromSettings({ ...defaults, piiDetectCard: false }).card,
    false
  );
});

test("sanitizeFileTitle neutralizes reserved filename characters and pathological titles", () => {
  // Passes ordinary titles through untouched.
  assert.equal(sanitizeFileTitle("My Vlog Ep 3"), "My Vlog Ep 3");
  assert.equal(sanitizeFileTitle("e2e-test_final"), "e2e-test_final");
  // Windows/macOS reserved characters and control characters become dashes.
  assert.equal(
    sanitizeFileTitle('vlog: day 1/2 "final" <cut|*?>'),
    "vlog-day 1-2-final-cut"
  );
  assert.equal(sanitizeFileTitle("tab\there\u0000nul"), "tab-here-nul");
  // Backslashes (Windows paths) are replaced, not treated as separators.
  assert.equal(sanitizeFileTitle("C:\\Users\\me\\video"), "C-Users-me-video");
  // Surrounding dots, spaces, and dashes are trimmed; dash runs collapse.
  assert.equal(sanitizeFileTitle("  ...weird name... "), "weird name");
  assert.equal(sanitizeFileTitle("--a - - b--"), "a-b");
  // Titles that sanitize to nothing fall back to a safe default.
  assert.equal(sanitizeFileTitle("///"), "untitled");
  assert.equal(sanitizeFileTitle("   "), "untitled");
  assert.equal(sanitizeFileTitle(""), "untitled");
  assert.equal(sanitizeFileTitle(":*?"), "untitled");
  // Overlong titles are capped without leaving a trailing dash or space.
  const long = sanitizeFileTitle(`${"x".repeat(MAX_FILE_TITLE_CHARS + 40)} tail`);
  assert.equal(long.length, MAX_FILE_TITLE_CHARS);
  assert.ok(!/[-. ]$/.test(long));
  // Capping never strips the whole title down to the fallback.
  assert.ok(long.startsWith("xxx"));
});

test("smartCutExportPlan routes video media to MP4 and audio-only media to M4A", () => {
  // Any file with real video dimensions jump-cuts to MP4.
  assert.deepEqual(smartCutExportPlan(1920, 1080), {
    kind: "video",
    extension: "mp4",
  });
  // Audio-only media (width/height 0) jump-cuts to M4A with the same keep ranges.
  assert.deepEqual(smartCutExportPlan(0, 0), { kind: "audio", extension: "m4a" });
  // A degenerate dimension on either side is still audio-shaped, never a broken MP4.
  assert.deepEqual(smartCutExportPlan(0, 1080), { kind: "audio", extension: "m4a" });
  assert.deepEqual(smartCutExportPlan(1920, 0), { kind: "audio", extension: "m4a" });
});

test("normalizeProjectTitle trims, collapses whitespace, caps length, and never blanks the title", () => {
  // Ordinary typed titles pass through untouched.
  assert.equal(normalizeProjectTitle("My Vlog Ep 3", "old"), "My Vlog Ep 3");
  // Surrounding whitespace is trimmed and inner runs collapse to one space.
  assert.equal(
    normalizeProjectTitle("  street   vlog\t final \n cut ", "old"),
    "street vlog final cut"
  );
  // Whitespace-only or empty input keeps the current title — the rename can
  // never blank out the name export filenames are derived from.
  assert.equal(normalizeProjectTitle("", "tinycut_demo"), "tinycut_demo");
  assert.equal(normalizeProjectTitle("   \t ", "tinycut_demo"), "tinycut_demo");
  // Overlong input is capped without a trailing space or dash.
  const long = normalizeProjectTitle(
    `${"y".repeat(MAX_PROJECT_TITLE_CHARS + 30)} tail`,
    "old"
  );
  assert.equal(long.length, MAX_PROJECT_TITLE_CHARS);
  assert.ok(!/[\s\-]$/.test(long));
  assert.ok(long.startsWith("yyy"));
  // A capped title is never reduced to the fallback.
  assert.notEqual(long, "old");
});

test("resolveExportPreviewWindow caps the preview but reports the full totals", () => {
  // A short render passes through untouched and is never reported as truncated.
  const short = resolveExportPreviewWindow("1\n00:00:01,000 --> 00:00:02,000\nHi\n");
  assert.deepEqual(short.lines, [
    "1",
    "00:00:01,000 --> 00:00:02,000",
    "Hi",
    "",
  ]);
  assert.equal(short.totalLines, 4);
  assert.equal(short.shownLines, 4);
  assert.equal(short.truncated, false);

  // An empty render (no cues) is zero lines, not one blank line.
  const empty = resolveExportPreviewWindow("");
  assert.deepEqual(empty.lines, []);
  assert.equal(empty.totalLines, 0);
  assert.equal(empty.shownLines, 0);
  assert.equal(empty.truncated, false);

  // A long render keeps the head, drops the tail, and still reports the real
  // total so the sheet can label what it collapsed.
  const many = Array.from(
    { length: EXPORT_PREVIEW_MAX_LINES + 250 },
    (_, i) => `line ${i + 1}`
  ).join("\n");
  const windowed = resolveExportPreviewWindow(many);
  assert.equal(windowed.lines.length, EXPORT_PREVIEW_MAX_LINES);
  assert.equal(windowed.lines[0], "line 1");
  assert.equal(
    windowed.lines[EXPORT_PREVIEW_MAX_LINES - 1],
    `line ${EXPORT_PREVIEW_MAX_LINES}`
  );
  assert.equal(windowed.totalLines, EXPORT_PREVIEW_MAX_LINES + 250);
  assert.equal(windowed.shownLines, EXPORT_PREVIEW_MAX_LINES);
  assert.equal(windowed.truncated, true);

  // Exactly at the cap is not "truncated" — the footer only appears when a
  // tail was actually collapsed.
  const exact = resolveExportPreviewWindow(
    Array.from({ length: EXPORT_PREVIEW_MAX_LINES }, (_, i) => `l${i}`).join("\n")
  );
  assert.equal(exact.truncated, false);
  assert.equal(exact.shownLines, EXPORT_PREVIEW_MAX_LINES);

  // One line past the cap flips it.
  const over = resolveExportPreviewWindow(
    Array.from({ length: EXPORT_PREVIEW_MAX_LINES + 1 }, (_, i) => `l${i}`).join("\n")
  );
  assert.equal(over.truncated, true);
  assert.equal(over.shownLines, EXPORT_PREVIEW_MAX_LINES);

  // A custom cap is honored, and a bad cap can never blank the preview or
  // hand the DOM an unbounded window.
  assert.equal(resolveExportPreviewWindow("a\nb\nc", 2).lines.length, 2);
  assert.equal(resolveExportPreviewWindow("a\nb\nc", 2).truncated, true);
  assert.equal(resolveExportPreviewWindow("a\nb\nc", 0).lines.length, 1);
  assert.equal(resolveExportPreviewWindow("a\nb\nc", -5).lines.length, 1);
  assert.equal(
    resolveExportPreviewWindow("a\nb\nc", Number.NaN).lines.length,
    3
  );
  assert.equal(
    resolveExportPreviewWindow("a\nb\nc", Number.POSITIVE_INFINITY).lines.length,
    3
  );

  // Fractional caps floor to a whole row count.
  assert.equal(resolveExportPreviewWindow("a\nb\nc", 2.9).lines.length, 2);
});

test("hexToAssColor converts RGB(A) hex into ASS BGR format with fallback", () => {
  assert.equal(hexToAssColor("#FFCC00"), "&H0000CCFF");
  assert.equal(hexToAssColor("#abc"), "&H00CCBBAA");
  assert.equal(hexToAssColor("  #0a141e "), "&H001E140A");
  assert.equal(hexToAssColor("not-a-color"), "&H00000000");
});

test("renderExportLocal ass honors custom subtitle style", () => {
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 1000,
        end_ms: 2500,
        raw_asr: "",
        llm_draft: null,
        text: "Hello world",
        speaker: null,
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 5000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const plain = renderExportLocal(
    transcript as never,
    media as never,
    "ass"
  );
  // The preview must carry the full 23-field style block the Rust file writer
  // emits — not a reduced subset that hides Outline/Shadow from the user.
  assert.ok(
    plain.includes(
      "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n"
    )
  );
  assert.ok(
    plain.includes(
      "Style: Default,Inter,54,&H00FFFFFF,&H000000FF,&H00000000,&H64000000,0,0,0,0,100,100,0,0,1,2,1,2,40,40,48,1"
    )
  );

  const styled = renderExportLocal(
    transcript as never,
    media as never,
    "ass",
    {
      font_name: "Bold, Font",
      font_size: 999,
      primary_color: "#ffcc00",
      outline_color: "bad",
      bold: true,
      outline: 4,
      shadow: 2,
      margin_v: 96,
    }
  );
  // "bad" is valid 3-digit hex (b, a, d) → #BBAADD → &H00DDAABB (BGR order),
  // and the comma in the font name becomes a space WITHOUT run collapsing,
  // exactly like the Rust writer (`"Bold, Font"` → `"Bold  Font"`).
  assert.ok(
    styled.includes(
      "Style: Default,Bold  Font,288,&H0000CCFF,&H000000FF,&H00DDAABB,&H64000000,-1,0,0,0,100,100,0,0,1,4,2,2,40,40,96,1"
    )
  );
});

test("renderExportLocal ass style block matches the Rust writer's sanitization", () => {
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 0,
        end_ms: 1000,
        raw_asr: "",
        llm_draft: null,
        text: "Hi",
        speaker: null,
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 1000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const baseStyle = {
    font_name: "Inter",
    font_size: 54,
    primary_color: "#FFFFFF",
    outline_color: "#000000",
    bold: false,
    outline: 2,
    shadow: 1,
    margin_v: 48,
  };
  const styleOf = (patch: Record<string, unknown>): string => {
    const out = renderExportLocal(
      transcript as never,
      media as never,
      "ass",
      { ...baseStyle, ...patch } as never
    );
    const line = out.split("\n").find((l) => l.startsWith("Style: Default,"));
    assert.ok(line, "Style line present");
    return line as string;
  };

  // A whitespace-only font name is blank after Rust's trim → default "Inter"
  // (the old preview guard `|| "Inter"` let it through as an empty font).
  assert.ok(styleOf({ font_name: "   \t " }).startsWith("Style: Default,Inter,"));

  // Control characters are stripped outright (Rust `char::is_control`), not
  // replaced with spaces: "Co\u0007nda\t" → "Conda".
  assert.ok(
    styleOf({ font_name: "Co\u0007nda\t" }).startsWith("Style: Default,Conda,")
  );

  // The 64-char cap counts code points, not UTF-16 units: 63 "A" + one emoji
  // fills the cap, so the trailing "BBBB" never reaches the Style line and the
  // emoji is never sliced into a lone surrogate.
  const capped = styleOf({
    font_name: `${"A".repeat(63)}\u{1F600}${"B".repeat(10)}`,
  });
  assert.ok(capped.includes(`${"A".repeat(63)}\u{1F600},`));
  assert.ok(!capped.includes("B"));

  // A malformed primary color falls back to the default palette (white),
  // exactly like the file — never to the black raw-hex fallback.
  assert.ok(
    styleOf({ font_name: "Inter", primary_color: "nope!!" }).includes(
      "Inter,54,&H00FFFFFF,"
    )
  );
  // ...while a malformed outline color falls back to black.
  assert.ok(
    styleOf({ font_name: "Inter", outline_color: "nope!!" }).includes(
      "&H00FFFFFF,&H000000FF,&H00000000,"
    )
  );

  // u32 clamps mirror the Rust writer: outline/shadow clamp to 0..16 and
  // margin_v to 0..1080 (the old preview emitted unclamped outline/shadow).
  const clamped = styleOf({ font_name: "Inter", outline: 99, shadow: 42, margin_v: 5000 });
  assert.ok(clamped.includes(",1,16,16,2,40,40,1080,1"));

  // Helper-level pins for the two new parity helpers.
  assert.equal(normalizeHexColor("##abc"), "#AABBCC");
  assert.equal(normalizeHexColor("  #FFCC00 "), "#FFCC00");
  assert.equal(normalizeHexColor("abcd"), null);
  assert.equal(normalizeHexColor(""), null);
  assert.equal(sanitizeAssFontName("A{B},C"), "A B  C");
  assert.equal(sanitizeAssFontName(""), "Inter");
});

test("renderExportLocal ass escapes override braces, sanitizes speakers, skips empty lines", () => {
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 0,
        end_ms: 2000,
        raw_asr: "",
        llm_draft: null,
        text: "Use {braces} and <tags> literally",
        speaker: "Host, Co-host\nX",
        words: [],
      },
      {
        id: "s2",
        start_ms: 2000,
        end_ms: 4000,
        raw_asr: "",
        llm_draft: null,
        text: "   ",
        speaker: null,
        words: [],
      },
      {
        id: "s3",
        start_ms: 4000,
        end_ms: 6000,
        raw_asr: "",
        llm_draft: null,
        text: "first line\nsecond line",
        speaker: "Guest",
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 6000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const ass = renderExportLocal(transcript as never, media as never, "ass");
  const dialogues = ass
    .split("\n")
    .filter((line) => line.startsWith("Dialogue:"));
  // Whitespace-only segments are skipped (parity with Rust export).
  assert.equal(dialogues.length, 2);
  // Literal override braces are escaped so players render them verbatim.
  assert.ok(dialogues[0].includes("Use \\{braces\\} and <tags> literally"));
  // Commas/newlines in the speaker cannot break the Dialogue field split.
  assert.ok(dialogues[0].includes(",Default,Host  Co-host X,0,0,0,,"));
  // Multi-line text uses ASS hard breaks.
  assert.ok(dialogues[1].includes(",Guest,0,0,0,,first line\\Nsecond line"));
});

test("renderExportLocal txt/markdown/csv/json trim and split with Rust White_Space parity, not JS whitespace", () => {
  // The Rust file writers in crates/export-engine trim speaker/text with
  // `str::trim` / `split_whitespace` (Unicode White_Space: U+0085 NEL counts,
  // U+FEFF BOM does not). The on-screen preview must render the same bytes the
  // saved file gets. JS-native `.trim()` / `.split(/\s+/)` use a different set
  // (they trim U+FEFF but NOT U+0085), so before this fix a leading BOM
  // silently vanished from the preview while a stray NEL survived it — the exact
  // inverse of the file. These segments carry a BOM-led speaker, a NEL-led
  // speaker, and a BOM-led text line so all four formats' divergence shows.
  const transcript = {
    locale: "en",
    segments: [
      {
        id: "s1",
        start_ms: 0,
        end_ms: 1000,
        raw_asr: "",
        llm_draft: null,
        text: "alpha",
        speaker: "\u{FEFF}Host",
        words: [],
      },
      {
        id: "s2",
        start_ms: 1000,
        end_ms: 2000,
        raw_asr: "",
        llm_draft: null,
        text: "\u{FEFF}beta",
        speaker: "\u{0085}Guest",
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 2000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  for (const fmt of ["txt", "markdown", "csv", "json"]) {
    const out = renderExportLocal(transcript as never, media as never, fmt);
    // A leading BOM on the speaker survives (Rust keeps U+FEFF; JS would drop it).
    assert.ok(out.includes("\u{FEFF}Host"), `${fmt}: speaker BOM must survive`);
    // A leading BOM on a text line survives (Rust str::trim keeps U+FEFF).
    assert.ok(out.includes("\u{FEFF}beta"), `${fmt}: text-line BOM must survive`);
    // NEL is whitespace to Rust and is trimmed/split away (JS would keep it).
    assert.ok(!out.includes("\u{0085}"), `${fmt}: NEL must be trimmed as whitespace`);
    // The NEL-led speaker cue still renders as a plain label (not dropped).
    assert.ok(out.includes("Guest"), `${fmt}: NEL-speaker cue still renders`);
  }
});

test("renderExportLocal fcpxml/premiere/edl/vtt keep Rust White_Space parity for BOM/NEL speakers and text", () => {
  // The NLE exporters (FCPXML/Premiere/EDL) share `orderedNleCues`, which must
  // mirror Rust `ordered_frame_cues` (text via `str::trim`) and `speaker_label`
  // (via `split_whitespace`); the EDL clip name mirrors Rust's
  // `split_whitespace().join(" ")`; the WebVTT `<v>` span mirrors Rust
  // `safe_vtt_voice`'s `str::trim`. Rust's White_Space set counts U+0085 NEL as
  // whitespace but NOT U+FEFF BOM. JS-native `.trim()` / `.split(/\s+/)` invert
  // this — they drop a leading BOM yet keep a NEL — so before this fix the NLE
  // preview dropped a BOM-led speaker/text the saved file keeps and kept a NEL
  // the file trims away (the preview lied about the file). These segments carry
  // a BOM-led speaker, a NEL-led speaker, and a BOM-led text line.
  const transcript = {
    locale: "en",
    segments: [
      {
        id: "s1",
        start_ms: 0,
        end_ms: 1000,
        raw_asr: "",
        llm_draft: null,
        text: "alpha",
        speaker: "\u{FEFF}Host",
        words: [],
      },
      {
        id: "s2",
        start_ms: 1000,
        end_ms: 2000,
        raw_asr: "",
        llm_draft: null,
        text: "beta",
        speaker: "\u{0085}Guest",
        words: [],
      },
      {
        id: "s3",
        start_ms: 2000,
        end_ms: 3000,
        raw_asr: "",
        llm_draft: null,
        text: "\u{FEFF}gamma",
        speaker: "Host",
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 3000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const render = (fmt: string) =>
    renderExportLocal(transcript as never, media as never, fmt);

  // Premiere marker comment and EDL clip name are both `Speaker: text`.
  for (const fmt of ["premiere_xml", "edl"]) {
    const out = render(fmt);
    // BOM-led speaker survives (Rust keeps U+FEFF; JS `\s` would drop it).
    assert.ok(
      out.includes("\u{FEFF}Host: alpha"),
      `${fmt}: BOM speaker must survive`
    );
    // NEL-led speaker trims to a plain label (Rust split_whitespace drops
    // U+0085; JS keeps it, which would smuggle a C1 control into the field).
    assert.ok(
      out.includes("Guest: beta"),
      `${fmt}: NEL speaker must trim to Guest`
    );
    // BOM-led text survives (Rust str::trim / split_whitespace keep U+FEFF).
    assert.ok(
      out.includes("Host: \u{FEFF}gamma"),
      `${fmt}: BOM text must survive`
    );
    // NEL is whitespace to Rust and is trimmed away (JS would keep it).
    assert.ok(!out.includes("\u{0085}"), `${fmt}: NEL must be trimmed`);
  }

  // FCPXML: speaker rides the title name, text the caption body.
  const fcpxml = render("fcpxml");
  assert.ok(
    fcpxml.includes("\u{FEFF}Host"),
    "fcpxml: BOM speaker must survive in title name"
  );
  assert.ok(
    fcpxml.includes("\u{FEFF}gamma"),
    "fcpxml: BOM text must survive in caption body"
  );
  assert.ok(!fcpxml.includes("\u{0085}"), "fcpxml: NEL must be trimmed");

  // WebVTT `<v>` voice span: BOM speaker kept, NEL speaker trims to a safe
  // label (Rust safe_vtt_voice trims U+0085 then accepts; JS would drop the
  // whole span on the untrimmed C1 control).
  const vtt = render("vtt");
  assert.ok(
    vtt.includes("<v \u{FEFF}Host>"),
    "vtt: BOM speaker must survive in voice span"
  );
  assert.ok(
    vtt.includes("<v Guest>"),
    "vtt: NEL speaker must trim to Guest voice span"
  );
  assert.ok(!vtt.includes("\u{0085}"), "vtt: NEL must be trimmed");
});

test("renderExportLocal ass sorts chronologically and guards zero-length cues", () => {
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 5000,
        // Less than one centisecond long: truncation alone would yield a
        // zero-length event that players silently drop.
        end_ms: 5005,
        raw_asr: "",
        llm_draft: null,
        text: "Zero-length cue",
        speaker: null,
        words: [],
      },
      {
        id: "s2",
        start_ms: 0,
        end_ms: 1000,
        raw_asr: "",
        llm_draft: null,
        text: "Intro line",
        speaker: null,
        words: [],
      },
      {
        id: "s3",
        start_ms: 1250,
        end_ms: 4500,
        raw_asr: "",
        llm_draft: null,
        text: "Main line",
        speaker: "Host",
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 6000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const ass = renderExportLocal(transcript as never, media as never, "ass");
  const dialogues = ass
    .split("\n")
    .filter((line) => line.startsWith("Dialogue:"));
  assert.equal(dialogues.length, 3);
  // Chronological order regardless of input order.
  assert.ok(dialogues[0].startsWith("Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,Intro line"));
  assert.ok(dialogues[1].startsWith("Dialogue: 0,0:00:01.25,0:00:04.50,Default,Host,0,0,0,,Main line"));
  // End bumped to start + 1 centisecond so the cue is never zero-length.
  assert.ok(dialogues[2].startsWith("Dialogue: 0,0:00:05.00,0:00:05.01,Default,,0,0,0,,Zero-length cue"));
});

test("renderExportLocal srt sorts chronologically, renumbers, and guards zero-length cues", () => {
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 5000,
        end_ms: 5000,
        raw_asr: "",
        llm_draft: null,
        text: "Zero-length cue",
        speaker: null,
        words: [],
      },
      {
        id: "s2",
        start_ms: 0,
        end_ms: 1000,
        raw_asr: "",
        llm_draft: null,
        text: "Intro line",
        speaker: null,
        words: [],
      },
      {
        id: "s3",
        start_ms: 1250,
        end_ms: 4500,
        raw_asr: "",
        llm_draft: null,
        text: "  \n \r\n ",
        speaker: null,
        words: [],
      },
      {
        id: "s4",
        start_ms: 1250,
        end_ms: 4500,
        raw_asr: "",
        llm_draft: null,
        text: "Main line",
        speaker: null,
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 6000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const srt = renderExportLocal(transcript as never, media as never, "srt");
  // Empty cue skipped, chronological order, sequential numbering.
  assert.ok(srt.startsWith("1\n00:00:00,000 --> 00:00:01,000\nIntro line\n\n"));
  assert.ok(srt.includes("2\n00:00:01,250 --> 00:00:04,500\nMain line\n"));
  // Zero-length cue gets a 1 ms duration so players keep it.
  assert.ok(srt.includes("3\n00:00:05,000 --> 00:00:05,001\nZero-length cue\n"));
  assert.equal(srt.split("-->").length - 1, 3);
});

test("renderExportLocal markdown emits headed speaker bullets, chronological, empty-safe", () => {
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 6000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const md = renderExportLocal(
    {
      segments: [
        {
          id: "s1",
          start_ms: 1250,
          end_ms: 4500,
          raw_asr: "",
          llm_draft: null,
          text: "Main  \r\nline here",
          speaker: "  Guest   Host ",
          words: [],
        },
        {
          id: "s2",
          start_ms: 0,
          end_ms: 1000,
          raw_asr: "",
          llm_draft: null,
          text: "Intro line",
          speaker: null,
          words: [],
        },
        {
          id: "s3",
          start_ms: 5000,
          end_ms: 5500,
          raw_asr: "",
          llm_draft: null,
          text: "   \n ",
          speaker: "   ",
          words: [],
        },
        {
          id: "s4",
          start_ms: 5600,
          end_ms: 6000,
          raw_asr: "",
          llm_draft: null,
          text: "Whisper-only cue",
          speaker: "   ",
          words: [],
        },
      ],
    } as never,
    media as never,
    "markdown"
  );
  // Chronological, empty cues skipped, embedded breaks collapsed to spaces,
  // speaker label bolded and whitespace-collapsed, blank speakers render plain.
  assert.equal(
    md,
    "# Transcript\n\n" +
      "- `[00:00:00]` Intro line\n" +
      "- `[00:00:01]` **Guest Host:** Main line here\n" +
      "- `[00:00:05]` Whisper-only cue\n"
  );
  // A transcript with nothing speakable exports the heading alone.
  assert.equal(
    renderExportLocal(
      { segments: [] } as never,
      media as never,
      "markdown"
    ),
    "# Transcript\n"
  );
});

/** Out-of-order, blank, and zero-length cues — what a raw ASR pass can leave. */
function messyNleTranscript() {
  return {
    segments: [
      {
        id: "s1",
        start_ms: 5000,
        end_ms: 5000,
        raw_asr: "",
        llm_draft: null,
        text: "Zero-length cue",
        speaker: null,
        words: [],
      },
      {
        id: "s2",
        start_ms: 9000,
        end_ms: 9500,
        raw_asr: "",
        llm_draft: null,
        text: "   \n \r\n ",
        speaker: null,
        words: [],
      },
      {
        id: "s3",
        start_ms: 0,
        end_ms: 1000,
        raw_asr: "",
        llm_draft: null,
        text: "Intro line",
        speaker: null,
        words: [],
      },
      {
        id: "s4",
        start_ms: 1250,
        end_ms: 4500,
        raw_asr: "",
        llm_draft: null,
        text: "Main & <line>",
        speaker: null,
        words: [],
      },
    ],
  };
}

function nleMedia(fps: number, durationMs = 10_000) {
  return {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: durationMs,
    width: 3840,
    height: 2160,
    fps,
  };
}

test("renderExportLocal fcpxml sorts titles, skips blanks, and never goes sub-frame", () => {
  const fcpxml = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(60) as never,
    "fcpxml"
  );
  const titles = fcpxml
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => l.startsWith("<title "));
  // Blank cue dropped, survivors chronological and numbered 1..3.
  assert.equal(titles.length, 3);
  assert.ok(titles[0].includes('name="Sub 1" offset="0/1000s" duration="1000/1000s"'));
  assert.ok(titles[1].includes('name="Sub 2" offset="1250/1000s" duration="3250/1000s"'));
  // Zero-length cue held for one whole 60 fps frame (17 ms) instead of 1 ms.
  assert.ok(titles[2].includes('name="Sub 3" offset="5000/1000s" duration="17/1000s"'));
  assert.ok(fcpxml.includes("Main &amp; &lt;line&gt;"));
  assert.ok(!fcpxml.includes("Sub 4"));
});

test("renderExportLocal fcpxml holds a sub-1 fps cue for its true frame length", () => {
  // A VFR capture tagged below 1 fps is legal (the stepFrameSeek sub-1 fps test
  // pins 0.5 fps), and the safe-rate policy preserves it instead of clamping.
  // One frame at 0.5 fps is therefore 2000 ms. The old `Math.max(1, fps)` clamp
  // in `orderedNleCues` read it as a 1 fps grid and held a zero-length cue for
  // 1000 ms, so FCP/Premiere/Resolve would import a caption at half the length
  // the Rust `frame_duration_ms` exporter writes. The web preview must hold the
  // cue for the full true frame to stay in parity.
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 5000,
        end_ms: 5000,
        raw_asr: "",
        llm_draft: null,
        text: "Zero-length cue",
        speaker: null,
        words: [],
      },
    ],
  };
  const fcpxml = renderExportLocal(
    transcript as never,
    nleMedia(0.5) as never,
    "fcpxml"
  );
  assert.ok(
    fcpxml.includes(
      'name="Sub 1" offset="5000/1000s" duration="2000/1000s"'
    ),
    `sub-1 fps cue should be held for one true 2000 ms frame:\n${fcpxml}`
  );
});

test("renderExportLocal fcpxml grows the sequence to cover a bumped title end", () => {
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 9990,
        end_ms: 9990,
        raw_asr: "",
        llm_draft: null,
        text: "Tail cue",
        speaker: null,
        words: [],
      },
    ],
  };
  const fcpxml = renderExportLocal(
    transcript as never,
    nleMedia(60) as never,
    "fcpxml"
  );
  // 9990 ms + one 60 fps frame lands past the 10 s media, so the subtitle track
  // grows rather than clipping the tail off.
  assert.ok(fcpxml.includes('<sequence format="r1" duration="10007/1000s">'));
});

test("renderExportLocal fcpxml matches Rust: Basic Title effect, ref=r2, start, and text style", () => {
  // Parity with Rust `export_fcpxml`: every caption is a `Basic Title`
  // generator instance (`ref="r2"`) with its own centered Inter text style,
  // and each title carries an explicit `start=`. The desktop exporter always
  // emitted these; the web preview and download must too, or the preview would
  // no longer show the file Save writes.
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 1000,
        end_ms: 2000,
        raw_asr: "",
        llm_draft: null,
        text: "Hello & welcome",
        speaker: null,
        words: [],
      },
    ],
  };
  const fcpxml = renderExportLocal(
    transcript as never,
    nleMedia(30) as never,
    "fcpxml"
  );
  // The Basic Title generator effect is declared once in <resources>.
  assert.ok(fcpxml.includes('<effect id="r2" name="Basic Title"'));
  assert.ok(fcpxml.includes("Basic Title.localized/Basic Title.moti"));
  // The title references that effect and carries an explicit start point.
  assert.ok(
    fcpxml.includes(
      '<title ref="r2" lane="1" name="Sub 1" offset="1000/1000s" duration="1000/1000s" start="1000/1000s">'
    )
  );
  // The caption text is a styled run, and the style is defined once.
  assert.ok(
    fcpxml.includes(
      '<text><text-style ref="ts1">Hello &amp; welcome</text-style></text>'
    )
  );
  assert.ok(
    fcpxml.includes(
      '<text-style-def id="ts1"><text-style font="Inter" fontSize="48" alignment="center"/></text-style-def>'
    )
  );
});

test("renderExportLocal premiere_xml markers are chronological with out past in", () => {
  const xml = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(60) as never,
    "premiere_xml"
  );
  const readFrames = (tag: string): number[] =>
    xml
      .split("\n")
      .map((l) => l.trim())
      .map((l) => l.match(new RegExp(`^<${tag}>(\\d+)</${tag}>$`)))
      .filter((m): m is RegExpMatchArray => m !== null)
      .map((m) => Number(m[1]));
  const ins = readFrames("in");
  const outs = readFrames("out");
  assert.equal(ins.length, 3);
  assert.deepEqual(ins, [...ins].sort((a, b) => a - b));
  // Zero-length 5 s cue becomes 300 -> 301 at 60 fps; Premiere rejects out == in.
  assert.equal(ins[2], 300);
  assert.equal(outs[2], 301);
  for (let i = 0; i < ins.length; i += 1) {
    assert.ok(outs[i] > ins[i]);
  }
  assert.ok(xml.includes("<duration>600</duration>"));
  assert.ok(!xml.includes("<name>Sub 4</name>"));
});

test("renderExportLocal edl events are chronological, numbered, never zero-length", () => {
  const edl = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(30) as never,
    "edl"
  );
  const events = edl
    .split("\n")
    .filter((l) => /^\d{3}  AX/.test(l));
  assert.equal(events.length, 3);
  assert.ok(events[0].startsWith("001  AX       V     C        00:00:00:00 00:00:01:00"));
  // The 1250 ms cue lands on 37.5 frames at 30 fps and rounds up to 38, the
  // same nearest-frame rule Rust `ms_to_frames_f` applies on desktop.
  assert.ok(events[1].startsWith("002  AX       V     C        00:00:01:08 00:00:04:15"));
  // Zero-length event held one frame (1/30 s) instead of repeating its IN.
  assert.ok(events[2].startsWith("003  AX       V     C        00:00:05:00 00:00:05:01"));
  assert.ok(edl.includes("* FROM CLIP NAME: Zero-length cue"));
  assert.ok(!edl.includes("004"));
});

test("renderExportLocal NLE subtitle exports keep speaker attribution", () => {
  // Parity with Rust `nle_subtitle_exports_keep_speaker_attribution`: the
  // EDL clip name and Premiere marker comment carry `Speaker: text` (collapsed,
  // skipped when blank), the FCPXML title name carries `Sub N — Speaker`, and
  // no format alters the caption body itself.
  const transcript = {
    segments: [
      {
        id: "a",
        start_ms: 5000,
        end_ms: 6000,
        raw_asr: "",
        llm_draft: null,
        text: "No speaker line",
        speaker: null,
        words: [],
      },
      {
        id: "b",
        start_ms: 3000,
        end_ms: 4000,
        raw_asr: "",
        llm_draft: null,
        text: "Blank speaker line",
        speaker: "   ",
        words: [],
      },
      {
        id: "c",
        start_ms: 1000,
        end_ms: 2000,
        raw_asr: "",
        llm_draft: null,
        text: "Hello there",
        speaker: "  Maria   Santos ",
        words: [],
      },
    ],
  };

  const edl = renderExportLocal(
    transcript as never,
    nleMedia(30) as never,
    "edl"
  );
  assert.ok(edl.includes("* FROM CLIP NAME: Maria Santos: Hello there"));
  assert.ok(edl.includes("* FROM CLIP NAME: Blank speaker line"));
  assert.ok(edl.includes("* FROM CLIP NAME: No speaker line"));
  assert.ok(!edl.includes(": : Blank speaker line"));

  const prem = renderExportLocal(
    transcript as never,
    nleMedia(30) as never,
    "premiere_xml"
  );
  assert.ok(prem.includes("<comment>Maria Santos: Hello there</comment>"));
  assert.ok(prem.includes("<comment>Blank speaker line</comment>"));

  const fcp = renderExportLocal(
    transcript as never,
    nleMedia(30) as never,
    "fcpxml"
  );
  assert.ok(fcp.includes('name="Sub 1 — Maria Santos"'));
  assert.ok(fcp.includes('name="Sub 2"'));
  assert.ok(fcp.includes('name="Sub 3"'));
  assert.ok(!fcp.includes("Maria Santos: Hello there</text>"));
});

test("renderExportLocal NLE exports fall back to 30 fps for a bogus frame rate", () => {
  const transcript = messyNleTranscript();
  const edl = renderExportLocal(transcript as never, nleMedia(0) as never, "edl");
  assert.ok(edl.includes("00:00:00:00 00:00:01:00"));
  const xml = renderExportLocal(
    transcript as never,
    nleMedia(Number.NaN) as never,
    "premiere_xml"
  );
  assert.ok(xml.includes("<timebase>30</timebase>"));
  assert.ok(!xml.includes("NaN"));
  const fcpxml = renderExportLocal(
    transcript as never,
    nleMedia(Number.NaN) as never,
    "fcpxml"
  );
  assert.ok(fcpxml.includes("FFVideoFormat2160p30"));
  assert.ok(!fcpxml.includes("NaN"));
});

test("renderExportLocal XML previews drop codepoints XML 1.0 cannot carry", () => {
  // Parity with Rust `xml_exports_drop_codepoints_xml_1_0_cannot_carry` and
  // `escape_xml_drops_codepoints_xml_cannot_carry_and_keeps_legal_ones`:
  // legacy projects, hand-edited project JSON, and ANSI-pasted control
  // characters must not make the whole FCPXML/Premiere document ill-formed.
  // `escapeXml` (Rust `escape_xml`) escapes the five metacharacters and drops
  // every code point the XML 1.0 `Char` production cannot carry, keeping
  // tab/LF/CR and all legal Unicode.
  const illformed = (s: string): string[] =>
    Array.from(s).filter((ch) => {
      if (ch === "\t" || ch === "\n" || ch === "\r") return false;
      const u = ch.codePointAt(0) ?? 0;
      const inRange =
        (u >= 0x20 && u <= 0xd7ff) ||
        (u >= 0xe000 && u <= 0xfffd) ||
        (u >= 0x10000 && u <= 0x10ffff);
      const noncharacter = (u & 0xfffe) === 0xfffe || (u >= 0xfdd0 && u <= 0xfdef);
      return !inRange || noncharacter;
    });

  const hostile = {
    segments: [
      {
        id: "a",
        start_ms: 0,
        end_ms: 2_000,
        raw_asr: "",
        llm_draft: null,
        text: "a & b\u{0}line\u{1b}[31mred\u{7}\ttail",
        speaker: "A\u{1b}B",
        words: [],
      },
    ],
  };

  for (const fmt of ["fcpxml", "premiere_xml"] as const) {
    const out = renderExportLocal(hostile as never, nleMedia(30) as never, fmt);
    assert.deepStrictEqual(
      illformed(out),
      [],
      `${fmt} preview carries XML-illformed codepoints`
    );
  }

  const fcp = renderExportLocal(hostile as never, nleMedia(30) as never, "fcpxml");
  assert.ok(fcp.includes('name="Sub 1 — AB"'));
  assert.ok(fcp.includes("a &amp; b"));
  assert.ok(fcp.includes("\ttail"));
  const prem = renderExportLocal(
    hostile as never,
    nleMedia(30) as never,
    "premiere_xml"
  );
  assert.ok(prem.includes("AB: a &amp; b"));
});

test("renderExportLocal NLE exports are NTSC-aware at 29.97 fps", () => {
  // Parity with Rust `export_premiere_xml` / `export_fcpxml` / `export_edl`
  // on pull-down media: the rate element declares NTSC, frame indices round
  // at the exact 29.97 rate, and the FCPXML frame duration uses 1001
  // semantics. Truncating at a rounded 30 fps used to drift markers by up to
  // ~108 frames (3.6 s) per hour on real 29.97 footage.
  const hourTranscript = {
    segments: [
      {
        id: "a",
        start_ms: 3_599_000,
        end_ms: 3_600_000,
        raw_asr: "",
        llm_draft: null,
        text: "Last words of the hour",
        speaker: null,
        words: [],
      },
    ],
  };
  const prem = renderExportLocal(
    hourTranscript as never,
    nleMedia(29.97, 3_600_000) as never,
    "premiere_xml"
  );
  assert.ok(prem.includes("<timebase>30</timebase><ntsc>TRUE</ntsc>"));
  // 3 599 000 ms x 29.97 = 107 862.03 -> 107 862; 3 600 000 ms -> 107 892.
  // A truncate-at-30 computation would have written 107 970 / 108 000.
  assert.ok(prem.includes("<in>107862</in>"));
  assert.ok(prem.includes("<out>107892</out>"));
  assert.ok(prem.includes("<duration>107892</duration>"));

  const fcp = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(29.97) as never,
    "fcpxml"
  );
  assert.ok(fcp.includes('frameDuration="1001/30000s"'));
  assert.ok(fcp.includes('name="FFVideoFormat2160p30"'));

  // EDL frames round at 29.97 but the timecode stays labelled at the nominal
  // 30: the 1250 ms cue is 37.46 frames -> 37 -> 00:00:01:07, and the 4500 ms
  // cue is 134.87 -> 135 -> 00:00:04:15.
  const edl = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(29.97) as never,
    "edl"
  );
  assert.ok(edl.includes("002  AX       V     C        00:00:01:07 00:00:04:15"));
});

test("renderExportLocal NLE exports do not mistake whole-number rates for NTSC pull-down", () => {
  // Regression, parity with Rust `whole_number_rates_are_not_mistaken_for_ntsc_pull_down`:
  // the ±0.05 tolerance window swallowed true 24.000/30.000 fps media (0.024/0.03
  // from the pull-down spellings) and stamped a 0.1%-wrong 1001 frame grid and
  // `<ntsc>TRUE</ntsc>` onto footage that has no pull-down.
  const fcp24 = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(24.0) as never,
    "fcpxml"
  );
  assert.ok(fcp24.includes('frameDuration="1/24s"'));
  const prem24 = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(24.0) as never,
    "premiere_xml"
  );
  assert.ok(prem24.includes("<timebase>24</timebase><ntsc>FALSE</ntsc>"));

  const fcp30 = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(30.0) as never,
    "fcpxml"
  );
  assert.ok(fcp30.includes('frameDuration="1/30s"'));
  const prem30 = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(30.0) as never,
    "premiere_xml"
  );
  assert.ok(prem30.includes("<timebase>30</timebase><ntsc>FALSE</ntsc>"));

  // The exact pull-down spellings probes report (24000/1001, 30000/1001) stay NTSC.
  const fcpPd = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(24000 / 1001) as never,
    "fcpxml"
  );
  assert.ok(fcpPd.includes('frameDuration="1001/24000s"'));
  const premPd = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(30000 / 1001) as never,
    "premiere_xml"
  );
  assert.ok(premPd.includes("<timebase>30</timebase><ntsc>TRUE</ntsc>"));
});

test("renderExportLocal NLE exports honor sub-24 fps media instead of clamping to 24", () => {
  // A 15 fps screen recording is timecoded at its true rate everywhere, the
  // way the desktop engine does: the web exports used to clamp to 24 fps and
  // mislabel every timecode and format resource.
  const edl = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(15) as never,
    "edl"
  );
  // 1250 ms x 15 = 18.75 -> 19 frames -> 00:00:01:04 at the 15 fps label;
  // 4500 ms -> 67.5 -> 68 -> 00:00:04:08.
  assert.ok(edl.includes("002  AX       V     C        00:00:01:04 00:00:04:08"));
  const prem = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(15) as never,
    "premiere_xml"
  );
  assert.ok(prem.includes("<timebase>15</timebase><ntsc>FALSE</ntsc>"));
  const fcp = renderExportLocal(
    messyNleTranscript() as never,
    nleMedia(15) as never,
    "fcpxml"
  );
  assert.ok(fcp.includes('name="FFVideoFormat2160p15"'));
  assert.ok(fcp.includes('frameDuration="1/15s"'));
});

test("renderExportLocal fcpxml keeps the media's own dimensions", () => {
  // Parity with Rust `media_dims_and_fps`: a 1280x720 clip declares its own
  // size — the export used to blow every sub-1080p clip up to 1920x1080.
  const media = { ...nleMedia(30), width: 1280, height: 720 };
  const fcp = renderExportLocal(
    messyNleTranscript() as never,
    media as never,
    "fcpxml"
  );
  assert.ok(fcp.includes('width="1280" height="720"'));
  assert.ok(fcp.includes('name="FFVideoFormat720p30"'));
});

test("renderExportLocal txt emits timecoded chronological lines and skips empty cues", () => {
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 1250,
        end_ms: 4500,
        raw_asr: "",
        llm_draft: null,
        text: "Main line",
        speaker: null,
        words: [],
      },
      {
        id: "s2",
        start_ms: 0,
        end_ms: 1000,
        raw_asr: "",
        llm_draft: null,
        text: "Intro\r\nline here",
        speaker: null,
        words: [],
      },
      {
        id: "s3",
        start_ms: 5000,
        end_ms: 6000,
        raw_asr: "",
        llm_draft: null,
        text: "   \r\n ",
        speaker: null,
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 6000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const txt = renderExportLocal(transcript as never, media as never, "txt");
  // Chronological order, empty cue skipped, embedded newlines collapsed.
  assert.equal(txt, "[00:00:00] Intro line here\n[00:00:01] Main line\n");
});

test("renderExportLocal txt keeps speaker labels with the Rust parity shape", () => {
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 0,
        end_ms: 1000,
        raw_asr: "",
        llm_draft: null,
        text: "Hello everyone",
        speaker: "  Guest   Host ",
        words: [],
      },
      {
        id: "s2",
        start_ms: 2000,
        end_ms: 2500,
        raw_asr: "",
        llm_draft: null,
        text: "Blank label",
        speaker: "   \t ",
        words: [],
      },
      {
        id: "s3",
        start_ms: 3000,
        end_ms: 3500,
        raw_asr: "",
        llm_draft: null,
        text: "No label",
        speaker: null,
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 6000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const txt = renderExportLocal(transcript as never, media as never, "txt");
  // Multi-word speaker collapses onto one label; blank and missing speakers
  // export without one, never as a dangling `: `.
  assert.equal(
    txt,
    "[00:00:00] Guest Host: Hello everyone\n[00:00:02] Blank label\n[00:00:03] No label\n"
  );
});

test("renderExportLocal vtt emits WEBVTT header, sorts cues, guards zero-length, skips empty", () => {
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 1250,
        end_ms: 4500,
        raw_asr: "",
        llm_draft: null,
        text: "Main line",
        speaker: null,
        words: [],
      },
      {
        id: "s2",
        start_ms: 0,
        end_ms: 1000,
        raw_asr: "",
        llm_draft: null,
        text: "Intro\r\nline here",
        speaker: null,
        words: [],
      },
      {
        id: "s3",
        start_ms: 5000,
        end_ms: 5000,
        raw_asr: "",
        llm_draft: null,
        text: "Zero-length cue",
        speaker: null,
        words: [],
      },
      {
        id: "s4",
        start_ms: 6000,
        end_ms: 7000,
        raw_asr: "",
        llm_draft: null,
        text: "   \r\n ",
        speaker: null,
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 7000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const vtt = renderExportLocal(transcript as never, media as never, "vtt");
  // WEBVTT header, chronological order, dot-millisecond timestamps, empty
  // cue skipped, zero-length end bumped by 1 ms, no SRT cue numbers.
  assert.equal(
    vtt,
    "WEBVTT\n\n" +
      "00:00:00.000 --> 00:00:01.000\nIntro\nline here\n\n" +
      "00:00:01.250 --> 00:00:04.500\nMain line\n\n" +
      "00:00:05.000 --> 00:00:05.001\nZero-length cue\n\n"
  );
});

test("renderExportLocal vtt emits language header for safe BCP-47 locales only", () => {
  const base = {
    segments: [
      {
        id: "s1",
        start_ms: 0,
        end_ms: 1000,
        raw_asr: "",
        llm_draft: null,
        text: "Hello",
        speaker: null,
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 1000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const render = (locale?: string): string =>
    renderExportLocal(
      { ...base, locale } as never,
      media as never,
      "vtt"
    );
  // Well-formed regional locale -> `language:` header annotation.
  assert.ok(render("en-US").startsWith("WEBVTT\nlanguage:en-US\n\n"));
  assert.ok(render("vi-VN").startsWith("WEBVTT\nlanguage:vi-VN\n\n"));
  // Missing/empty/unsafe locales fall back to a plain WEBVTT header so the
  // header line can never be corrupted by arbitrary metadata.
  assert.ok(render().startsWith("WEBVTT\n\n"));
  assert.ok(render("").startsWith("WEBVTT\n\n"));
  assert.ok(render("e").startsWith("WEBVTT\n\n"));
  assert.ok(render("-US").startsWith("WEBVTT\n\n"));
  assert.ok(render("en\nINJECT: yes").startsWith("WEBVTT\n\n"));
  // A whitespace-padded locale is trimmed before the check and emitted
  // trimmed, mirroring Rust `export_webvtt` so the desktop file and this
  // previewer never disagree on the header line.
  assert.ok(render(" en-US ").startsWith("WEBVTT\nlanguage:en-US\n\n"));
  assert.ok(render("\tvi\n").startsWith("WEBVTT\nlanguage:vi\n\n"));
  assert.ok(render("   ").startsWith("WEBVTT\n\n"));
});

test("renderExportLocal vtt emits <v Speaker> voice spans for safe speakers only", () => {
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 0,
        end_ms: 1000,
        raw_asr: "",
        llm_draft: null,
        text: "Spaced name",
        speaker: "  Alice  ",
        words: [],
      },
      {
        id: "s2",
        start_ms: 1000,
        end_ms: 2000,
        raw_asr: "",
        llm_draft: null,
        text: "Markup name",
        speaker: "A<B>",
        words: [],
      },
      {
        id: "s3",
        start_ms: 2000,
        end_ms: 3000,
        raw_asr: "",
        llm_draft: null,
        text: "Blank name",
        speaker: "   ",
        words: [],
      },
      {
        id: "s4",
        start_ms: 3000,
        end_ms: 4000,
        raw_asr: "",
        llm_draft: null,
        text: "first\r\nsecond",
        speaker: "Host",
        words: [],
      },
      {
        // U+0085 (NEL) is a C1 control char. Rust `char::is_control()` covers
        // U+0080–U+009F, so `safe_vtt_voice` drops this voice span; the shared
        // `isSafeVoiceSpanName` rule must drop it too or the preview would show
        // a `<v>` span the Rust file writer never emits.
        id: "s5",
        start_ms: 4000,
        end_ms: 5000,
        raw_asr: "",
        llm_draft: null,
        text: "C1 speaker",
        speaker: "nel\u0085name",
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 5000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const vtt = renderExportLocal(transcript as never, media as never, "vtt");
  // Safe speakers become `<v Name>` spans on the cue's first line only
  // (whitespace trimmed); unsafe speakers are dropped, never embedded.
  assert.ok(vtt.includes("00:00:00.000 --> 00:00:01.000\n<v Alice>Spaced name\n\n"));
  assert.ok(vtt.includes("00:00:01.000 --> 00:00:02.000\nMarkup name\n\n"));
  assert.ok(vtt.includes("00:00:02.000 --> 00:00:03.000\nBlank name\n\n"));
  assert.ok(
    vtt.includes("00:00:03.000 --> 00:00:04.000\n<v Host>first\nsecond\n\n")
  );
  // The C1 speaker is dropped like any other unsafe name: the cue text renders
  // bare, with no `<v>` span and no embedded control character.
  assert.ok(vtt.includes("00:00:04.000 --> 00:00:05.000\nC1 speaker\n\n"));
  assert.ok(!vtt.includes("A<B>"));
  assert.ok(!vtt.includes("nel\u0085name"));
  assert.equal([...vtt.matchAll(/<v /g)].length, 2);
});

test("vtt export/import round-trips speaker labels via <v> voice spans", () => {
  const transcript = {
    locale: "en-US",
    segments: [
      {
        id: "s1",
        start_ms: 0,
        end_ms: 1500,
        raw_asr: "",
        llm_draft: null,
        text: "Welcome back to the channel.",
        speaker: "Host",
        words: [],
      },
      {
        id: "s2",
        start_ms: 1500,
        end_ms: 3000,
        raw_asr: "",
        llm_draft: null,
        text: "Thanks for having me.",
        speaker: "Guest Co-host",
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 3000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const vtt = renderExportLocal(transcript as never, media as never, "vtt");
  const parsed = parseSubtitleImport(vtt);
  assert.equal(parsed.ok, true);
  assert.equal(parsed.format, "vtt");
  assert.deepEqual(
    parsed.cues.map((c) => c.speaker),
    ["Host", "Guest Co-host"]
  );
  assert.deepEqual(
    parsed.cues.map((c) => c.text),
    ["Welcome back to the channel.", "Thanks for having me."]
  );
});

test("renderExportLocal csv emits BOM, header, sorted RFC 4180 rows, guards zero-length", () => {
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 1250,
        end_ms: 4500,
        raw_asr: "",
        llm_draft: null,
        text: "Main, \"quoted\" line",
        speaker: "Host",
        words: [],
      },
      {
        id: "s2",
        start_ms: 0,
        end_ms: 1000,
        raw_asr: "",
        llm_draft: null,
        text: "Intro\r\nline",
        speaker: "  ",
        words: [],
      },
      {
        id: "s3",
        start_ms: 5000,
        end_ms: 5000,
        raw_asr: "",
        llm_draft: null,
        text: "Zero-length cue",
        speaker: null,
        words: [],
      },
      {
        id: "s4",
        start_ms: 6000,
        end_ms: 7000,
        raw_asr: "",
        llm_draft: null,
        text: "   \r\n ",
        speaker: null,
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 7000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const csv = renderExportLocal(transcript as never, media as never, "csv");
  // UTF-8 BOM + header, chronological order, empty cue skipped,
  // quoted field with doubled quotes + embedded newline, zero-length
  // end bumped by 1 ms, blank trimmed speaker stays empty.
  assert.equal(
    csv,
    "\u{feff}index,start_ms,end_ms,start_timecode,end_timecode,speaker,text\n" +
      "1,0,1000,00:00:00.000,00:00:01.000,,\"Intro\nline\"\n" +
      "2,1250,4500,00:00:01.250,00:00:04.500,Host,\"Main, \"\"quoted\"\" line\"\n" +
      "3,5000,5001,00:00:05.000,00:00:05.001,,Zero-length cue\n"
  );
});

test("renderExportLocal csv neutralizes spreadsheet formula-injection cells", () => {
  const transcript = {
    segments: [
      {
        id: "s1",
        start_ms: 1250,
        end_ms: 4500,
        raw_asr: "",
        llm_draft: null,
        // `=HYPERLINK(...)` payload with commas + quotes: guarded inside RFC 4180 quotes.
        text: '=HYPERLINK("http://evil","click")',
        speaker: "@admin",
        words: [],
      },
      {
        id: "s2",
        start_ms: 5000,
        end_ms: 6000,
        raw_asr: "",
        llm_draft: null,
        // Line-trimmed `-` prefix is still a formula shape.
        text: "  - and then we shipped",
        speaker: null,
        words: [],
      },
      {
        id: "s3",
        start_ms: 7000,
        end_ms: 8000,
        raw_asr: "",
        llm_draft: null,
        text: "safe text stays untouched",
        speaker: "Host",
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 8000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const csv = renderExportLocal(transcript as never, media as never, "csv");
  // `'` guard on the `=`/`@` cells, RFC 4180 quotes with doubled inner quotes,
  // trimmed dash cell guarded, ordinary text untouched (parity with Rust
  // export-engine `csv_neutralizes_formula_injection_cells`).
  assert.equal(
    csv,
    "\u{feff}index,start_ms,end_ms,start_timecode,end_timecode,speaker,text\n" +
      '1,1250,4500,00:00:01.250,00:00:04.500,\'@admin,"\'=HYPERLINK(""http://evil"",""click"")"\n' +
      '2,5000,6000,00:00:05.000,00:00:06.000,,\'- and then we shipped\n' +
      "3,7000,8000,00:00:07.000,00:00:08.000,Host,safe text stays untouched\n"
  );
});

test("renderExportLocal json emits versioned cues, sorts chronologically, guards zero-length", () => {
  const transcript = {
    locale: "en-US",
    segments: [
      {
        id: "s1",
        start_ms: 1250,
        end_ms: 4500,
        raw_asr: "",
        llm_draft: null,
        text: "Main \"quoted\" line",
        speaker: " Host ",
        words: [
          { word: "Main", start_ms: 1250, end_ms: 1600, confidence: 0.99 },
          { word: "\"quoted\"", start_ms: 1600, end_ms: 2100, confidence: 0.97 },
          { word: "line", start_ms: 2100, end_ms: 2500, confidence: 0.95 },
        ],
      },
      {
        id: "s2",
        start_ms: 0,
        end_ms: 1000,
        raw_asr: "",
        llm_draft: null,
        text: "Intro\r\nline",
        speaker: "  ",
        words: [],
      },
      {
        id: "s3",
        start_ms: 5000,
        end_ms: 5000,
        raw_asr: "",
        llm_draft: null,
        text: "Zero-length cue",
        speaker: null,
        words: [],
      },
      {
        id: "s4",
        start_ms: 6000,
        end_ms: 7000,
        raw_asr: "",
        llm_draft: null,
        text: "   \r\n ",
        speaker: null,
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 7000,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const json = renderExportLocal(transcript as never, media as never, "json");
  // Parity with Rust `export_json`: pretty-printed, trailing newline,
  // chronological order, empty cue skipped, zero-length end bumped by 1 ms,
  // speaker trimmed, embedded newlines collapsed to LF, and word-level
  // timestamps passed through verbatim (empty array when the cue has none).
  const expected = {
    version: 1,
    locale: "en-US",
    cues: [
      {
        index: 1,
        start_ms: 0,
        end_ms: 1000,
        start_timecode: "00:00:00.000",
        end_timecode: "00:00:01.000",
        speaker: "",
        text: "Intro\nline",
        words: [],
      },
      {
        index: 2,
        start_ms: 1250,
        end_ms: 4500,
        start_timecode: "00:00:01.250",
        end_timecode: "00:00:04.500",
        speaker: "Host",
        text: "Main \"quoted\" line",
        words: [
          { word: "Main", start_ms: 1250, end_ms: 1600, confidence: 0.99 },
          {
            word: "\"quoted\"",
            start_ms: 1600,
            end_ms: 2100,
            confidence: 0.97,
          },
          { word: "line", start_ms: 2100, end_ms: 2500, confidence: 0.95 },
        ],
      },
      {
        index: 3,
        start_ms: 5000,
        end_ms: 5001,
        start_timecode: "00:00:05.000",
        end_timecode: "00:00:05.001",
        speaker: "",
        text: "Zero-length cue",
        words: [],
      },
    ],
  };
  assert.equal(json, `${JSON.stringify(expected, null, 2)}\n`);
});

test("subtitleStyleBinding maps settings onto the Rust DTO", () => {
  const dto = subtitleStyleBinding({
    fontName: "Inter",
    fontSize: 64,
    primaryColor: "#FFFFFF",
    outlineColor: "#000000",
    bold: true,
    outlineWidth: 3,
    shadow: 1,
    marginV: 48,
  });
  assert.deepEqual(dto, {
    font_name: "Inter",
    font_size: 64,
    primary_color: "#FFFFFF",
    outline_color: "#000000",
    bold: true,
    outline: 3,
    shadow: 1,
    margin_v: 48,
  });
});

test("splitTranscriptSegment halves text, raw ASR, word timings, and duration at the midpoint", () => {
  const seg = {
    id: "seg-1",
    start_ms: 1000,
    end_ms: 3000,
    raw_asr: "clawed code is fun",
    llm_draft: "Claude Code is fun",
    text: "Claude Code is super fun",
    speaker: "Host",
    words: [
      { word: "Claude", start_ms: 1000, end_ms: 1400, confidence: 0.9 },
      { word: "Code", start_ms: 1400, end_ms: 1800, confidence: 0.9 },
      { word: "is", start_ms: 1800, end_ms: 2100, confidence: 0.8 },
      { word: "super", start_ms: 2100, end_ms: 2500, confidence: 0.8 },
      { word: "fun", start_ms: 2500, end_ms: 3000, confidence: 0.9 },
    ],
  };

  const parts = splitTranscriptSegment(seg, "seg-2");
  assert.ok(parts);
  assert.equal(parts.left.text, "Claude Code");
  assert.equal(parts.right.text, "is super fun");
  assert.equal(parts.left.raw_asr, "clawed code");
  assert.equal(parts.right.raw_asr, "is fun");
  // Timing splits at the segment midpoint; left keeps speaker, right gets a fresh id and no LLM draft.
  assert.equal(parts.left.start_ms, 1000);
  assert.equal(parts.left.end_ms, 2000);
  assert.equal(parts.right.start_ms, 2000);
  assert.equal(parts.right.end_ms, 3000);
  assert.equal(parts.left.speaker, "Host");
  assert.equal(parts.right.id, "seg-2");
  assert.equal(parts.right.llm_draft, null);
  // Word timings redistribute by the time midpoint (2000 ms), not the word midpoint.
  assert.deepEqual(
    parts.left.words.map((w) => w.word),
    ["Claude", "Code", "is"]
  );
  assert.deepEqual(
    parts.right.words.map((w) => w.word),
    ["super", "fun"]
  );

  // Single-word lines cannot be split.
  assert.equal(
    splitTranscriptSegment({ ...seg, text: "Hello", raw_asr: "hello" }, "x"),
    null
  );
  assert.equal(
    splitTranscriptSegment({ ...seg, text: "", raw_asr: "" }, "x"),
    null
  );
});

test("splitTranscriptSegmentAtMs cuts on the word boundary after the playhead", () => {
  const seg = {
    id: "seg-1",
    start_ms: 1000,
    end_ms: 3000,
    raw_asr: "clawed code is fun",
    llm_draft: "Claude Code is fun",
    text: "Claude Code is super fun",
    speaker: "Host",
    words: [
      { word: "Claude", start_ms: 1000, end_ms: 1400, confidence: 0.9 },
      { word: "Code", start_ms: 1400, end_ms: 1800, confidence: 0.9 },
      { word: "is", start_ms: 1800, end_ms: 2100, confidence: 0.8 },
      { word: "super", start_ms: 2100, end_ms: 2500, confidence: 0.8 },
      { word: "fun", start_ms: 2500, end_ms: 3000, confidence: 0.9 },
    ],
  };

  // Playhead mid-way through "is": the cut lands on "super" (2100 ms), so the left
  // half keeps everything spoken before the playhead.
  const parts = splitTranscriptSegmentAtMs(seg, "seg-2", 1950);
  assert.ok(parts);
  assert.equal(parts.left.text, "Claude Code is");
  assert.equal(parts.right.text, "super fun");
  assert.equal(parts.left.end_ms, 2100);
  assert.equal(parts.right.start_ms, 2100);
  assert.equal(parts.right.id, "seg-2");
  assert.equal(parts.right.llm_draft, null);
  assert.deepEqual(
    parts.left.words.map((w) => w.word),
    ["Claude", "Code", "is"]
  );
  assert.deepEqual(
    parts.right.words.map((w) => w.word),
    ["super", "fun"]
  );
  // Raw ASR splits on the same word index even though it has fewer words.
  assert.equal(parts.left.raw_asr, "clawed code is");
  assert.equal(parts.right.raw_asr, "fun");

  // Rejected: playhead outside the cue, or the boundary would leave a side empty.
  assert.equal(splitTranscriptSegmentAtMs(seg, "x", 1000), null);
  assert.equal(splitTranscriptSegmentAtMs(seg, "x", 3000), null);
  assert.equal(splitTranscriptSegmentAtMs(seg, "x", 900), null);
  // All words already started (tail gap) and only the first word precedes it:
  // no strictly interior boundary → null so the caller can fall back to midpoint.
  assert.equal(splitTranscriptSegmentAtMs(seg, "x", 2600), null);
  // Earliest interior boundary: playhead inside the first word cuts right after it.
  const early = splitTranscriptSegmentAtMs(seg, "x", 1200);
  assert.ok(early);
  assert.equal(early.left.text, "Claude");
  assert.equal(early.right.text, "Code is super fun");
  assert.equal(early.left.end_ms, 1400);
  // Single-word lines and lines without word timings cannot be playhead-split.
  assert.equal(
    splitTranscriptSegmentAtMs(
      { ...seg, text: "Hello", raw_asr: "hello", words: [] },
      "x",
      2000
    ),
    null
  );
  assert.equal(
    splitTranscriptSegmentAtMs({ ...seg, words: [] }, "x", 2000),
    null
  );
  // Non-finite playhead times are rejected.
  assert.equal(splitTranscriptSegmentAtMs(seg, "x", Number.NaN), null);
});

test("mergeTranscriptSegments joins text, raw ASR, timings, and LLM draft semantics", () => {
  const cur = {
    id: "seg-1",
    start_ms: 0,
    end_ms: 2000,
    raw_asr: "xin chao",
    llm_draft: null,
    text: "Xin chào",
    speaker: "Host",
    words: [{ word: "Xin", start_ms: 0, end_ms: 800, confidence: 0.98 }],
  };
  const nxt = {
    id: "seg-2",
    start_ms: 2000,
    end_ms: 4000,
    raw_asr: "ban co khoe khong",
    llm_draft: "Bạn có khỏe không?",
    text: "Bạn có khỏe không?",
    speaker: null,
    words: [{ word: "khỏe", start_ms: 2400, end_ms: 3000, confidence: 0.9 }],
  };

  const merged = mergeTranscriptSegments(cur, nxt);
  assert.equal(merged.id, "seg-1");
  assert.equal(merged.start_ms, 0);
  assert.equal(merged.end_ms, 4000);
  assert.equal(merged.text, "Xin chào Bạn có khỏe không?");
  assert.equal(merged.raw_asr, "xin chao ban co khoe khong");
  // An LLM draft survives whenever either side has one, preferring each side's draft.
  assert.equal(merged.llm_draft, "Xin chào Bạn có khỏe không?");
  assert.equal(merged.speaker, "Host");
  assert.deepEqual(
    merged.words.map((w) => w.word),
    ["Xin", "khỏe"]
  );

  // Without any LLM drafts, the merged draft stays null.
  const noDraft = mergeTranscriptSegments(
    { ...cur, llm_draft: null },
    { ...nxt, llm_draft: null }
  );
  assert.equal(noDraft.llm_draft, null);
});

test("a merged cue never ends before the parts it spans", () => {
  // List-adjacent lines do not have to end later: an ASR overlap, a hand
  // edge-trim, a chip drag, or a reorder can leave the next line temporally
  // CONTAINED in the current one. The merged cue must still span both parts,
  // so its end is the later of the two ends — taking the next line's end
  // verbatim regressed the merged cue to the contained line's end: the cue's
  // tail vanished from the display and every export while the joined word
  // timings (absolute stamps) ran past the claimed end, leaving karaoke
  // highlight and beep-window narrowing reading timings the cue no longer
  // covered.
  const cur = {
    id: "seg-1",
    start_ms: 0,
    end_ms: 5000,
    raw_asr: "the quick brown fox",
    llm_draft: null,
    text: "the quick brown fox",
    speaker: "Host",
    words: [
      { word: "the", start_ms: 0, end_ms: 400, confidence: 0.9 },
      { word: "fox", start_ms: 4200, end_ms: 5000, confidence: 0.9 },
    ],
  };
  const contained = {
    id: "seg-2",
    start_ms: 1000,
    end_ms: 3000,
    raw_asr: "jumps over",
    llm_draft: null,
    text: "jumps over",
    speaker: null,
    words: [
      { word: "jumps", start_ms: 1000, end_ms: 1800, confidence: 0.9 },
      { word: "over", start_ms: 1900, end_ms: 3000, confidence: 0.9 },
    ],
  };

  const merged = mergeTranscriptSegments(cur, contained);
  assert.equal(merged.start_ms, 0);
  // The contained line ends at 3000, the kept line at 5000 — the merged cue
  // must keep the LATER end, never regress to the contained one.
  assert.equal(merged.end_ms, 5000);
  assert.equal(merged.text, "the quick brown fox jumps over");
  // Every part's word timings survive the merge, and none of them can run
  // past the merged cue's end.
  assert.deepEqual(
    merged.words.map((w) => w.word),
    ["the", "fox", "jumps", "over"]
  );
  for (const word of merged.words) {
    assert.ok(word.end_ms <= merged.end_ms, `word ${word.word} past the cue end`);
  }

  // A same-breath overlap (the next line ends later) is unchanged: the merged
  // cue still spans to the later end.
  const seam = mergeTranscriptSegments(
    { ...cur, end_ms: 2000, words: [] },
    { ...contained, start_ms: 1500, end_ms: 3000, words: [] }
  );
  assert.equal(seam.end_ms, 3000);
});

test("normalizeStudioSettings sanitizes persisted subtitle styles", () => {
  const defaults = createDefaultStudioSettings();
  assert.deepEqual(defaults.subtitleStyle.fontName, "Inter");

  const normalized = normalizeStudioSettings({
    subtitleStyle: {
      fontName: "   ",
      fontSize: 1000,
      primaryColor: "zzz",
      outlineColor: "#0a141e",
      bold: "yes",
      outlineWidth: -5,
      shadow: 99,
      marginV: 5000,
    },
  });
  assert.equal(normalized.subtitleStyle.fontName, "Inter");
  assert.equal(normalized.subtitleStyle.fontSize, 288);
  assert.equal(normalized.subtitleStyle.primaryColor, "#FFFFFF");
  assert.equal(normalized.subtitleStyle.outlineColor, "#0A141E");
  assert.equal(normalized.subtitleStyle.bold, false);
  assert.equal(normalized.subtitleStyle.outlineWidth, 0);
  assert.equal(normalized.subtitleStyle.shadow, 16);
  assert.equal(normalized.subtitleStyle.marginV, 1080);
});

test("formatTransportTimecode flips the Stage readout between SMPTE and wall clock", () => {
  // SMPTE style counts frames at the project fps.
  assert.equal(formatTransportTimecode(0, 30, "smpte"), "00:00:00:00");
  assert.equal(formatTransportTimecode(1_000, 30, "smpte"), "00:00:01:00");
  assert.equal(formatTransportTimecode(65_000, 25, "smpte"), "00:01:05:00");
  assert.equal(formatTransportTimecode(3_661_500, 24, "smpte"), "01:01:01:12");
  // Wall-clock style shows milliseconds (and hours past one hour).
  assert.equal(formatTransportTimecode(0, 30, "clock"), "00:00.000");
  assert.equal(formatTransportTimecode(65_250, 30, "clock"), "01:05.250");
  assert.equal(formatTransportTimecode(3_661_500, 30, "clock"), "01:01:01.500");
  // Negatives clamp to zero in both styles.
  assert.equal(formatTransportTimecode(-500, 30, "smpte"), "00:00:00:00");
  assert.equal(formatTransportTimecode(-500, 30, "clock"), "00:00.000");
});

test("formatSmpte counts real frames at the exact NTSC rate, not the rounded one", () => {
  // Regression: the SMPTE readout used to count frames at round(29.97)=30,
  // drifting ~108 frames (~3.6 s) per hour away from the footage's real
  // timecode and from the NTSC-aware NLE exports (parity with
  // `msToNearestExportFrame`). 60 s of 29.97 footage is frame 1798, which
  // labels at the nominal rate as 00:00:59:28 — the same frame count the
  // exported EDL/FCPXML carry for the same instant.
  assert.equal(formatSmpte(60_000, 29.97), "00:00:59:28");
  assert.equal(formatSmpte(1_000, 29.97), "00:00:00:29");
  assert.equal(formatSmpte(0, 29.97), "00:00:00:00");
  // Playhead-floor semantics: 33.4 ms sits inside frame 1 at 29.97 fps
  // (frame 1 spans 33.367..66.733 ms), never frame 2.
  assert.equal(formatSmpte(33.4, 29.97), "00:00:00:01");
  // 23.976 labels at nominal 24: one hour is frame 86313 = 00:59:56:09.
  assert.equal(formatSmpte(3_600_000, 23.976), "00:59:56:09");
  // Whole rates are unchanged by the exact-rate count.
  assert.equal(formatSmpte(1_000, 30), "00:00:01:00");
  assert.equal(formatSmpte(65_000, 25), "00:01:05:00");
  // A broken rate falls back to 30 fps instead of printing NaN frames.
  assert.equal(formatSmpte(1_000, Number.NaN), "00:00:01:00");
  assert.equal(formatSmpte(1_000, 0), "00:00:01:00");
  assert.equal(formatSmpte(1_000, -29.97), "00:00:01:00");
});

test("clampSeekMs and stepFrameSeek drive NLE arrow-key transport", () => {
  // clampSeekMs clamps to [0, duration] and rounds.
  assert.equal(clampSeekMs(-500, 60_000), 0);
  assert.equal(clampSeekMs(61_000, 60_000), 60_000);
  assert.equal(clampSeekMs(1_234.6, 60_000), 1_235);
  assert.equal(clampSeekMs(Number.NaN, 60_000), 0);
  assert.equal(clampSeekMs(100, 0), 0);

  // 30fps: ±1 frame steps land on exact frame boundaries.
  const frameMs = 1000 / 30; // 33.333ms per frame
  assert.equal(stepFrameSeek(5_000, 1, 30, 60_000), Math.round(151 * frameMs));
  assert.equal(stepFrameSeek(5_000, -1, 30, 60_000), Math.round(149 * frameMs));

  // Snaps mid-frame positions to the nearest boundary before stepping.
  const snappedFwd = stepFrameSeek(5_000 + frameMs / 4, 1, 30, 60_000);
  const snappedBack = stepFrameSeek(5_000 + frameMs / 4, -1, 30, 60_000);
  assert.equal(snappedFwd, Math.round(151 * frameMs));
  assert.equal(snappedBack, Math.round(149 * frameMs));

  // Repeated forward steps never drift beyond one frame of the frame grid.
  let pos = 0;
  for (let i = 0; i < 100; i += 1) pos = stepFrameSeek(pos, 1, 30, 60_000);
  assert.ok(Math.abs(pos - Math.round(100 * frameMs)) <= 1);

  // Clamps at both ends of the timeline.
  assert.equal(stepFrameSeek(0, -1, 30, 60_000), 0);
  assert.equal(stepFrameSeek(60_000, 1, 29.97, 60_000), 60_000);

  // 29.97fps NTSC stays frame-accurate across a second.
  const ntsc30 = stepFrameSeek(0, 30, 29.97, 60_000);
  assert.ok(Math.abs(ntsc30 - 1_000.89) <= 5);
});

test("resolveTimelineEndMs is the shared Jump-to-end / End key target", () => {
  // The end of the timeline is the media duration, rounded to whole ms.
  assert.equal(resolveTimelineEndMs(60_000), 60_000);
  assert.equal(resolveTimelineEndMs(60_000.4), 60_000);
  assert.equal(resolveTimelineEndMs(60_000.6), 60_001);

  // Never 0: an empty or not-yet-measured project still needs a seekable
  // position, otherwise "Jump to end" would silently mean "jump to start".
  assert.equal(resolveTimelineEndMs(0), 1);
  assert.equal(resolveTimelineEndMs(-500), 1);

  // A non-finite duration must not poison the playhead with NaN.
  assert.equal(resolveTimelineEndMs(Number.NaN), 1);
  assert.equal(resolveTimelineEndMs(Number.POSITIVE_INFINITY), 1);

  // The result is always a legal `clampSeekMs` target for any duration, so the
  // seek can never land outside the playable range.
  for (const dur of [0, 1, 240, 59_940, 3_600_000]) {
    const end = resolveTimelineEndMs(dur);
    assert.ok(Number.isInteger(end));
    assert.ok(end >= 1);
    assert.ok(end <= Math.max(1, dur) + 1);
  }
});

test("pageSeekMs drives PageUp/PageDown transport at 5% of duration", () => {
  // Default step is 5% of the timeline duration (60s clip -> 3s page).
  assert.equal(pageSeekMs(10_000, 1, 60_000), 13_000);
  assert.equal(pageSeekMs(10_000, -1, 60_000), 7_000);

  // Clamps at both ends of the timeline.
  assert.equal(pageSeekMs(60_000, 1, 60_000), 60_000);
  assert.equal(pageSeekMs(1_000, -1, 60_000), 0);

  // 1s floor keeps tiny clips steppable (5% of 2s would be only 100ms).
  assert.equal(pageSeekMs(500, 1, 2_000), 1_500);
  assert.equal(pageSeekMs(300, -1, 2_000), 0);

  // Explicit step overrides the 5% default but still respects the floor.
  assert.equal(pageSeekMs(5_000, 1, 600_000, 10_000), 15_000);
  assert.equal(pageSeekMs(5_000, 1, 600_000, 100), 6_000);
});

test("advancePlayheadMs parks at the end, or wraps seamlessly when looping", () => {
  // Mid-timeline playback just advances by the delta.
  assert.equal(advancePlayheadMs(10_000, 1_000, 60_000, false), 11_000);
  assert.equal(advancePlayheadMs(10_000, 1_000, 60_000, true), 11_000);

  // Landing exactly on the end parks (no loop) so the transport can stop.
  assert.equal(advancePlayheadMs(59_000, 1_000, 60_000, false), 60_000);

  // Overshooting the end wraps, keeping the remainder for a seamless loop.
  assert.equal(advancePlayheadMs(59_500, 1_000, 60_000, true), 500);
  assert.equal(advancePlayheadMs(58_000, 2_000, 60_000, true), 0);

  // Negative deltas are ignored (playhead never rewinds via playback).
  assert.equal(advancePlayheadMs(10_000, -5_000, 60_000, true), 10_000);

  // Degenerate durations clamp to a 1ms timeline instead of dividing by zero.
  assert.equal(advancePlayheadMs(0, 50, 0, true), 0);
  assert.equal(advancePlayheadMs(0, 50, 0, false), 1);
});

test("dedupeTranscriptSegments removes consecutive duplicates but keeps distinct and non-adjacent repeats", () => {
  const seg = (id: string, start: number, text: string): TranscriptSegment => ({
    id,
    start_ms: start,
    end_ms: start + 1000,
    raw_asr: `raw ${id}`,
    llm_draft: null,
    text,
    speaker: "Host",
    words: [],
  });
  const segments = [
    seg("a", 0, "welcome back"),
    seg("b", 1000, "  WELCOME   back  "), // case/whitespace-insensitive match -> dup
    seg("c", 2000, "yeah."),
    seg("d", 3000, "yeah."), // ASR stutter repeat
    seg("e", 4000, "yeah."), // ...and again back-to-back
    seg("f", 5000, "   "), // blank placeholder row survives
    seg("g", 6000, "yeah."), // non-adjacent refrain stays (blank baseline reset)
  ];

  const result = dedupeTranscriptSegments(segments);
  assert.deepEqual(result.removedIds, ["b", "d", "e"]);
  assert.deepEqual(result.segments.map((s) => s.id), ["a", "c", "f", "g"]);
  assert.equal(countConsecutiveDuplicateLines(segments), 3);
  assert.equal(countConsecutiveDuplicateLines(result.segments), 0);

  // The source array is never mutated.
  assert.equal(segments.length, 7);

  // Punctuation still distinguishes lines: only whitespace/case fold together.
  const punct = dedupeTranscriptSegments([
    seg("a", 0, "stop!"),
    seg("b", 1000, "stop"),
  ]);
  assert.deepEqual(punct.removedIds, []);

  // A run of three identical lines keeps exactly the first occurrence.
  const triple = dedupeTranscriptSegments([
    seg("a", 0, "ok"),
    seg("b", 1000, "ok"),
    seg("c", 2000, "ok"),
  ]);
  assert.deepEqual(triple.segments.map((s) => s.id), ["a"]);
  assert.deepEqual(triple.removedIds, ["b", "c"]);

  // Empty input is a safe no-op.
  const empty = dedupeTranscriptSegments([]);
  assert.deepEqual(empty.segments, []);
  assert.deepEqual(empty.removedIds, []);
});

test("capitalizeLineText capitalizes only the first ASCII letter, safely", () => {
  // Plain lowercase line.
  assert.equal(capitalizeLineText("welcome back"), "Welcome back");
  // Already capitalized: untouched, including mid-line lowercase words.
  assert.equal(capitalizeLineText("Hello world"), "Hello world");
  assert.equal(capitalizeLineText("iPhone is great"), "iPhone is great");
  assert.equal(capitalizeLineText("eBay listings"), "eBay listings");
  // camelCase guard only looks at the very first two letters.
  assert.equal(capitalizeLineText("icloud sync"), "Icloud sync");
  // Leading quotes / dashes / brackets still hit the first real letter.
  assert.equal(capitalizeLineText('"hello there"'), '"Hello there"');
  assert.equal(capitalizeLineText("— hello there"), "— Hello there");
  assert.equal(capitalizeLineText("[music] plays"), "[Music] plays");
  // ALL-CAPS lines are already capitalized.
  assert.equal(capitalizeLineText("SUBTITLES"), "SUBTITLES");
  // Non-ASCII / digit / empty lines are never touched.
  assert.equal(capitalizeLineText("1080p footage"), "1080p footage");
  assert.equal(capitalizeLineText("5k clip"), "5k clip");
  assert.equal(capitalizeLineText(""), "");
  assert.equal(capitalizeLineText("..."), "...");
  // Mid-line and proper nouns are untouched by design.
  assert.equal(capitalizeLineText("i met john in hanoi"), "I met john in hanoi");
});

test("capitalizeLineText never capitalizes a non-word-start letter mid-word", () => {
  // Regression: the scan used to skip every non-[a-zA-Z0-9] character —
  // including accented letters that *open* a word — and capitalize the first
  // ASCII letter it found, corrupting the word ("éclair" → "éClair"). The
  // first real letter is now capitalized in place, matching the Rust fixer's
  // `first.to_uppercase()`.
  assert.equal(capitalizeLineText("éclair"), "Éclair");
  assert.equal(capitalizeLineText("über morgen"), "Über morgen");
  assert.equal(capitalizeLineText("«école» est belle"), "«École» est belle");
  // Vietnamese: the stroke-d is a letter like any other.
  assert.equal(capitalizeLineText("đi đâu đó"), "Đi đâu đó");
  assert.equal(capitalizeLineText("ôI grave"), "ÔI grave");
  // An already-capitalized non-ASCII letter is untouched (uppercase maps to
  // itself), and caseless scripts stay byte-identical.
  assert.equal(capitalizeLineText("Éclair"), "Éclair");
  assert.equal(capitalizeLineText("日本語の字幕"), "日本語の字幕");
  // Astral letters are scanned code-point-wise, not as broken surrogate halves:
  // Deseret 𐐨 (U+10428) capitalizes to 𐐀 (U+10400) exactly like Rust's
  // `first.to_uppercase()`, and a caseless astral letter (mathematical 𝐚,
  // U+1D41A — unmapped in both engines) stays byte-identical.
  assert.equal(capitalizeLineText("\u{10428}ello"), "\u{10400}ello");
  assert.equal(capitalizeLineText("\u{1D41A}ello"), "\u{1D41A}ello");
  // A multi-code-unit uppercase (ß → SS) still lands on the true first letter.
  assert.equal(capitalizeLineText("ßtraße"), "SStraße");
  // Emoji / symbol / punctuation openings still reach the first real letter.
  assert.equal(capitalizeLineText("🎉 hello"), "🎉 Hello");
  assert.equal(capitalizeLineText("[music] plays"), "[Music] plays");
  // A line with no letter at all is never touched.
  assert.equal(capitalizeLineText("🎉🎉🎉"), "🎉🎉🎉");
  assert.equal(capitalizeLineText("123 ..."), "123 ...");
  // The badge count agrees: accented-first lines are now fixable, CJK is not.
  const seg = (id: string, text: string): TranscriptSegment => ({
    id,
    start_ms: 0,
    end_ms: 1000,
    raw_asr: "raw",
    llm_draft: null,
    text,
    speaker: null,
    words: [],
  });
  const lines = [seg("a", "éclair"), seg("b", "日本語"), seg("c", "hello")];
  assert.deepEqual(countCapitalizableLines(lines), 2);
  const result = capitalizeTranscriptSegments(lines);
  assert.deepEqual(result.changedIds, ["a", "c"]);
  assert.deepEqual(
    result.segments.map((s) => s.text),
    ["Éclair", "日本語", "Hello"]
  );
  // Re-running the fix is a no-op on the cleaned lines.
  assert.equal(countCapitalizableLines(result.segments), 0);
});

test("capitalizeTranscriptSegments rewrites only lowercase-first lines and reports them", () => {
  const seg = (id: string, start: number, text: string): TranscriptSegment => ({
    id,
    start_ms: start,
    end_ms: start + 1000,
    raw_asr: `raw ${id}`,
    llm_draft: null,
    text,
    speaker: "Host",
    words: [],
  });
  const segments = [
    seg("a", 0, "welcome back"),
    seg("b", 1000, "Welcome back again"), // already fine
    seg("c", 2000, '"quoted line"'),
    seg("d", 3000, "   "), // blank placeholder row survives untouched
    seg("e", 4000, "日本語の字幕"), // non-ASCII untouched
  ];

  const result = capitalizeTranscriptSegments(segments);
  assert.deepEqual(result.changedIds, ["a", "c"]);
  assert.deepEqual(
    result.segments.map((s) => s.text),
    ["Welcome back", "Welcome back again", '"Quoted line"', "   ", "日本語の字幕"]
  );
  assert.equal(countCapitalizableLines(segments), 2);
  assert.equal(countCapitalizableLines(result.segments), 0);

  // Unchanged lines keep object identity so memos/textareas don't churn.
  assert.equal(result.segments[1], segments[1]);
  assert.equal(result.segments[3], segments[3]);
  assert.equal(result.segments[4], segments[4]);
  // Changed lines are new objects; the source array is never mutated.
  assert.notEqual(result.segments[0], segments[0]);
  assert.equal(segments[0].text, "welcome back");

  // Empty input is a safe no-op.
  const empty = capitalizeTranscriptSegments([]);
  assert.deepEqual(empty.segments, []);
  assert.deepEqual(empty.changedIds, []);
});

test("overlap detection and resolveOverlappingSubtitles trim earlier cues without touching later ones", () => {
  const seg = (id: string, start: number, end: number): TranscriptSegment => ({
    id,
    start_ms: start,
    end_ms: end,
    raw_asr: `raw ${id}`,
    llm_draft: null,
    text: `line ${id}`,
    speaker: null,
    words: [],
  });

  // a spills 500ms into b; b is fine. Out-of-order input still detects it.
  const segments = [
    seg("b", 2000, 3500),
    seg("a", 0, 2500),
    seg("c", 3500, 4000), // touches b's end exactly -> not an overlap
  ];
  assert.deepEqual(findOverlappingSubtitlePairs(segments), [
    { earlierId: "a", laterId: "b" },
  ]);
  assert.equal(countOverlappingSubtitles(segments), 1);

  const result = resolveOverlappingSubtitles(segments);
  assert.equal(result.overlapCount, 1);
  assert.equal(result.unresolvedCount, 0);
  assert.deepEqual(result.trimmedIds, ["a"]);
  // a's end trimmed to b's start; b and c untouched; input order preserved.
  assert.deepEqual(
    result.segments.map((s) => [s.id, s.start_ms, s.end_ms]),
    [
      ["b", 2000, 3500],
      ["a", 0, 2000],
      ["c", 3500, 4000],
    ]
  );
  assert.equal(countOverlappingSubtitles(result.segments), 0);

  // Source array and objects are never mutated.
  assert.equal(segments[1]?.end_ms, 2500);

  // Short spill trims flush to the next cue's start, same as a long one.
  const tight = resolveOverlappingSubtitles([
    seg("x", 0, 1050),
    seg("y", 1000, 2000),
  ]);
  assert.equal(tight.overlapCount, 1);
  assert.equal(tight.segments[0]?.end_ms, 1000);
  assert.equal(countOverlappingSubtitles(tight.segments), 0);

  const roomy = resolveOverlappingSubtitles([
    seg("p", 0, 5000),
    seg("q", 3000, 4000),
  ]);
  assert.equal(roomy.segments[0]?.end_ms, 3000);

  // Overlapping chains: each earlier cue trims to the next start, leaving the
  // transcript strictly non-overlapping.
  const chain = resolveOverlappingSubtitles([
    seg("c1", 0, 5000),
    seg("c2", 4000, 6000),
    seg("c3", 5500, 7000),
  ]);
  assert.equal(chain.overlapCount, 2);
  assert.equal(chain.unresolvedCount, 0);
  assert.deepEqual(chain.trimmedIds, ["c1", "c2"]);
  assert.equal(countOverlappingSubtitles(chain.segments), 0);

  // Identical start times: trimming can only separate the pair by collapsing a
  // cue to zero length (an invisible flash cue the exporters pad to 1 ms and
  // the too-short cleanup can never rescue), so both cues are left untouched
  // and the pair is reported as unresolved instead.
  const tieInput = [
    seg("t1", 1000, 2000),
    seg("t2", 1000, 1800),
  ];
  const tie = resolveOverlappingSubtitles(tieInput);
  assert.equal(tie.overlapCount, 1);
  assert.equal(tie.unresolvedCount, 1);
  assert.deepEqual(tie.trimmedIds, []);
  assert.deepEqual(
    tie.segments.map((s) => [s.id, s.start_ms, s.end_ms]),
    [
      ["t1", 1000, 2000],
      ["t2", 1000, 1800],
    ]
  );
  // Untouched cues keep their object identity — no zero-length cue anywhere.
  assert.equal(tie.segments[0], tieInput[0]);
  assert.equal(tie.segments[1], tieInput[1]);
  assert.ok(tie.segments.every((s) => s.end_ms > s.start_ms));

  // Mixed transcript: the trimmable pair is fixed while the same-start pair
  // stays flagged for a manual retime, and the badge keeps counting it.
  const mixed = resolveOverlappingSubtitles([
    seg("m1", 0, 3000),
    seg("m2", 1000, 1500),
    seg("m3", 1000, 4000),
  ]);
  assert.equal(mixed.overlapCount, 2);
  assert.equal(mixed.unresolvedCount, 1);
  assert.deepEqual(mixed.trimmedIds, ["m1"]);
  assert.equal(mixed.segments[0]?.end_ms, 1000);
  assert.equal(countOverlappingSubtitles(mixed.segments), 1);

  // Clean transcripts and empty input are safe no-ops.
  const clean = resolveOverlappingSubtitles([
    seg("s1", 0, 1000),
    seg("s2", 1000, 2000),
  ]);
  assert.equal(clean.overlapCount, 0);
  assert.deepEqual(clean.trimmedIds, []);
  assert.deepEqual(clean.segments.map((s) => s.id), ["s1", "s2"]);
  const empty = resolveOverlappingSubtitles([]);
  assert.deepEqual(empty.segments, []);
  assert.equal(empty.overlapCount, 0);
});

test("deleteTranscriptSegment removes a line and hands selection to the next or previous line", () => {
  const seg = (id: string, start: number): Transcript =>
    ({ id, start_ms: start, end_ms: start + 1000, raw_asr: `raw ${id}`, llm_draft: null, text: `text ${id}`, speaker: "Host", words: [] });
  const tr = {
    locale: "en-US",
    asr_model_version: "whisper-base-q5_1",
    llm_model_version: null,
    segments: [seg("a", 0), seg("b", 1000), seg("c", 2000)],
  };

  // Middle line: next line becomes the selection, others and metadata untouched.
  const mid = deleteTranscriptSegment(tr, "b");
  assert.ok(mid);
  assert.equal(mid.deleted.id, "b");
  assert.equal(mid.nextSelectedId, "c");
  assert.deepEqual(mid.transcript.segments.map((s) => s.id), ["a", "c"]);
  assert.equal(mid.transcript.locale, "en-US");
  assert.equal(mid.transcript.asr_model_version, "whisper-base-q5_1");
  // The original transcript is not mutated.
  assert.equal(tr.segments.length, 3);

  // Last line: selection falls back to the previous line (sweeping sweeps upward).
  const last = deleteTranscriptSegment(mid.transcript, "c");
  assert.ok(last);
  assert.equal(last.nextSelectedId, "a");
  assert.deepEqual(last.transcript.segments.map((s) => s.id), ["a"]);

  // Only line left: nothing to select after deletion.
  const only = deleteTranscriptSegment(last.transcript, "a");
  assert.ok(only);
  assert.equal(only.nextSelectedId, null);
  assert.deepEqual(only.transcript.segments, []);

  // Unknown id is a no-op.
  assert.equal(deleteTranscriptSegment(only.transcript, "missing"), null);
});

test("moveTranscriptSegment swaps a line with its neighbour without mutating the source", () => {
  const seg = (id: string, start: number): TranscriptSegment => ({
    id,
    start_ms: start,
    end_ms: start + 1000,
    raw_asr: `raw ${id}`,
    llm_draft: null,
    text: `text ${id}`,
    speaker: "Host",
    words: [{ start_ms: start, end_ms: start + 500, text: `w-${id}` }],
  });
  const tr = {
    locale: "en-US",
    asr_model_version: "whisper-base-q5_1",
    llm_model_version: null,
    segments: [seg("a", 0), seg("b", 1000), seg("c", 2000)],
  };

  // Move the middle line up: it swaps places with "a", whole line and timing included.
  const up = moveTranscriptSegment(tr, "b", -1);
  assert.ok(up);
  assert.equal(up.moved.id, "b");
  assert.equal(up.swappedWithId, "a");
  assert.deepEqual(up.transcript.segments.map((s) => s.id), ["b", "a", "c"]);
  assert.equal(up.transcript.segments[0].text, "text b");
  assert.equal(up.transcript.segments[0].start_ms, 1000);
  assert.equal(up.transcript.segments[0].words[0].text, "w-b");
  assert.equal(up.transcript.locale, "en-US");

  // Move a line back down past the same neighbour restores the original order.
  const down = moveTranscriptSegment(up.transcript, "b", 1);
  assert.ok(down);
  assert.deepEqual(down.transcript.segments.map((s) => s.id), ["a", "b", "c"]);

  // The source transcript is never mutated.
  assert.deepEqual(tr.segments.map((s) => s.id), ["a", "b", "c"]);

  // Top line cannot move up; bottom line cannot move down.
  assert.equal(moveTranscriptSegment(tr, "a", -1), null);
  assert.equal(moveTranscriptSegment(tr, "c", 1), null);

  // Unknown ids and invalid directions are no-ops.
  assert.equal(moveTranscriptSegment(tr, "missing", 1), null);
  assert.equal(moveTranscriptSegment(tr, "b", 0 as unknown as -1 | 1), null);
  assert.equal(moveTranscriptSegment(tr, "b", 2 as unknown as -1 | 1), null);
});

test("duplicateTranscriptSegment inserts a fresh-id copy directly below the source line", () => {
  const seg = (id: string, start: number): Transcript =>
    ({
      id,
      start_ms: start,
      end_ms: start + 1000,
      raw_asr: `raw ${id}`,
      llm_draft: null,
      text: `text ${id}`,
      speaker: "Host",
      words: [
        { word: `word-${id}`, start_ms: start, end_ms: start + 500, confidence: 0.9 },
      ],
    });
  const tr = {
    locale: "en-US",
    asr_model_version: "whisper-base-q5_1",
    llm_model_version: null,
    segments: [seg("a", 0), seg("b", 1000), seg("c", 2000)],
  };

  // Duplicate the middle line: the copy lands right after it and is selected.
  const result = duplicateTranscriptSegment(tr, "b", "copy-1");
  assert.ok(result);
  assert.equal(result.newSelectedId, "copy-1");
  assert.deepEqual(result.transcript.segments.map((s) => s.id), [
    "a",
    "b",
    "copy-1",
    "c",
  ]);
  const copy = result.transcript.segments[2];
  assert.equal(copy.id, "copy-1");
  assert.equal(copy.text, "text b");
  assert.equal(copy.raw_asr, "raw b");
  assert.equal(copy.speaker, "Host");
  assert.equal(copy.start_ms, 1000);
  assert.equal(copy.end_ms, 2000);
  // Word timings are deep-copied, not shared with the source line.
  assert.deepEqual(copy.words, tr.segments[1].words);
  assert.notEqual(copy.words, tr.segments[1].words);
  assert.notEqual(copy.words[0], tr.segments[1].words[0]);
  // The source transcript is not mutated.
  assert.equal(tr.segments.length, 3);

  // Duplicating the last line keeps the transcript ordered.
  const lastDup = duplicateTranscriptSegment(result.transcript, "c", "copy-2");
  assert.ok(lastDup);
  assert.deepEqual(lastDup.transcript.segments.map((s) => s.id), [
    "a",
    "b",
    "copy-1",
    "c",
    "copy-2",
  ]);

  // Unknown id is a no-op.
  assert.equal(duplicateTranscriptSegment(lastDup.transcript, "missing", "x"), null);
});

test("insertSubtitleCueAtMs places an empty cue in gaps, after cues, and clamps to room", () => {
  const seg = (id: string, start: number, end: number): TranscriptSegment => ({
    id,
    start_ms: start,
    end_ms: end,
    raw_asr: `raw ${id}`,
    llm_draft: null,
    text: `text ${id}`,
    speaker: null,
    words: [],
  });
  // Gap between a [0,1000] and b [3000,4000]; b ends 1000ms before c starts.
  const tr = {
    locale: "en-US",
    asr_model_version: "whisper-base-q5_1",
    llm_model_version: null,
    segments: [seg("a", 0, 1_000), seg("b", 3_000, 4_000), seg("c", 5_000, 6_000)],
  };

  // Playhead inside a gap: the cue starts at the playhead with the default
  // duration (clamped by nothing, since the gap is wider than 2s).
  const inGap = insertSubtitleCueAtMs(tr, 2_000, "new-1");
  assert.ok(inGap);
  assert.deepEqual(inGap.transcript.segments.map((s) => s.id), [
    "a",
    "new-1",
    "b",
    "c",
  ]);
  assert.equal(inGap.inserted.start_ms, 2_000);
  // The default 2s duration is clamped to b's start (3000) since the gap is
  // only 1s wide from the playhead.
  assert.equal(inGap.inserted.end_ms, 3_000);
  assert.equal(inGap.inserted.text, "");
  assert.equal(inGap.inserted.raw_asr, "");
  assert.deepEqual(inGap.inserted.words, []);
  assert.equal(inGap.newSelectedId, "new-1");
  // The source transcript is not mutated.
  assert.equal(tr.segments.length, 3);

  // Playhead inside an existing cue: the new cue is placed after that cue so
  // nothing overlaps (a ends at 1000, b starts at 3000 → 2s room exactly).
  const inside = insertSubtitleCueAtMs(tr, 500, "new-2");
  assert.ok(inside);
  assert.equal(inside.inserted.start_ms, 1_000);
  assert.equal(inside.inserted.end_ms, 3_000);
  assert.deepEqual(inside.transcript.segments.map((s) => s.id), [
    "a",
    "new-2",
    "b",
    "c",
  ]);

  // Playhead after the last cue: appended with the default duration.
  const afterEnd = insertSubtitleCueAtMs(tr, 9_000, "new-3");
  assert.ok(afterEnd);
  assert.deepEqual(afterEnd.transcript.segments.map((s) => s.id), [
    "a",
    "b",
    "c",
    "new-3",
  ]);
  // Nothing follows, so the full default duration is kept.
  assert.equal(afterEnd.inserted.end_ms, 9_000 + DEFAULT_INSERT_CUE_DURATION_MS);

  // Tight gap: clamped to the next cue's start when still above the minimum,
  // and rejected below it so no zero-length or overlapping cue is ever made.
  const tight = insertSubtitleCueAtMs(tr, 2_850, "new-4");
  assert.ok(tight);
  assert.equal(tight.inserted.start_ms, 2_850);
  assert.equal(tight.inserted.end_ms, 3_000);
  // A default duration shorter than the minimum cue length is rejected.
  assert.equal(
    insertSubtitleCueAtMs(tr, 2_000, "new-5", MIN_SUBTITLE_TRIM_DURATION_MS - 1),
    null
  );
  assert.equal(
    insertSubtitleCueAtMs(tr, 4_950, "new-6", 5_000 - MIN_SUBTITLE_TRIM_DURATION_MS),
    null
  );

  // Exactly at a cue's start counts as "inside" that cue: the new line would
  // land after b with only 1 ms before c starts, below the minimum → rejected.
  const atStart = insertSubtitleCueAtMs(tr, 3_000, "new-7", 1);
  assert.equal(atStart, null);
  // …but with room to spare it slots in after the containing cue.
  const atStartOk = insertSubtitleCueAtMs(tr, 3_000, "new-8");
  assert.ok(atStartOk);
  assert.equal(atStartOk.inserted.start_ms, 4_000);
  assert.deepEqual(atStartOk.transcript.segments.map((s) => s.id), [
    "a",
    "b",
    "new-8",
    "c",
  ]);
});

test("insertSubtitleCueAtMs clamps against temporal neighbours after a line reorder", () => {
  const seg = (id: string, start: number, end: number): TranscriptSegment => ({
    id,
    start_ms: start,
    end_ms: end,
    raw_asr: `raw ${id}`,
    llm_draft: null,
    text: `text ${id}`,
    speaker: null,
    words: [],
  });
  // Sorted transcript: a [0,1000], b [2000,3000], c [4000,5000].
  const tr = {
    locale: "en-US",
    asr_model_version: "whisper-base-q5_1",
    llm_model_version: null,
    segments: [seg("a", 0, 1_000), seg("b", 2_000, 3_000), seg("c", 4_000, 5_000)],
  };

  // Alt+↑ on c: the list order becomes [a, c, b] while every line keeps its
  // timings — list order and time order are now independent.
  const moved = moveTranscriptSegment(tr, "c", -1);
  assert.ok(moved);
  assert.deepEqual(moved.transcript.segments.map((s) => s.id), ["a", "c", "b"]);

  // Playhead 1500 sits in the gap between a [0,1000] and b [2000,3000]. The
  // temporally following cue is b even though c is the list-neighbour after
  // a: the cue must clamp to b's start — clamping against c (as array
  // adjacency would) spills the new line over b — and land directly after its
  // temporal predecessor a in the list.
  const inGap = insertSubtitleCueAtMs(moved.transcript, 1_500, "new-1");
  assert.ok(inGap);
  assert.equal(inGap.inserted.start_ms, 1_500);
  assert.equal(inGap.inserted.end_ms, 2_000);
  assert.deepEqual(inGap.transcript.segments.map((s) => s.id), [
    "a",
    "new-1",
    "c",
    "b",
  ]);
  assert.equal(countOverlappingSubtitles(inGap.transcript.segments), 0);

  // Playhead inside c [4000,5000] — the last line in time but the middle of
  // the list: the new cue lands at c's end with the default duration, right
  // after c in the list, and overlaps nothing.
  const inside = insertSubtitleCueAtMs(moved.transcript, 4_500, "new-2");
  assert.ok(inside);
  assert.equal(inside.inserted.start_ms, 5_000);
  assert.equal(inside.inserted.end_ms, 5_000 + DEFAULT_INSERT_CUE_DURATION_MS);
  assert.deepEqual(inside.transcript.segments.map((s) => s.id), [
    "a",
    "c",
    "new-2",
    "b",
  ]);
  assert.equal(countOverlappingSubtitles(inside.transcript.segments), 0);

  // No temporal room means no insertion even when the list has room around
  // it: after moving b up, a [0,1000] ends exactly where b [1000,2000] starts,
  // so a playhead inside a has nowhere to go — the cue is refused instead of
  // being dropped on top of a.
  const tight = {
    locale: "en-US",
    asr_model_version: "whisper-base-q5_1",
    llm_model_version: null,
    segments: [seg("a", 0, 1_000), seg("b", 1_000, 2_000), seg("c", 2_000, 3_000)],
  };
  const tightMoved = moveTranscriptSegment(tight, "b", -1);
  assert.ok(tightMoved);
  assert.equal(insertSubtitleCueAtMs(tightMoved.transcript, 500, "new-3"), null);
});

test("resolveTimelineInsertClick only takes a primary double-click on empty lane space", () => {
  const base = {
    button: TIMELINE_INSERT_PRIMARY_BUTTON,
    onCueChip: false,
    clickMs: 2_400,
    durationMs: 10_000,
  };

  // Left double-click on empty lane space drops a cue at the clicked time.
  assert.equal(resolveTimelineInsertClick(base), "insert");
  // t=0 and the very end of the media are both valid drop points.
  assert.equal(
    resolveTimelineInsertClick({ ...base, clickMs: 0 }),
    "insert"
  );
  assert.equal(
    resolveTimelineInsertClick({ ...base, clickMs: 10_000 }),
    "insert"
  );

  // A double-click that landed on a cue chip belongs to that cue (it selects
  // and drags), so no new line is created underneath it.
  assert.equal(
    resolveTimelineInsertClick({ ...base, onCueChip: true }),
    "ignore-cue-chip"
  );

  // Middle / right buttons keep their native pan & context-menu behaviour.
  assert.equal(
    resolveTimelineInsertClick({ ...base, button: 1 }),
    "ignore-button"
  );
  assert.equal(
    resolveTimelineInsertClick({ ...base, button: 2 }),
    "ignore-button"
  );
  // The button check wins over everything else, chip or not.
  assert.equal(
    resolveTimelineInsertClick({ ...base, button: 2, onCueChip: true }),
    "ignore-button"
  );

  // Positions outside the media (or nonsense from a zero-width canvas) are
  // refused instead of clamping a cue to a bogus time.
  assert.equal(
    resolveTimelineInsertClick({ ...base, clickMs: 10_001 }),
    "ignore-out-of-range"
  );
  assert.equal(
    resolveTimelineInsertClick({ ...base, clickMs: -1 }),
    "ignore-out-of-range"
  );
  assert.equal(
    resolveTimelineInsertClick({ ...base, clickMs: Number.NaN }),
    "ignore-out-of-range"
  );
  assert.equal(
    resolveTimelineInsertClick({ ...base, durationMs: 0, clickMs: 0 }),
    "insert"
  );
});

test("shiftTranscriptSegment nudges line and word timings while preserving duration", () => {
  const seg = {
    id: "s1",
    start_ms: 5_000,
    end_ms: 7_000,
    raw_asr: "hello world",
    llm_draft: null,
    text: "hello world",
    speaker: "Host",
    words: [
      { word: "hello", start_ms: 5_000, end_ms: 5_800, confidence: 0.9 },
      { word: "world", start_ms: 6_000, end_ms: 7_000, confidence: 0.8 },
    ],
  };

  // Positive nudge moves start, end, and every word later by the same delta.
  const later = shiftTranscriptSegment(seg, 100);
  assert.equal(later.start_ms, 5_100);
  assert.equal(later.end_ms, 7_100);
  assert.equal(later.end_ms - later.start_ms, seg.end_ms - seg.start_ms);
  assert.deepEqual(
    later.words.map((w) => [w.start_ms, w.end_ms]),
    [
      [5_100, 5_900],
      [6_100, 7_100],
    ]
  );
  // Text and speaker are untouched.
  assert.equal(later.text, "hello world");
  assert.equal(later.speaker, "Host");

  // Negative nudge stops at t=0 instead of pushing into negative time.
  const earlier = shiftTranscriptSegment(seg, -6_000);
  assert.equal(earlier.start_ms, 0);
  assert.equal(earlier.end_ms, 2_000);
  assert.equal(earlier.words[0].start_ms, 0);
  assert.ok(earlier.words.every((w) => w.start_ms >= 0 && w.end_ms >= 0));

  // Zero delta returns an equal copy without mutating the source.
  const same = shiftTranscriptSegment(seg, 0);
  assert.deepEqual(same, seg);
  assert.notEqual(same.words, seg.words);
  assert.equal(seg.start_ms, 5_000);
});

test("dragTranscriptSegment slides a timeline clip without stretching or overlapping itself", () => {
  const seg = {
    id: "s1",
    start_ms: 5_000,
    end_ms: 7_000,
    raw_asr: "hello world",
    llm_draft: null,
    text: "hello world",
    speaker: "Host",
    words: [
      { word: "hello", start_ms: 5_000, end_ms: 5_800, confidence: 0.9 },
      { word: "world", start_ms: 6_000, end_ms: 7_000, confidence: 0.8 },
    ],
  };
  const duration = 20_000;

  // Dragging right moves start, end, and every word together: the cue keeps its
  // 2s duration (and therefore its reading speed) instead of being stretched.
  const right = dragTranscriptSegment(seg, 1_500, duration);
  assert.equal(right.changed, true);
  assert.equal(right.clamped, false);
  assert.equal(right.appliedDeltaMs, 1_500);
  assert.equal(right.segment.start_ms, 6_500);
  assert.equal(right.segment.end_ms, 8_500);
  assert.deepEqual(
    right.segment.words.map((w) => [w.start_ms, w.end_ms]),
    [
      [6_500, 7_300],
      [7_500, 8_500],
    ]
  );
  // Text, speaker, and raw ASR ride along untouched.
  assert.equal(right.segment.text, "hello world");
  assert.equal(right.segment.speaker, "Host");
  assert.equal(right.segment.raw_asr, "hello world");

  // Dragging left stops flush against t=0 and reports the reduced offset.
  const left = dragTranscriptSegment(seg, -9_000, duration);
  assert.equal(left.changed, true);
  assert.equal(left.clamped, true);
  assert.equal(left.appliedDeltaMs, -5_000);
  assert.equal(left.segment.start_ms, 0);
  assert.equal(left.segment.end_ms, 2_000);
  assert.ok(left.segment.words.every((w) => w.start_ms >= 0));

  // A cue dragged past the end of the media pins its tail to the media end, so
  // no caption can ever hang off the end of the video.
  const late = dragTranscriptSegment(seg, 50_000, duration);
  assert.equal(late.clamped, true);
  assert.equal(late.segment.end_ms, duration);
  assert.equal(late.segment.start_ms, duration - 2_000);
  assert.equal(late.appliedDeltaMs, 13_000);

  // A cue already pinned at both ends (or longer than the media) cannot move.
  const pinned = dragTranscriptSegment(
    { ...seg, start_ms: 0, end_ms: 2_000 },
    -500,
    duration
  );
  assert.equal(pinned.changed, false);
  assert.equal(pinned.appliedDeltaMs, 0);
  assert.equal(pinned.segment.start_ms, 0);
  const oversized = dragTranscriptSegment(
    { ...seg, start_ms: 3_000, end_ms: 30_000 },
    5_000,
    duration
  );
  // A cue longer than the media has no room to slide right, so it is stopped at
  // t=0 and keeps its (already over-long) duration.
  assert.equal(oversized.clamped, true);
  assert.equal(oversized.appliedDeltaMs, -3_000);
  assert.equal(oversized.segment.start_ms, 0);
  assert.equal(oversized.segment.end_ms, 27_000);

  // A zero or non-finite delta (a click that never became a drag, a NaN from a
  // zero-width timeline) is a no-op that still hands back a detached copy.
  for (const delta of [0, Number.NaN, Number.POSITIVE_INFINITY]) {
    const still = dragTranscriptSegment(seg, delta, duration);
    assert.equal(still.changed, false);
    assert.equal(still.appliedDeltaMs, 0);
    assert.deepEqual(still.segment, seg);
    assert.notEqual(still.segment.words, seg.words);
  }

  // The source segment is never mutated by the drag.
  assert.equal(seg.start_ms, 5_000);
  assert.equal(seg.end_ms, 7_000);
  assert.equal(seg.words[0].start_ms, 5_000);

  // The click threshold stays small enough to feel instant, yet big enough that
  // hand tremor on a press never retimes a cue.
  assert.ok(
    SUBTITLE_CLIP_DRAG_THRESHOLD_PX > 0 && SUBTITLE_CLIP_DRAG_THRESHOLD_PX <= 8
  );
});

test("trimTranscriptSegmentEdge trims subtitle in/out points to the playhead", () => {
  const seg = {
    id: "s1",
    start_ms: 5_000,
    end_ms: 7_000,
    raw_asr: "hello world",
    llm_draft: null,
    text: "hello world",
    speaker: "Host",
    words: [
      { word: "hello", start_ms: 5_000, end_ms: 5_800, confidence: 0.9 },
      { word: "world", start_ms: 6_000, end_ms: 7_000, confidence: 0.8 },
    ],
  };

  // `[` pulls the in-point onto the playhead; word timings clamp inside the cue.
  const trimmedIn = trimTranscriptSegmentEdge(seg, 5_400, "in");
  assert.equal(trimmedIn.changed, true);
  assert.equal(trimmedIn.clamped, false);
  assert.equal(trimmedIn.segment.start_ms, 5_400);
  assert.equal(trimmedIn.segment.end_ms, 7_000);
  assert.deepEqual(
    trimmedIn.segment.words.map((w) => [w.start_ms, w.end_ms]),
    [
      [5_400, 5_800],
      [6_000, 7_000],
    ]
  );

  // `]` pushes the out-point onto the playhead.
  const trimmedOut = trimTranscriptSegmentEdge(seg, 6_300, "out");
  assert.equal(trimmedOut.changed, true);
  assert.equal(trimmedOut.segment.end_ms, 6_300);
  assert.equal(trimmedOut.segment.start_ms, 5_000);
  // The trailing word is cut back inside the new cue window.
  assert.deepEqual(
    trimmedOut.segment.words.map((w) => [w.start_ms, w.end_ms]),
    [
      [5_000, 5_800],
      [6_000, 6_300],
    ]
  );

  // Trimming onto the exact current edge is a no-op (not reported as changed).
  const noop = trimTranscriptSegmentEdge(seg, 5_000, "in");
  assert.equal(noop.changed, false);
  assert.equal(noop.segment.start_ms, 5_000);

  // The playhead can never collapse the cue below the minimum duration.
  const overshootIn = trimTranscriptSegmentEdge(seg, 6_980, "in");
  assert.equal(overshootIn.changed, true);
  assert.equal(overshootIn.clamped, true);
  assert.equal(
    overshootIn.segment.start_ms,
    seg.end_ms - MIN_SUBTITLE_TRIM_DURATION_MS
  );
  const overshootOut = trimTranscriptSegmentEdge(seg, 5_010, "out");
  assert.equal(overshootOut.clamped, true);
  assert.equal(
    overshootOut.segment.end_ms,
    seg.start_ms + MIN_SUBTITLE_TRIM_DURATION_MS
  );

  // A tiny cue stays non-zero-length even when the floor would go negative.
  const tiny = { ...seg, start_ms: 0, end_ms: 50 };
  const tinyTrim = trimTranscriptSegmentEdge(tiny, 0, "in");
  assert.equal(tinyTrim.segment.start_ms, 0);
  assert.ok(tinyTrim.segment.end_ms >= tinyTrim.segment.start_ms + 1);

  // The source segment is never mutated.
  assert.equal(seg.start_ms, 5_000);
  assert.equal(seg.end_ms, 7_000);
});

test("resizeSubtitleClipEdge drags a cue's in / out point without crossing its neighbours", () => {
  const seg = {
    id: "s1",
    start_ms: 5_000,
    end_ms: 7_000,
    raw_asr: "hello world",
    llm_draft: null,
    text: "hello world",
    speaker: "Host",
    words: [
      { word: "hello", start_ms: 5_000, end_ms: 5_800, confidence: 0.9 },
      { word: "world", start_ms: 6_000, end_ms: 7_000, confidence: 0.8 },
    ],
  };

  // Pulling the in-point left lengthens the cue from the front; the out-point
  // and the trailing word stay put.
  const growIn = resizeSubtitleClipEdge({ segment: seg, edge: "in", deltaMs: -1_200 });
  assert.equal(growIn.changed, true);
  assert.equal(growIn.clamp, null);
  assert.equal(growIn.appliedDeltaMs, -1_200);
  assert.equal(growIn.segment.start_ms, 3_800);
  assert.equal(growIn.segment.end_ms, 7_000);

  // Pushing the in-point right shortens it, and the word timings clamp inside
  // the new window instead of reporting a word before the cue's own start.
  const shrinkIn = resizeSubtitleClipEdge({ segment: seg, edge: "in", deltaMs: 600 });
  assert.equal(shrinkIn.segment.start_ms, 5_600);
  assert.equal(shrinkIn.segment.end_ms, 7_000);
  assert.deepEqual(
    shrinkIn.segment.words.map((w) => [w.start_ms, w.end_ms]),
    [
      [5_600, 5_800],
      [6_000, 7_000],
    ]
  );

  // The out-point mirrors it: dragging right extends the tail, dragging left
  // cuts the trailing word back inside the cue.
  const growOut = resizeSubtitleClipEdge({ segment: seg, edge: "out", deltaMs: 900 });
  assert.equal(growOut.appliedDeltaMs, 900);
  assert.equal(growOut.segment.end_ms, 7_900);
  assert.equal(growOut.segment.start_ms, 5_000);
  const shrinkOut = resizeSubtitleClipEdge({ segment: seg, edge: "out", deltaMs: -500 });
  assert.equal(shrinkOut.segment.end_ms, 6_500);
  assert.deepEqual(
    shrinkOut.segment.words.map((w) => [w.start_ms, w.end_ms]),
    [
      [5_000, 5_800],
      [6_000, 6_500],
    ]
  );

  // An out-point may never slide past the next cue's start — two captions must
  // not stack on the same milliseconds.
  const blockedOut = resizeSubtitleClipEdge({
    segment: seg,
    edge: "out",
    deltaMs: 5_000,
    nextStartMs: 7_400,
  });
  assert.equal(blockedOut.segment.end_ms, 7_400);
  assert.equal(blockedOut.appliedDeltaMs, 400);
  assert.equal(blockedOut.clamp, "neighbor");

  // …nor may an in-point slide past the previous cue's end.
  const blockedIn = resizeSubtitleClipEdge({
    segment: seg,
    edge: "in",
    deltaMs: -5_000,
    prevEndMs: 4_600,
  });
  assert.equal(blockedIn.segment.start_ms, 4_600);
  assert.equal(blockedIn.appliedDeltaMs, -400);
  assert.equal(blockedIn.clamp, "neighbor");

  // The source segment is never mutated by a resize.
  assert.equal(seg.start_ms, 5_000);
  assert.equal(seg.end_ms, 7_000);
  assert.equal(seg.words[0].start_ms, 5_000);
});

test("resizeSubtitleClipEdge stops at the timeline edges and the minimum cue length", () => {
  const seg = {
    id: "s1",
    start_ms: 5_000,
    end_ms: 7_000,
    raw_asr: "hello world",
    llm_draft: null,
    text: "hello world",
    speaker: null,
    words: [
      { word: "hello", start_ms: 5_000, end_ms: 5_800, confidence: 0.9 },
      { word: "world", start_ms: 6_000, end_ms: 7_000, confidence: 0.8 },
    ],
  };

  // t=0 is the floor for an in-point, however far the pointer is dragged.
  const atStart = resizeSubtitleClipEdge({
    segment: seg,
    edge: "in",
    deltaMs: -90_000,
    minStartMs: 0,
  });
  assert.equal(atStart.segment.start_ms, 0);
  assert.equal(atStart.clamp, "start");
  assert.equal(atStart.appliedDeltaMs, -5_000);

  // …and the end of the media is the ceiling for an out-point.
  const atEnd = resizeSubtitleClipEdge({
    segment: seg,
    edge: "out",
    deltaMs: 90_000,
    maxEndMs: 9_000,
  });
  assert.equal(atEnd.segment.end_ms, 9_000);
  assert.equal(atEnd.clamp, "end");
  assert.equal(atEnd.appliedDeltaMs, 2_000);

  // Neither edge can collapse the cue below the minimum readable length, even
  // when the opposite edge is nowhere near it.
  const collapsedIn = resizeSubtitleClipEdge({
    segment: seg,
    edge: "in",
    deltaMs: 10_000,
    minDurationMs: 500,
  });
  assert.equal(collapsedIn.segment.start_ms, seg.end_ms - 500);
  assert.equal(collapsedIn.clamp, "min-duration");
  const collapsedOut = resizeSubtitleClipEdge({
    segment: seg,
    edge: "out",
    deltaMs: -10_000,
    minDurationMs: 500,
  });
  assert.equal(collapsedOut.segment.end_ms, seg.start_ms + 500);
  assert.equal(collapsedOut.clamp, "min-duration");

  // A neighbour that already sits inside the minimum window wins over that
  // window: the cue keeps its length instead of overlapping its neighbour.
  const squeezed = resizeSubtitleClipEdge({
    segment: seg,
    edge: "out",
    deltaMs: -10_000,
    minDurationMs: 5_000,
    nextStartMs: seg.start_ms + 200,
  });
  assert.equal(squeezed.segment.end_ms, seg.start_ms + 200);
  assert.equal(squeezed.clamp, "neighbor");

  // An edge already pinned where the pointer asks for it is a no-op that still
  // hands back a detached copy — no history step, no phantom "changed" toast.
  const pinned = resizeSubtitleClipEdge({
    segment: { ...seg, start_ms: 0, end_ms: 2_000 },
    edge: "in",
    deltaMs: -500,
  });
  assert.equal(pinned.changed, false);
  assert.equal(pinned.appliedDeltaMs, 0);
  assert.deepEqual(pinned.segment, { ...seg, start_ms: 0, end_ms: 2_000 });
  assert.notEqual(pinned.segment.words, seg.words);

  // A click that never became a drag (0 / NaN travel from a zero-width timeline)
  // resizes nothing.
  for (const delta of [0, Number.NaN, Number.POSITIVE_INFINITY]) {
    const still = resizeSubtitleClipEdge({ segment: seg, edge: "out", deltaMs: delta });
    assert.equal(still.changed, false);
    assert.equal(still.appliedDeltaMs, 0);
    assert.equal(still.clamp, null);
    assert.deepEqual(still.segment, seg);
  }
});

test("subtitleClipNeighbors resolves the visually adjacent cues of a resize", () => {
  const cue = (id: string, start: number, end: number) => ({
    id,
    start_ms: start,
    end_ms: end,
    raw_asr: "",
    llm_draft: null,
    text: id,
    speaker: null,
    words: [],
  });

  // Out-of-order input is sorted first, so a cue retimed past its neighbour
  // still reports the clip actually drawn next to it.
  const segments = [cue("b", 4_000, 6_000), cue("a", 1_000, 2_000), cue("c", 8_000, 9_000)];
  assert.deepEqual(subtitleClipNeighbors(segments, "b"), {
    prevEndMs: 2_000,
    nextStartMs: 8_000,
  });

  // The first and last cues have only one neighbour.
  assert.deepEqual(subtitleClipNeighbors(segments, "a"), {
    prevEndMs: null,
    nextStartMs: 4_000,
  });
  assert.deepEqual(subtitleClipNeighbors(segments, "c"), {
    prevEndMs: 6_000,
    nextStartMs: null,
  });

  // A cue that is not in the transcript (deleted mid-drag) has no bounds.
  assert.deepEqual(subtitleClipNeighbors(segments, "gone"), {
    prevEndMs: null,
    nextStartMs: null,
  });

  // Neighbours never mutate the input order.
  assert.deepEqual(
    segments.map((s) => s.id),
    ["b", "a", "c"]
  );
});

test("shiftAllTranscriptTimes shifts every line uniformly and clamps at t=0", () => {
  const transcript = {
    segments: [
      {
        id: "a",
        start_ms: 2_000,
        end_ms: 4_000,
        raw_asr: "first line",
        llm_draft: null,
        text: "first line",
        speaker: null,
        words: [
          { word: "first", start_ms: 2_000, end_ms: 2_900, confidence: 0.9 },
          { word: "line", start_ms: 3_000, end_ms: 4_000, confidence: 0.8 },
        ],
      },
      {
        id: "b",
        start_ms: 6_000,
        end_ms: 9_000,
        raw_asr: "second line here",
        llm_draft: null,
        text: "second line here",
        speaker: null,
        words: [
          { word: "second", start_ms: 6_000, end_ms: 7_000, confidence: 0.9 },
          { word: "line", start_ms: 7_000, end_ms: 8_000, confidence: 0.7 },
          { word: "here", start_ms: 8_000, end_ms: 9_000, confidence: 0.6 },
        ],
      },
    ],
  } as Transcript;

  // Positive shift moves every line, word, and gap by the same offset.
  const later = shiftAllTranscriptTimes(transcript, 1_000);
  assert.ok(later);
  assert.equal(later.appliedDeltaMs, 1_000);
  assert.equal(later.clamped, false);
  const [la, lb] = later.transcript.segments;
  assert.equal(la.start_ms, 3_000);
  assert.equal(la.end_ms, 5_000);
  assert.equal(lb.start_ms, 7_000);
  assert.equal(lb.end_ms, 10_000);
  assert.deepEqual(
    la.words.map((w) => [w.start_ms, w.end_ms]),
    [
      [3_000, 3_900],
      [4_000, 5_000],
    ]
  );
  // Durations and inter-line gaps are preserved; text is untouched.
  assert.equal(la.end_ms - la.start_ms, 2_000);
  assert.equal(lb.start_ms - la.end_ms, 2_000);
  assert.equal(la.text, "first line");
  // The source transcript is never mutated.
  assert.equal(transcript.segments[0].start_ms, 2_000);
  assert.equal(transcript.segments[1].words[0].start_ms, 6_000);

  // Negative shift within range applies exactly, no clamping.
  const mild = shiftAllTranscriptTimes(transcript, -1_500);
  assert.ok(mild);
  assert.equal(mild.appliedDeltaMs, -1_500);
  assert.equal(mild.clamped, false);
  assert.equal(mild.transcript.segments[0].start_ms, 500);

  // Negative shift beyond the first start clamps flush to t=0, uniformly.
  const early = shiftAllTranscriptTimes(transcript, -5_000);
  assert.ok(early);
  assert.equal(early.appliedDeltaMs, -2_000);
  assert.equal(early.clamped, true);
  const [ea, eb] = early.transcript.segments;
  assert.equal(ea.start_ms, 0);
  assert.equal(ea.end_ms, 2_000);
  assert.equal(eb.start_ms, 4_000);
  assert.equal(eb.end_ms, 7_000);
  assert.ok(
    early.transcript.segments.every(
      (s) => s.start_ms >= 0 && s.words.every((w) => w.start_ms >= 0 && w.end_ms >= 0)
    )
  );
  assert.ok(eb.words.every((w) => w.end_ms > w.start_ms));

  // Zero delta is a no-op copy; empty transcript or non-finite delta → null.
  const same = shiftAllTranscriptTimes(transcript, 0);
  assert.ok(same);
  assert.equal(same.appliedDeltaMs, 0);
  assert.equal(same.clamped, false);
  assert.deepEqual(same.transcript.segments, transcript.segments);
  assert.equal(
    shiftAllTranscriptTimes({ ...transcript, segments: [] } as Transcript, 100),
    null
  );
  assert.equal(shiftAllTranscriptTimes(transcript, NaN), null);
  assert.equal(shiftAllTranscriptTimes(transcript, Infinity), null);
});

test("findSearchMatches reports case-insensitive non-overlapping match ranges", () => {
  // Empty / whitespace queries never match (no highlight-everything).
  assert.deepEqual(findSearchMatches("hello world", ""), []);
  assert.deepEqual(findSearchMatches("hello world", "   "), []);
  assert.deepEqual(findSearchMatches("", "a"), []);

  // Case-insensitive with multiple hits, ranges in [start, end).
  assert.deepEqual(findSearchMatches("Claude Code, Claude Code again", "claude"), [
    { start: 0, end: 6 },
    { start: 13, end: 19 },
  ]);

  // Non-overlapping scan: "aa" in "aaaa" yields two ranges, not three.
  assert.deepEqual(findSearchMatches("aaaa", "aa"), [
    { start: 0, end: 2 },
    { start: 2, end: 4 },
  ]);

  // Query longer than the text and no hit both return empty.
  assert.deepEqual(findSearchMatches("hi", "hello"), []);
  assert.deepEqual(findSearchMatches("nothing here", "zz"), []);

  // Surrounding whitespace in the query is trimmed like the list filter.
  assert.deepEqual(findSearchMatches("filler words", " words "), [
    { start: 7, end: 12 },
  ]);
});

test("stepMatchCursor wraps the search match cursor in both directions", () => {
  // No matches -> -1 sentinel so navigation is a no-op.
  assert.equal(stepMatchCursor(0, 0, 1), -1);
  assert.equal(stepMatchCursor(-1, 0, -1), -1);

  // From the pre-first cursor (-1), Enter lands on match 0, Shift+Enter wraps last.
  assert.equal(stepMatchCursor(-1, 3, 1), 0);
  assert.equal(stepMatchCursor(-1, 3, -1), 2);
  assert.equal(stepMatchCursor(0, 3, 1), 1);
  assert.equal(stepMatchCursor(2, 3, 1), 0); // wraps forward
  assert.equal(stepMatchCursor(0, 3, -1), 2); // wraps backward
  assert.equal(stepMatchCursor(1, 1, 1), 0); // single match stays put
});

test("resolveSegmentPreview returns the selected line's window for Enter preview playback", () => {
  const segments = [
    { id: "a", start_ms: 1_000, end_ms: 2_500 },
    { id: "b", start_ms: 3_000, end_ms: 4_200 },
  ];

  // Selected line resolves to its exact preview window.
  assert.deepEqual(resolveSegmentPreview(segments, "b"), {
    startMs: 3_000,
    endMs: 4_200,
  });
  // No selection and a stale id (line deleted) both arm nothing.
  assert.equal(resolveSegmentPreview(segments, null), null);
  assert.equal(resolveSegmentPreview(segments, "gone"), null);
  assert.equal(resolveSegmentPreview([], "a"), null);
});

test("computeSubtitleCps and resolveCpsTooFast assess reading speed per line", () => {
  // 30 chars over 2 s = 15 cps → comfortable.
  assert.equal(computeSubtitleCps("a".repeat(30), 0, 2_000), 15);
  // Whitespace runs collapse to one char and surrounding whitespace trims.
  // "ab cd" (5 chars) over 1 s = 5 cps.
  assert.equal(computeSubtitleCps("  ab\n\tcd  ", 1_000, 2_000), 5);
  // Empty/whitespace-only text never rates.
  assert.equal(computeSubtitleCps("", 0, 1_000), 0);
  assert.equal(computeSubtitleCps("   ", 0, 1_000), 0);
  // Degenerate timing (zero or negative duration) never rates.
  assert.equal(computeSubtitleCps("hello", 1_000, 1_000), 0);
  assert.equal(computeSubtitleCps("hello", 2_000, 1_000), 0);

  // The badge threshold follows the recommended ~17 cps guideline: 60 chars
  // over 3 s = 20 cps is too fast; 50 chars over 3 s ≈ 16.7 cps is fine.
  assert.equal(RECOMMENDED_MAX_CPS, 17);
  assert.equal(resolveCpsTooFast("a".repeat(60), 0, 3_000), true);
  assert.equal(resolveCpsTooFast("a".repeat(50), 0, 3_000), false);
  // Blank lines and zero-length cues are never flagged.
  assert.equal(resolveCpsTooFast("", 0, 1_000), false);
  assert.equal(resolveCpsTooFast("a".repeat(60), 500, 500), false);
  // Exactly at the threshold is not "too fast" (strictly greater only).
  assert.equal(resolveCpsTooFast("a".repeat(17), 0, 1_000), false);
  assert.equal(resolveCpsTooFast("a".repeat(18), 0, 1_000), true);
  // Custom thresholds are honored (CJK-style stricter 10 cps).
  assert.equal(resolveCpsTooFast("a".repeat(12), 0, 1_000, 10), true);
});

test("countTooFastSubtitles and resolveTooFastSubtitleDurations extend fast lines without overlaps", () => {
  const seg = (id: string, start: number, end: number, text: string): TranscriptSegment => ({
    id,
    start_ms: start,
    end_ms: end,
    raw_asr: `raw ${id}`,
    llm_draft: null,
    text,
    speaker: null,
    words: [],
  });

  // 68 chars in 2 s = 34 cps (too fast) with 6 s of breathing room.
  const fastText = "a".repeat(68);
  const segments = [
    seg("b", 4_000, 6_000, "all good here"),
    seg("a", 0, 2_000, fastText),
    seg("c", 6_000, 8_000, "also fine"),
  ];
  assert.equal(countTooFastSubtitles(segments), 1);

  const result = resolveTooFastSubtitleDurations(segments);
  assert.equal(result.tooFastCount, 1);
  assert.deepEqual(result.extendedIds, ["a"]);
  // Safe duration = ceil(68 / 17 * 1000) = 4000 ms, so end stretches 2000 → 4000.
  assert.equal(result.segments[1]?.end_ms, 4_000);
  // Nothing else moves, input order is preserved, and input is never mutated.
  assert.equal(result.segments[0], segments[0]);
  assert.equal(result.segments[2], segments[2]);
  assert.equal(segments[1]?.end_ms, 2_000);
  // After the fix nothing reads too fast and no cue overlaps.
  assert.equal(countTooFastSubtitles(result.segments), 0);
  assert.equal(countOverlappingSubtitles(result.segments), 0);

  // Cues packed back-to-back have no room: capped at the next start, still
  // too fast → left untouched (and never shortened).
  const packed = resolveTooFastSubtitleDurations([
    seg("x", 0, 1_000, fastText),
    seg("y", 1_000, 3_000, "next cue"),
  ]);
  assert.equal(packed.tooFastCount, 1);
  assert.deepEqual(packed.extendedIds, []);
  assert.equal(packed.segments[0]?.end_ms, 1_000);

  // Partial room: a long line with only 1 s of gap is extended flush to the
  // next cue's start — still flagged, but strictly easier to read, and no
  // overlap is created. Re-running the fix is then a no-op.
  const tight = resolveTooFastSubtitleDurations([
    seg("p", 0, 500, fastText),
    seg("q", 1_500, 3_000, "second"),
  ]);
  assert.equal(tight.tooFastCount, 1);
  assert.deepEqual(tight.extendedIds, ["p"]);
  assert.equal(tight.segments[0]?.end_ms, 1_500);
  assert.equal(countOverlappingSubtitles(tight.segments), 0);
  const tightAgain = resolveTooFastSubtitleDurations(tight.segments);
  assert.deepEqual(tightAgain.extendedIds, []);

  // Exactly-at-threshold lines are never touched (strictly greater only), and
  // blank/degenerate cues are skipped.
  const edge = resolveTooFastSubtitleDurations([
    seg("e1", 0, 1_000, "a".repeat(17)),
    seg("e2", 1_000, 1_000, ""),
  ]);
  assert.equal(edge.tooFastCount, 0);
  assert.deepEqual(edge.extendedIds, []);
  assert.deepEqual(edge.segments.map((s) => [s.id, s.start_ms, s.end_ms]), [
    ["e1", 0, 1_000],
    ["e2", 1_000, 1_000],
  ]);

  // Custom thresholds are honored.
  const strict = resolveTooFastSubtitleDurations(
    [seg("s", 0, 2_000, "a".repeat(30))], // 15 cps
    10
  );
  assert.equal(strict.tooFastCount, 1);
  // Safe duration = ceil(30 / 10 * 1000) = 3000 ms.
  assert.equal(strict.segments[0]?.end_ms, 3_000);

  // Empty input is a safe no-op.
  const empty = resolveTooFastSubtitleDurations([]);
  assert.deepEqual(empty.segments, []);
  assert.deepEqual(empty.extendedIds, []);
  assert.equal(empty.tooFastCount, 0);
});

test("countTooShortSubtitles and resolveTooShortSubtitleDurations hold flash-short cues on screen", () => {
  const seg = (id: string, start: number, end: number, text: string): TranscriptSegment => ({
    id,
    start_ms: start,
    end_ms: end,
    raw_asr: `raw ${id}`,
    llm_draft: null,
    text,
    speaker: null,
    words: [],
  });

  // "Yeah." over 300 ms reads at ~17 cps — under the speed guideline — yet it
  // still flashes off-screen. The minimum-duration rule is what catches it.
  const segments = [
    seg("b", 1_000, 4_000, "all good here"), // 3 s, comfortable
    seg("a", 0, 300, "Yeah."), // flash-short, room to grow
    seg("c", 4_000, 4_400, "Right."), // flash-short, next cue 1 s away
    seg("blank", 5_000, 5_100, "   "), // manual placeholder row, never flagged
  ];
  assert.equal(countTooShortSubtitles(segments), 2);

  // Exactly at the recommended floor is fine; blank rows are never flagged.
  assert.equal(isCueTooShort("Yeah.", 0, 300), true);
  assert.equal(
    isCueTooShort("Yeah.", 0, RECOMMENDED_MIN_CUE_DURATION_MS),
    false
  );
  assert.equal(isCueTooShort("   \n ", 0, 100), false);

  const result = resolveTooShortSubtitleDurations(segments);
  assert.equal(result.tooShortCount, 2);
  assert.deepEqual(result.extendedIds, ["a", "c"]);
  assert.equal(result.segments[1]?.end_ms, 500);
  assert.equal(result.segments[2]?.end_ms, 4_500);
  // Untouched cues keep their identity, input order is preserved, and the input
  // array is never mutated.
  assert.equal(result.segments[0], segments[0]);
  assert.equal(result.segments[3], segments[3]);
  assert.deepEqual(
    result.segments.map((s) => s.id),
    ["b", "a", "c", "blank"]
  );
  assert.equal(segments[1]?.end_ms, 300);
  // After the fix every readable cue clears the minimum and nothing overlaps.
  assert.equal(countTooShortSubtitles(result.segments), 0);
  assert.equal(countOverlappingSubtitles(result.segments), 0);
  // Re-running is a no-op.
  assert.deepEqual(
    resolveTooShortSubtitleDurations(result.segments).extendedIds,
    []
  );

  // Packed cue: the next cue starts inside the minimum window, so there is no
  // room at all — the cue is left alone instead of being stacked on top of its
  // neighbour (and is never shortened).
  const packed = resolveTooShortSubtitleDurations([
    seg("x", 0, 200, "Hi."),
    seg("y", 200, 3_000, "next cue"),
  ]);
  assert.equal(packed.tooShortCount, 1);
  assert.deepEqual(packed.extendedIds, []);
  assert.equal(packed.segments[0]?.end_ms, 200);

  // Partial room: extended flush to the next cue's start — still under the
  // minimum, but a strict improvement, and no overlap is created. Re-running the
  // fix changes nothing further.
  const tight = resolveTooShortSubtitleDurations([
    seg("p", 0, 100, "Okay"),
    seg("q", 400, 3_000, "second"),
  ]);
  assert.deepEqual(tight.extendedIds, ["p"]);
  assert.equal(tight.segments[0]?.end_ms, 400);
  assert.equal(countOverlappingSubtitles(tight.segments), 0);
  assert.deepEqual(
    resolveTooShortSubtitleDurations(tight.segments).extendedIds,
    []
  );

  // A custom minimum is honored, and the hard cue-length floor still wins over
  // an absurdly small request.
  const strict = resolveTooShortSubtitleDurations(
    [seg("s", 0, 800, "Hello there")],
    1_000
  );
  assert.equal(strict.tooShortCount, 1);
  assert.equal(strict.segments[0]?.end_ms, 1_000);
  assert.equal(isCueTooShort("Hi", 0, 50, 10), true); // floored to the min trim length
  assert.equal(isCueTooShort("Hi", 0, MIN_SUBTITLE_TRIM_DURATION_MS, 10), false);

  // Empty input is a safe no-op.
  const empty = resolveTooShortSubtitleDurations([]);
  assert.deepEqual(empty.segments, []);
  assert.deepEqual(empty.extendedIds, []);
  assert.equal(empty.tooShortCount, 0);
  assert.equal(countTooShortSubtitles([]), 0);
});

test("computePlannedCueDurationMs sizes new cues to their planned reading speed", () => {
  // Empty/blank plans keep the classic default duration (clamped to the floor).
  assert.equal(computePlannedCueDurationMs(""), DEFAULT_INSERT_CUE_DURATION_MS);
  assert.equal(computePlannedCueDurationMs("   \n "), DEFAULT_INSERT_CUE_DURATION_MS);

  // 38 readable chars (whitespace runs collapsed) at ~17 cps:
  // ceil(38 / 17 * 1000) + 350 hold = 2880 ms.
  assert.equal(
    computePlannedCueDurationMs("the quick brown fox jumps over the lazy dog"),
    2_880
  );
  // Whitespace collapsing keeps the plan honest for multi-line drafts.
  assert.equal(
    computePlannedCueDurationMs("hello  world\n\nagain"), // 17 chars collapsed
    Math.ceil((17 / 17) * 1000) + 350
  );
  // Tiny plans still get the minimum cue duration, never less ("hi" reads at
  // 468 ms, well under the 100 ms floor — the floor only guards micro-cues).
  assert.equal(computePlannedCueDurationMs("hi"), 468);
  assert.equal(
    computePlannedCueDurationMs("a"),
    Math.max(MIN_SUBTITLE_TRIM_DURATION_MS, Math.ceil(1000 / 17) + 350)
  );
  // Long plans are capped so typing a paragraph doesn't reserve a huge gap.
  assert.equal(computePlannedCueDurationMs("a".repeat(500)), 6_000);
});

test("resizeSegmentToReadingSpeed stretches a retimed cue toward comfortable reading", () => {
  const seg = (id: string, start: number, end: number, text: string): TranscriptSegment => ({
    id,
    start_ms: start,
    end_ms: end,
    raw_asr: `raw ${id}`,
    llm_draft: null,
    text,
    speaker: null,
    words: [],
  });

  // 38 chars at 17 cps → target end = start + ceil(38/17*1000) + 350 = start + 2880.
  // The cue currently ends at 1500 (too fast), so it grows to 3880.
  const fast = resizeSegmentToReadingSpeed(
    seg("a", 1_000, 1_500, "the quick brown fox jumps over the lazy dog"),
    10_000
  );
  assert.notEqual(fast, null);
  assert.equal(fast?.newEndMs, 3_880); // 1000 + ceil(38/17*1000) + 350
  assert.equal(fast?.segment.end_ms, 3_880);
  assert.equal(fast?.segment.start_ms, 1_000);
  // The input segment is never mutated.
  assert.equal(seg("a", 1_000, 1_500, "x").end_ms, 1_500);

  // Never shortens: a cue already at/after the reading-speed end is a no-op.
  assert.equal(
    resizeSegmentToReadingSpeed(
      seg("b", 0, 5_000, "short line"),
      10_000
    ),
    null
  );

  // Capped at maxEndMs (next cue's start) so no overlap can appear, and the
  // cap only applies when it is still an extension.
  const capped = resizeSegmentToReadingSpeed(
    seg("c", 0, 500, "the quick brown fox jumps over the lazy dog"),
    1_800
  );
  assert.equal(capped?.newEndMs, 1_800);
  assert.equal(
    resizeSegmentToReadingSpeed(seg("d", 0, 2_880, "the quick brown fox jumps over the lazy dog"), 1_800),
    null
  );

  // Blank text has nothing to size against.
  assert.equal(resizeSegmentToReadingSpeed(seg("e", 0, 500, "  \n "), 10_000), null);
});

test("countLongSubtitleLines and resolveLongSubtitleLines re-wrap over-long lines at word boundaries", () => {
  const seg = (id: string, start: number, end: number, text: string): TranscriptSegment => ({
    id,
    start_ms: start,
    end_ms: end,
    raw_asr: `raw ${id}`,
    llm_draft: null,
    text,
    speaker: null,
    words: [],
  });

  // The guideline is the ~42 chars-per-line broadcast caption standard.
  assert.equal(RECOMMENDED_MAX_LINE_CHARS, 42);

  // wrapSubtitleLine: short lines pass through trimmed; long lines pack
  // greedily at word boundaries; single-word overflow stays untouched.
  assert.equal(wrapSubtitleLine("  short line  "), "short line");
  assert.equal(wrapSubtitleLine("a".repeat(42)), "a".repeat(42));
  assert.equal(wrapSubtitleLine("a".repeat(43)), "a".repeat(43));
  const wrapped = wrapSubtitleLine("alpha bravo " + "c".repeat(30) + " delta echo");
  assert.equal(wrapped.includes("\n"), true);
  for (const line of wrapped.split("\n")) {
    // Every wrapped line fits, except a single unsplittable long word.
    const words = line.split(" ");
    assert.ok(line.length <= RECOMMENDED_MAX_LINE_CHARS || words.length === 1);
  }

  // Detection: only lines that are both over-long AND breakable at a space.
  const longText = "the quick brown fox " + "x".repeat(30) + " jumps over the lazy dog again";
  const segments = [
    seg("ok", 0, 2_000, "all good here"),
    seg("long", 2_000, 5_000, longText),
    seg("url", 5_000, 7_000, "see https://" + "e".repeat(50) + ".dev for details"),
    seg("multi", 7_000, 9_000, "a".repeat(25) + " " + "b".repeat(30)),
  ];
  assert.equal(countLongSubtitleLines(segments), 3);
  assert.equal(resolveLineTooLong(longText), true);
  // A long line whose overflow word can't break still counts when another
  // breakable line exists; a cue of only one giant word never counts.
  assert.equal(resolveLineTooLong("a".repeat(100)), false);
  assert.equal(resolveLineTooLong("line one\n" + "b".repeat(60)), false);

  const result = resolveLongSubtitleLines(segments);
  assert.equal(result.longCount, 3);
  assert.deepEqual(result.rewrappedIds, ["long", "url", "multi"]);
  // Timings, ids, and untouched cues keep object identity; input is not mutated.
  assert.equal(result.segments[0], segments[0]);
  assert.equal(segments[1]?.text, longText);
  const longSeg = result.segments[1];
  assert.ok(longSeg);
  assert.equal(longSeg.end_ms, 5_000);
  for (const line of longSeg.text.split("\n")) {
    assert.ok(line.length <= RECOMMENDED_MAX_LINE_CHARS || line.split(" ").length === 1);
  }
  // The URL cue's unbreakable word gets its own line; every line the fix
  // produced either fits the guideline or is a single unsplittable word, so
  // re-counting after the fix flags nothing.
  assert.deepEqual(result.segments.map((s) => s.id), ["ok", "long", "url", "multi"]);
  assert.equal(countLongSubtitleLines(result.segments), 0);
  const urlSeg = result.segments[2];
  assert.ok(urlSeg);
  assert.ok(urlSeg.text.split("\n").some((line) => line.startsWith("https://")));
  // Re-running the fix on already-wrapped text is a no-op.
  const again = resolveLongSubtitleLines([
    seg("w1", 0, 1_000, wrapSubtitleLine(longText)),
  ]);
  assert.equal(again.longCount, 0);
  assert.deepEqual(again.rewrappedIds, []);

  // Empty input is a safe no-op.
  const empty = resolveLongSubtitleLines([]);
  assert.deepEqual(empty.segments, []);
  assert.deepEqual(empty.rewrappedIds, []);
  assert.equal(empty.longCount, 0);
});

test("resolveZoomReset clamps the configured default zoom into the slider range", () => {
  // Normal defaults pass through, rounded to whole px/s.
  assert.equal(resolveZoomReset(36), 36);
  assert.equal(resolveZoomReset(100.4), 100);
  assert.equal(resolveZoomReset(100.6), 101);
  // Out-of-range defaults are clamped to the zoom slider bounds.
  assert.equal(resolveZoomReset(4), 32);
  assert.equal(resolveZoomReset(9_999), 240);
  // Unusable settings fall back to a sane 100 px/s.
  assert.equal(resolveZoomReset(Number.NaN), 100);
  assert.equal(resolveZoomReset(Number.POSITIVE_INFINITY), 100);
});

test("resolveZoomToFit spans the full duration across the timeline viewport", () => {
  const header = TIMELINE_HEADER_WIDTH_PX; // 156

  const fit = (viewportWidthPx: number, durationMs: number): number =>
    resolveZoomToFit({ viewportWidthPx, headerWidthPx: header, durationMs });

  // 1044 usable px across a 60s clip => 17.4 px/s, rounded to 17 and
  // clamped up to the 32 px/s slider floor.
  assert.equal(fit(1_200, 60_000), 32);
  // 1044 usable px across a 6s clip => 174 px/s, inside the slider range.
  assert.equal(fit(1_200, 6_000), 174);
  // A huge fit value (2s clip on an ultrawide viewport) clamps to 240 px/s.
  assert.equal(fit(3_000, 2_000), 240);
  // Rounding: 1044 px across 30s is 34.8 px/s, rounded to 35.
  assert.equal(fit(1_200, 30_000), 35);
  // Viewport no wider than the sticky headers, or unusable measurements,
  // fall back to the minimum zoom so the action never zeroes the timeline.
  assert.equal(fit(header, 60_000), 32);
  assert.equal(fit(80, 60_000), 32);
  assert.equal(fit(1_200, 0), 32);
  assert.equal(fit(1_200, -5), 32);
  assert.equal(fit(Number.NaN, 60_000), 32);
  assert.equal(fit(1_200, Number.POSITIVE_INFINITY), 32);

  // Invariant: at the returned zoom (within the slider range) the full
  // duration fits the usable viewport width, unless clamped by the bounds.
  const viewport = 1_200;
  const duration = 45_000;
  const zoom = fit(viewport, duration);
  const contentPx = duration * (zoom / 1000);
  assert.ok(contentPx <= viewport - header || zoom === 32 || zoom === 240);
});

test("computeFollowScrollLeft keeps the playhead in the visible band during playback", () => {
  const header = TIMELINE_HEADER_WIDTH_PX; // 156
  const clientWidth = 800;

  // Playhead comfortably inside the band: no scroll needed.
  assert.equal(
    computeFollowScrollLeft(0, clientWidth, header + 300),
    null
  );
  // Playhead exactly at the right margin boundary is still comfortable.
  assert.equal(
    computeFollowScrollLeft(0, clientWidth, clientWidth - 80),
    null
  );

  // Playhead crossing the right edge scrolls forward one ~60% step,
  // never less than the right margin.
  const stepped = computeFollowScrollLeft(
    0,
    clientWidth,
    clientWidth - 80 + 1
  );
  assert.equal(stepped, Math.round((clientWidth - header) * 0.6));
  assert.ok(stepped !== null && stepped >= 80);

  // Realignment when the playhead is scrolled off under the headers keeps it
  // just visible, and clamps at 0 for content near the timeline start.
  assert.equal(computeFollowScrollLeft(500, clientWidth, header + 100), 100);
  assert.equal(computeFollowScrollLeft(500, clientWidth, 20), 0);

  // Degenerate viewports (collapsed / hidden timeline) never scroll.
  assert.equal(computeFollowScrollLeft(0, 120, 500), null);
  assert.equal(computeFollowScrollLeft(0, Number.NaN, 500), null);
  assert.equal(computeFollowScrollLeft(Number.NaN, clientWidth, 500), null);

  // A custom right margin widens the band: 600px is comfortable by default
  // (boundary 720) but scrolls once the margin pushes the boundary to 560.
  assert.equal(computeFollowScrollLeft(0, clientWidth, 600), null);
  const wideMargin = computeFollowScrollLeft(0, clientWidth, 600, header, 240);
  assert.ok(wideMargin !== null && wideMargin > 0);
});

test("computeSeekRevealScrollLeft jumps a discrete seek straight to the playhead", () => {
  const header = TIMELINE_HEADER_WIDTH_PX; // 156
  const clientWidth = 800;
  // Comfortable band is [scrollLeft + 156, scrollLeft + 720].

  // Playhead already inside the band (including exactly on either edge): the
  // seek must not move the viewport at all.
  assert.equal(computeSeekRevealScrollLeft(0, clientWidth, header + 300), null);
  assert.equal(computeSeekRevealScrollLeft(0, clientWidth, header), null);
  assert.equal(computeSeekRevealScrollLeft(0, clientWidth, clientWidth - 80), null);

  // A jump far down the timeline resolves in ONE minimal step, landing the
  // playhead exactly on the right-margin boundary — not the ~60% stride
  // playback follow uses, which would need many ticks to arrive.
  const farX = header + 5_000;
  const revealed = computeSeekRevealScrollLeft(0, clientWidth, farX);
  assert.equal(revealed, farX - (clientWidth - 80));
  assert.equal(computeFollowScrollLeft(0, clientWidth, farX), 386);
  assert.ok(revealed !== null && revealed > 386);
  // One application is enough: the playhead now sits inside the band.
  if (revealed !== null) {
    const screenX = farX - revealed;
    assert.ok(screenX >= header && screenX <= clientWidth - 80);
  }

  // Playhead scrolled off under the sticky headers realigns just past them,
  // and clamps at 0 for content near the timeline start.
  assert.equal(computeSeekRevealScrollLeft(500, clientWidth, header + 100), 100);
  assert.equal(computeSeekRevealScrollLeft(500, clientWidth, 20), 0);

  // A sub-pixel overshoot is not worth scrolling for.
  assert.equal(computeSeekRevealScrollLeft(0, clientWidth, clientWidth - 80 + 0.4), null);

  // Degenerate viewports (collapsed / hidden timeline) never scroll.
  assert.equal(computeSeekRevealScrollLeft(0, 120, 500), null);
  assert.equal(computeSeekRevealScrollLeft(0, Number.NaN, 500), null);
  assert.equal(computeSeekRevealScrollLeft(Number.NaN, clientWidth, 500), null);

  // A custom right margin narrows the band: 600px is comfortable by default
  // (boundary 720) but needs a reveal once the margin pushes it to 560.
  assert.equal(computeSeekRevealScrollLeft(0, clientWidth, 600), null);
  assert.equal(computeSeekRevealScrollLeft(0, clientWidth, 600, header, 240), 40);
});

test("resolveEscapeStep prioritizes overlays, drawing, and typing over deselect", () => {
  const idle = {
    overlayOpen: false,
    drawingMaskActive: false,
    editing: false,
    hasSelection: true,
  };

  // An open sheet/palette/menu absorbs the Escape press first, even when a
  // line is selected or mask drawing is active.
  assert.equal(
    resolveEscapeStep({ ...idle, overlayOpen: true, drawingMaskActive: true }),
    "close-overlay"
  );

  // With no overlay, an active mask-drawing flow cancels the drag instead of
  // releasing the selection.
  assert.equal(
    resolveEscapeStep({ ...idle, drawingMaskActive: true }),
    "cancel-drawing"
  );

  // While typing in a field the key belongs to the field (blur/cancel), never
  // to the selection.
  assert.equal(resolveEscapeStep({ ...idle, editing: true }), "ignore");
  assert.equal(
    resolveEscapeStep({ ...idle, editing: true, drawingMaskActive: true }),
    "cancel-drawing"
  );

  // Only a fully idle Escape with a selected line clears the selection (the
  // NLE-style deselect).
  assert.equal(resolveEscapeStep(idle), "clear-selection");

  // A fully idle Escape with nothing selected is a no-op.
  assert.equal(
    resolveEscapeStep({ ...idle, hasSelection: false }),
    "ignore"
  );
});

test("resolveCmdCopyShortcut copies the selected line only when native copy yields", () => {
  const idle = {
    editing: false,
    hasTextSelection: false,
    hasSelectedSegment: true,
  };

  // Idle state with a selected subtitle line: ⌘C/Ctrl+C copies that line
  // (parity with the single-key C shortcut).
  assert.equal(resolveCmdCopyShortcut(idle), "copy-selected");

  // While typing in a field the key belongs to the field (native copy of the
  // field's selection), never to the subtitle line.
  assert.equal(
    resolveCmdCopyShortcut({ ...idle, editing: true }),
    "native"
  );

  // A live text selection anywhere on the page (e.g. the export preview code
  // box) keeps the platform's native copy even with a subtitle line selected.
  assert.equal(
    resolveCmdCopyShortcut({ ...idle, hasTextSelection: true }),
    "native"
  );

  // With nothing selected the shortcut is a no-op that leaves the key native.
  assert.equal(
    resolveCmdCopyShortcut({ ...idle, hasSelectedSegment: false }),
    "native"
  );
});

test("isFillerToken matches uh/um/er across punctuation, case, and the Vietnamese pack", () => {
  // The English set the command palette advertises.
  assert.ok(isFillerToken("uh"));
  assert.ok(isFillerToken("um"));
  assert.ok(isFillerToken("er"));
  assert.ok(isFillerToken("UH"));
  assert.ok(isFillerToken("Um"));

  // Punctuation glued to a filler must not hide it: "Um." at the end of a cue
  // and "(uh)" in a bracketed sound note are both fillers.
  assert.ok(isFillerToken("uh."));
  assert.ok(isFillerToken("um,"));
  assert.ok(isFillerToken("er!"));
  assert.ok(isFillerToken("(um)"));
  assert.ok(isFillerToken("…uh"));

  // Vietnamese pack.
  assert.ok(isFillerToken("ờ"));
  assert.ok(isFillerToken("ừm,"));
  assert.ok(isFillerToken("à"));

  // Real words that merely contain or rhyme with a filler are never fillers.
  assert.ok(!isFillerToken("super"));
  assert.ok(!isFillerToken("her"));
  assert.ok(!isFillerToken("uh-huh"));
  assert.ok(!isFillerToken("errs"));
  assert.ok(!isFillerToken("hello"));

  // Pure punctuation carries no filler.
  assert.ok(!isFillerToken("—"));
  assert.ok(!isFillerToken("..."));
  assert.ok(!isFillerToken(""));
});

test("countFillersInText counts every filler occurrence, punctuation included", () => {
  assert.equal(countFillersInText("We shipped it today"), 0);
  assert.equal(countFillersInText("Uh, we shipped it today"), 1);
  assert.equal(countFillersInText("So, um, we shipped it, er, today"), 2);
  // Trailing punctuation on the last filler no longer hides it from the badge.
  assert.equal(countFillersInText("We shipped it, um."), 1);
  // Multi-word Vietnamese fillers count per occurrence.
  assert.equal(countFillersInText("Cái này kiểu như cái kia kiểu khác"), 1);
  assert.equal(countFillersInText("kiểu như thì là"), 2);
  // A phrase glued to punctuation is not the phrase the remover strips, so the
  // badge and the cleanup agree on leaving it alone.
  assert.equal(countFillersInText("Cái này kiểu như."), 0);
  assert.equal(stripFillersText("Cái này kiểu như."), "Cái này kiểu như.");
  // Empty / whitespace-only lines contain nothing.
  assert.equal(countFillersInText(""), 0);
  assert.equal(countFillersInText("   "), 0);
});

test("stripFillersText removes fillers, collapses the gap, and re-capitalizes", () => {
  // Mid-line filler with its comma.
  assert.equal(stripFillersText("Uh, we shipped it"), "We shipped it");
  // Two fillers in one cue.
  assert.equal(stripFillersText("So, um, we shipped it"), "So, we shipped it");
  // Punctuation attached to the filler ("Um." / "(uh)") is removed too.
  assert.equal(stripFillersText("We shipped it, um."), "We shipped it.");
  assert.equal(stripFillersText("(uh) rolling footage"), "Rolling footage");
  // Whitespace left behind by a removal collapses into one space.
  assert.equal(stripFillersText("We   um   shipped it"), "We shipped it");
  // A filler at the very end of the cue leaves the rest of the line intact.
  assert.equal(stripFillersText("We shipped it um"), "We shipped it");
  // Vietnamese pack.
  assert.equal(
    stripFillersText("ờ, hôm nay mình dùng Cursor"),
    "Hôm nay mình dùng Cursor"
  );
  // Brand-name casing and em-dash openings survive the re-capitalization.
  assert.equal(stripFillersText("um, iPhone is great"), "iPhone is great");
  assert.equal(stripFillersText("uh — rolling"), "— Rolling");
  // Real words containing a filler are preserved.
  assert.equal(stripFillersText("The super crew herded them"), "The super crew herded them");
  // A cue made only of fillers collapses to "" so callers can keep the original.
  assert.equal(stripFillersText("Um."), "");
  assert.equal(stripFillersText("uh um"), "");
  // Clean text keeps its first letter capitalized by the shared rule.
  assert.equal(stripFillersText("we shipped it"), "We shipped it");
  // The shared rule capitalizes a non-ASCII first letter in place instead of
  // corrupting the word mid-way (regression: "um éclair" used to yield "éClair").
  assert.equal(stripFillersText("um éclair"), "Éclair");
  assert.equal(stripFillersText(""), "");
});

test("planFillerCleanup rewrites only the cues that change and counts honestly", () => {
  const plan = planFillerCleanup([
    { id: "a", text: "Uh, we shipped it" },
    { id: "b", text: "We shipped it today" },
    { id: "c", text: "Um." },
  ]);

  // Only cue "a" changes; the clean cue and the filler-only cue are left alone,
  // so the toast count (1) matches what the transcript actually lost.
  assert.equal(plan.count, 1);
  assert.deepEqual(plan.changes, [{ id: "a", text: "We shipped it" }]);

  // A cue with two fillers contributes both to the count.
  const multi = planFillerCleanup([
    { id: "x", text: "So, um, we shipped it, er, today" },
  ]);
  assert.equal(multi.count, 2);
  assert.deepEqual(multi.changes, [
    { id: "x", text: "So, we shipped it, today" },
  ]);

  // An empty transcript plans nothing rather than throwing.
  assert.deepEqual(planFillerCleanup([]), { count: 0, changes: [] });
});

function erasureReceipt(
  overrides: Partial<TelemetryErasureReceipt> = {}
): TelemetryErasureReceipt {
  return {
    local_rows_erased: 0,
    opt_in_disabled: false,
    client_id_retired: false,
    server_erasure: "no_endpoint_configured",
    ...overrides,
  };
}

test("resolveTelemetryErasureNotice reports the local wipe as done and counts rows exactly", () => {
  // Zero rows never claims a deletion that did not happen.
  const empty = resolveTelemetryErasureNotice(erasureReceipt());
  assert.equal(empty.tone, "info");
  assert.match(empty.message, /^No queued feedback was stored on this device/);
  assert.ok(!empty.message.includes("Erased"), `unexpected claim: ${empty.message}`);

  // Singular vs plural, and only the clauses the receipt actually earned.
  const one = resolveTelemetryErasureNotice(
    erasureReceipt({
      local_rows_erased: 1,
      opt_in_disabled: true,
      client_id_retired: true,
    })
  );
  assert.equal(one.tone, "info");
  assert.match(one.message, /^Erased 1 queued feedback item, telemetry opt-in is off, your anonymous id was retired/);
  assert.ok(!one.message.includes("2 "), `bad plural in: ${one.message}`);

  const many = resolveTelemetryErasureNotice(
    erasureReceipt({ local_rows_erased: 37, opt_in_disabled: true })
  );
  assert.match(many.message, /^Erased 37 queued feedback items, telemetry opt-in is off/);
  assert.ok(
    !many.message.includes("anonymous id"),
    `unearned claim in: ${many.message}`
  );

  // A nonsense row count degrades to the honest "nothing stored" wording, never NaN.
  const bogus = resolveTelemetryErasureNotice(
    erasureReceipt({ local_rows_erased: Number.NaN })
  );
  assert.match(bogus.message, /^No queued feedback was stored/);
  const negative = resolveTelemetryErasureNotice(
    erasureReceipt({ local_rows_erased: -5 })
  );
  assert.match(negative.message, /^No queued feedback was stored/);
});

test("resolveTelemetryErasureNotice separates a confirmed server erasure from an unconfirmed one", () => {
  const confirmed = resolveTelemetryErasureNotice(
    erasureReceipt({
      local_rows_erased: 4,
      opt_in_disabled: true,
      client_id_retired: true,
      server_erasure: "confirmed",
    })
  );
  assert.equal(confirmed.tone, "info");
  assert.match(
    confirmed.message,
    /the configured endpoint confirmed erasure\.$/
  );

  // No endpoint means nothing was ever uploaded, so the message says so instead of
  // leaving the user wondering whether a server still holds their data.
  const offline = resolveTelemetryErasureNotice(
    erasureReceipt({ local_rows_erased: 2, opt_in_disabled: true })
  );
  assert.equal(offline.tone, "info");
  assert.match(
    offline.message,
    /no telemetry endpoint is configured, so nothing was ever uploaded\.$/
  );

  // A rejected server call is a *warning*, and still states the local data is gone:
  // the wipe already happened, so an error tone would misreport the outcome.
  const failed = resolveTelemetryErasureNotice(
    erasureReceipt({
      local_rows_erased: 9,
      opt_in_disabled: true,
      client_id_retired: true,
      server_erasure: "failed",
    })
  );
  assert.equal(failed.tone, "warning");
  assert.match(failed.message, /^Erased 9 queued feedback items, telemetry opt-in is off, your anonymous id was retired\./);
  assert.match(
    failed.message,
    /could not confirm server-side erasure .* local data is already gone/
  );
});

// ============================================================================
// Local model cache integrity (Settings → Models digest sweep)
// ============================================================================

function integrityReport(
  overrides: Partial<ModelIntegrityLike> & { task: string; state: string }
): ModelIntegrityLike {
  return {
    display_name: `${overrides.task} weights`,
    expected_sha256: "a".repeat(64),
    actual_sha256: "a".repeat(64),
    bytes_on_disk: 2048,
    ...overrides,
  };
}

test("summarizeModelIntegrity tallies every verdict without dropping rows", () => {
  const summary = summarizeModelIntegrity([
    integrityReport({ task: "asr", state: "verified" }),
    integrityReport({ task: "vad", state: "verified" }),
    integrityReport({
      task: "face_detector",
      state: "corrupted",
      actual_sha256: "b".repeat(64),
    }),
    integrityReport({
      task: "face_embedder",
      state: "corrupted",
      actual_sha256: "c".repeat(64),
    }),
    integrityReport({ task: "plate_detector", state: "unpinned", expected_sha256: null }),
    integrityReport({ task: "screen_ocr_det", state: "missing", actual_sha256: null }),
  ]);

  assert.deepEqual(summary, {
    verified: 2,
    corrupted: 2,
    unpinned: 1,
    missing: 1,
    corruptedTasks: ["face_detector", "face_embedder"],
  });
});

test("summarizeModelIntegrity treats an unknown verdict as corrupt, never as healthy", () => {
  // A newer host can add a verdict this build has never seen; assuming it is fine would
  // render a cache we cannot vouch for as verified.
  const summary = summarizeModelIntegrity([
    integrityReport({ task: "asr", state: "quarantined" }),
  ]);

  assert.equal(summary.corrupted, 1);
  assert.equal(summary.verified, 0);
  assert.deepEqual(summary.corruptedTasks, ["asr"]);
});

test("summarizeModelIntegrity on an empty cache reports nothing to check", () => {
  assert.deepEqual(summarizeModelIntegrity([]), {
    verified: 0,
    corrupted: 0,
    unpinned: 0,
    missing: 0,
    corruptedTasks: [],
  });
});

test("resolveModelIntegrityBadge shows a verdict only for cached models", () => {
  assert.equal(resolveModelIntegrityBadge(null), null);
  // Nothing on disk: there is no digest to have verified, so no chip is drawn.
  assert.equal(
    resolveModelIntegrityBadge(
      integrityReport({ task: "asr", state: "missing", actual_sha256: null })
    ),
    null
  );

  const verified = resolveModelIntegrityBadge(
    integrityReport({ task: "asr", state: "verified" })
  );
  assert.equal(verified?.tone, "ok");
  assert.equal(verified?.label, "Digest OK");

  const corrupted = resolveModelIntegrityBadge(
    integrityReport({ task: "asr", state: "corrupted", actual_sha256: "f".repeat(64) })
  );
  assert.equal(corrupted?.tone, "danger");
  assert.equal(corrupted?.label, "Corrupt");
  // The chip has to name both digests, otherwise "Corrupt" is not actionable.
  assert.match(corrupted?.detail ?? "", /^Cache holds f{12}…/);
  assert.match(corrupted?.detail ?? "", /a{12}…/);

  const unpinned = resolveModelIntegrityBadge(
    integrityReport({ task: "text_fixer", state: "unpinned", expected_sha256: "" })
  );
  assert.equal(unpinned?.tone, "muted");
  assert.match(unpinned?.detail ?? "", /pins no digest/);
});

test("resolveModelIntegrityNotice never reports a corrupt cache as clean", () => {
  const clean = resolveModelIntegrityNotice(
    summarizeModelIntegrity([integrityReport({ task: "asr", state: "verified" })])
  );
  assert.equal(clean.tone, "success");
  assert.match(clean.message, /^The 1 cached model matches its pinned SHA-256 digest\.$/);

  const corrupt = resolveModelIntegrityNotice(
    summarizeModelIntegrity([
      integrityReport({ task: "asr", state: "verified" }),
      integrityReport({
        task: "face_detector",
        state: "corrupted",
        actual_sha256: "b".repeat(64),
      }),
    ])
  );
  assert.equal(corrupt.tone, "warning");
  assert.match(corrupt.message, /^1 cached model failed its SHA-256 check/);
  assert.match(corrupt.message, /press Repair to re-download it\.$/);

  const nothingCached = resolveModelIntegrityNotice(summarizeModelIntegrity([]));
  assert.equal(nothingCached.tone, "info");
  assert.match(nothingCached.message, /No cached models to check yet/);
});

// ---------------------------------------------------------------------------
// Speaker-label repair (the Subtitles inspector's input-boundary clamp)
// ---------------------------------------------------------------------------

test("sanitizeSpeakerLabel clips to the 64-code-point voice-span cap", () => {
  assert.equal(sanitizeSpeakerLabel("A".repeat(70)), "A".repeat(64));
  // The cap counts code points, not UTF-16 units (Rust `chars().count()`):
  // 70 surrogate-pair emoji clip to 64 emoji, never mid-pair.
  const clipped = sanitizeSpeakerLabel("👩".repeat(70));
  assert.equal(clipped, "👩".repeat(64));
  assert.equal(clipped?.length, 128);
});

test("sanitizeSpeakerLabel strips angle brackets and control characters", () => {
  assert.equal(sanitizeSpeakerLabel("A<B>C"), "ABC");
  assert.equal(sanitizeSpeakerLabel("Ho\u0085st"), "Host"); // NEL (C1 range)
  assert.equal(sanitizeSpeakerLabel("\tHost\n"), "Host");
  assert.equal(sanitizeSpeakerLabel("<  >"), null);
});

test("sanitizeSpeakerLabel trims and returns null when nothing remains", () => {
  assert.equal(sanitizeSpeakerLabel("  Host  "), "Host");
  assert.equal(sanitizeSpeakerLabel(""), null);
  assert.equal(sanitizeSpeakerLabel("   \t  "), null);
  assert.equal(sanitizeSpeakerLabel("\u0000\u0001\u007f"), null);
});
