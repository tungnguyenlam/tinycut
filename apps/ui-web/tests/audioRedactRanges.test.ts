/**
 * Whole-cue vs narrowed censor windows for the FFmpeg audio-redaction ranges
 * (`buildAudioRedactionRanges` — the pure builder behind the export choke
 * point's beep/mute windows).
 *
 * The deep invariant under test: word-level narrowing is only sound when the
 * cue's effective Spoken PII label is *purely machine-detected*, because
 * `detectSpokenPiiSpans` can only ever point at words the detector itself
 * recognizes. A manual override (a flagged missed PII like a name, or a
 * deliberate manual beep on a dismissed line) asserts PII the span map cannot
 * locate — narrowing there would beep the machine-recognized number while the
 * user-asserted word speaks on un-beeped audio, breaking the Pillar-3
 * zero-leak promise with the very label the user added.
 */
import test from "node:test";
import assert from "node:assert/strict";
import type { TranscriptSegment } from "../src/bindings.ts";
import {
  buildAudioRedactionRanges,
} from "../src/domainExt.ts";

/** Builds a segment whose every whitespace token owns an even word timing. */
function seg(id: string, text: string, bounds: [number, number] = [0, 60_000]): TranscriptSegment {
  const span = bounds[1] - bounds[0];
  const n = text.split(/\s+/).length;
  const words = text.split(/\s+/).map((w, i) => {
    const start = bounds[0] + Math.floor((span * i) / Math.max(n, 1));
    const end = bounds[0] + Math.floor((span * (i + 1)) / Math.max(n, 1));
    return { word: w, start_ms: start, end_ms: Math.max(end, start + 1), confidence: 1 };
  });
  return {
    id,
    start_ms: bounds[0],
    end_ms: bounds[1],
    raw_asr: text,
    llm_draft: null,
    text,
    speaker: null,
    words,
  };
}

const MIXED_TEXT =
  "anyway my number is 0912 345 678 and my daughter name is linh";

test("a machine-only armed cue still narrows to its PII words", () => {
  const s = seg("s1", MIXED_TEXT, [1_000, 9_000]);
  const ranges = buildAudioRedactionRanges([s], ["s1"], {}, "beep");
  assert.equal(ranges.length, 1);
  const r = ranges[0]!;
  assert.equal(r.mode, "beep");
  // Narrowed: strictly inside the cue bounds, not the whole 1s–9s window.
  assert.ok(r.start_ms > s.start_ms, `start not narrowed: ${r.start_ms}`);
  assert.ok(r.end_ms < s.end_ms, `end not narrowed: ${r.end_ms}`);
});

test("a manual_added override on a machine-span cue keeps the WHOLE cue window", () => {
  // Regression: the old builder narrowed to the machine phone span only, so
  // the manually flagged name ("linh" — exactly the kind of word the detector
  // cannot know) spoke on un-beeped audio while the line was armed for redaction.
  const s = seg("s1", MIXED_TEXT, [1_000, 9_000]);
  const ranges = buildAudioRedactionRanges(
    [s],
    ["s1"],
    { s1: "Name" },
    "beep"
  );
  assert.equal(ranges.length, 1);
  assert.equal(ranges[0]!.start_ms, s.start_ms);
  assert.equal(ranges[0]!.end_ms, s.end_ms);
  assert.equal(ranges[0]!.mode, "beep");
});

test("a manual_added cue the machine never flags keeps the whole cue window", () => {
  const s = seg("s1", "please welcome our sponsor linda tran tonight", [
    500, 4_000,
  ]);
  const ranges = buildAudioRedactionRanges(
    [s],
    ["s1"],
    { s1: "Name" },
    "mute"
  );
  assert.equal(ranges.length, 1);
  assert.equal(ranges[0]!.start_ms, 500);
  assert.equal(ranges[0]!.end_ms, 4_000);
  assert.equal(ranges[0]!.mode, "mute");
});

test("a deliberate manual beep on a dismissed line keeps the whole cue window", () => {
  // manual_dismissed has no trustworthy span set at all (the user says the
  // machine hit is not PII), so "beep this line" reads as the whole cue.
  const s = seg("s1", MIXED_TEXT, [2_000, 8_000]);
  const ranges = buildAudioRedactionRanges(
    [s],
    ["s1"],
    { s1: null },
    "mute"
  );
  assert.equal(ranges.length, 1);
  assert.equal(ranges[0]!.start_ms, 2_000);
  assert.equal(ranges[0]!.end_ms, 8_000);
});

test("unarmed, zero-length, and missing cues never produce a range", () => {
  const armed = seg("s2", "call 0912 345 678 now", [1_000, 5_000]);
  const unarmed = seg("s1", "call 0912 345 678 now", [6_000, 9_000]);
  const zeroLen = seg("s3", "hello world", [3_000, 3_000]);
  const ranges = buildAudioRedactionRanges(
    [armed, unarmed, zeroLen],
    ["s2", "s3", "missing"],
    {},
    "beep"
  );
  assert.equal(ranges.length, 1);
  assert.equal(ranges[0]!.start_ms >= 1_000, true);
});

test("ranges come back sorted by start time with the requested mode", () => {
  const a = seg("a", "email me at tung@example dot com okay", [5_000, 8_000]);
  const b = seg("b", "or dial 0912 345 678 today", [1_000, 4_000]);
  const ranges = buildAudioRedactionRanges([a, b], ["a", "b"], {}, "mute");
  assert.equal(ranges.length, 2);
  // Both cues narrow inside their own bounds, so ordering is what the
  // builder must guarantee: sorted by start, each within its segment span.
  assert.ok(ranges[0]!.start_ms >= 1_000 && ranges[0]!.end_ms <= 4_000);
  assert.ok(ranges[1]!.start_ms >= 5_000 && ranges[1]!.end_ms <= 8_000);
  assert.ok(ranges[0]!.start_ms < ranges[1]!.start_ms);
  assert.ok(ranges.every((r) => r.mode === "mute"));
});