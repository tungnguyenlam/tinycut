import assert from "node:assert/strict";
import test from "node:test";
import type { TranscriptSegment } from "../src/bindings.ts";
import { buildKaraokeLine } from "../src/domainExt.ts";

function seg(text: string, words: TranscriptSegment["words"]): TranscriptSegment {
  return {
    id: "00000000-0000-0000-0000-000000000001",
    start_ms: 1_000,
    end_ms: 5_000,
    raw_asr: text,
    llm_draft: null,
    text,
    speaker: null,
    words,
  };
}

function word(w: string, startMs: number, endMs: number) {
  return { word: w, start_ms: startMs, end_ms: endMs, confidence: 0.9 };
}

test("karaoke: no word timings falls back to plain text (null)", () => {
  assert.equal(buildKaraokeLine(seg("hello world", []), 2_000), null);
});

test("karaoke: token count mismatch after an LLM rewrap falls back to null", () => {
  // Two timed words but three text tokens: timings no longer map word-for-word.
  const s = seg("clean up this mess", [
    word("clean", 1_000, 1_400),
    word("up", 1_400, 1_800),
  ]);
  assert.equal(buildKaraokeLine(s, 1_500), null);
});

test("karaoke: empty text with words present falls back to null", () => {
  const s = seg("   ", [word("uh", 1_000, 1_200)]);
  assert.equal(buildKaraokeLine(s, 1_100), null);
});

test("karaoke: chunks reassemble the exact line text, punctuation attached", () => {
  const s = seg("Hello there, world!", [
    word("Hello", 1_000, 1_300),
    word("there,", 1_300, 1_700),
    word("world!", 1_700, 2_100),
  ]);
  const line = buildKaraokeLine(s, 1_500);
  assert.ok(line);
  assert.equal(line.chunks.map((c) => c.text).join(""), s.text);
  const wordChunks = line.chunks.filter((c) => c.isWord);
  assert.deepEqual(
    wordChunks.map((c) => c.text),
    ["Hello", "there,", "world!"]
  );
  assert.deepEqual(
    wordChunks.map((c) => c.wordIndex),
    [0, 1, 2]
  );
});

test("karaoke: line breaks and multi-space gaps survive as gap chunks", () => {
  const s = seg("one\ntwo  three", [
    word("one", 1_000, 1_200),
    word("two", 1_200, 1_400),
    word("three", 1_400, 1_600),
  ]);
  const line = buildKaraokeLine(s, 1_300);
  assert.ok(line);
  assert.equal(line.chunks.map((c) => c.text).join(""), s.text);
  const gaps = line.chunks.filter((c) => !c.isWord);
  assert.deepEqual(
    gaps.map((g) => g.text),
    ["\n", "  "]
  );
});

test("karaoke: active word tracks the playhead, null before the first word", () => {
  const s = seg("alpha beta gamma", [
    word("alpha", 1_000, 2_000),
    word("beta", 2_000, 3_000),
    word("gamma", 3_000, 4_000),
  ]);
  // Before the first word starts: nothing highlighted yet.
  assert.equal(buildKaraokeLine(s, 900)?.activeWordIndex, null);
  assert.equal(buildKaraokeLine(s, 1_000)?.activeWordIndex, 0);
  // Gaps between words stay on the previous word (karaoke feel).
  assert.equal(buildKaraokeLine(s, 2_500)?.activeWordIndex, 1);
  assert.equal(buildKaraokeLine(s, 3_999)?.activeWordIndex, 2);
  // Past the line: the last word remains lit.
  assert.equal(buildKaraokeLine(s, 9_999)?.activeWordIndex, 2);
});

test("karaoke: a zero-length word window still lights at its start", () => {
  const s = seg("uh-huh yes", [
    word("uh-huh", 1_000, 1_000),
    word("yes", 1_000, 1_400),
  ]);
  assert.equal(buildKaraokeLine(s, 1_000)?.activeWordIndex, 1);
  assert.equal(buildKaraokeLine(s, 999)?.activeWordIndex, null);
});

test("karaoke: merged cue with out-of-order word timings lights the spoken word", () => {
  // mergeTranscriptSegments concatenates a contained line's word timings onto
  // its parent's, so the merged cue's `words` are not in time order. The active
  // word must be the one whose start is latest at or before the playhead — not
  // whatever the last time-ordered scan happens to reach before a later start.
  // Mirrors the merge test's cur [0,5000] + contained [1000,3000] shape.
  const s = seg("the fox jumps over", [
    word("the", 0, 400),
    word("fox", 4_200, 5_000),
    word("jumps", 1_000, 1_800),
    word("over", 1_900, 3_000),
  ]);
  // Playhead inside the contained line ("jumps"/"over" at 1000–3000): the old
  // scan broke at "fox" (4200) and lit "the" (0) instead.
  assert.equal(buildKaraokeLine(s, 1_500)?.activeWordIndex, 2);
  assert.equal(buildKaraokeLine(s, 2_500)?.activeWordIndex, 3);
  // Playhead before any contained word but after the parent's first word still
  // lands on the latest start at or before the playhead.
  assert.equal(buildKaraokeLine(s, 600)?.activeWordIndex, 0);
  // Past every word: the latest-starting word ("fox" at 4200) remains lit.
  assert.equal(buildKaraokeLine(s, 9_999)?.activeWordIndex, 1);
});