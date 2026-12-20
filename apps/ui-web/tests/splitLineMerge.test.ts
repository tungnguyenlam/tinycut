/**
 * One-click "merge split lines" cleanup.
 *
 * ASR window seams cut single sentences into adjacent cues. The planner
 * folds a pair back together only when the cues are in the same breath
 * (gap ≤ SPLIT_MERGE_MAX_GAP_MS), the speakers match, and the earlier line
 * has not finished the sentence yet — so real pauses, speaker changes, and
 * completed sentences are never collapsed. The risky parts are all pure:
 *
 *  - chaining: A + B + C in one breath becomes ONE cue,
 *  - sentence-final punctuation (with glued quotes/brackets) is a boundary,
 *  - blank placeholder rows break the chain and are never absorbed,
 *  - time-reversed list neighbours (possible after an Alt+↑/↓ reorder) are
 *    never folded — their negative "gap" must not read as same-breath,
 *  - untouched lines keep object identity so open textareas don't churn,
 *  - the source array is never mutated,
 *  - the inspector badge count equals the planner's merge count, and the
 *    state action / palette entry are actually wired to the planner.
 */
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
  SPLIT_MERGE_MAX_GAP_MS,
  countSplitLineMerges,
  planSplitLineMerges,
} from "../src/domainExt.ts";
import type { TranscriptSegment } from "../src/bindings.ts";

const srcDir = fileURLToPath(new URL("../src/", import.meta.url));
const readSrc = (f: string): string => readFileSync(srcDir + f, "utf8");

function seg(
  id: string,
  text: string,
  startMs: number,
  endMs: number,
  speaker: string | null = null,
): TranscriptSegment {
  return {
    id,
    start_ms: startMs,
    end_ms: endMs,
    raw_asr: `raw ${text}`,
    llm_draft: null,
    text,
    speaker,
    words: [{ word: text, start_ms: startMs, end_ms: endMs, confidence: 0.9 }],
  };
}

// ---------------------------------------------------------------------------
// Planner behaviour
// ---------------------------------------------------------------------------

test("folds an ASR seam inside one sentence", () => {
  const plan = planSplitLineMerges([
    seg("a", "the quick brown fox", 0, 1_500),
    seg("b", "jumps over the lazy dog", 1_600, 3_000),
  ]);
  assert.equal(plan.merges.length, 1);
  assert.deepEqual(plan.merges[0], { keptId: "a", removedId: "b" });
  assert.equal(plan.segments.length, 1);
  const merged = plan.segments[0] as TranscriptSegment;
  assert.equal(merged.id, "a");
  assert.equal(merged.text, "the quick brown fox jumps over the lazy dog");
  assert.equal(merged.end_ms, 3_000);
  // Text, raw ASR, and word timings all join.
  assert.equal(merged.raw_asr, "raw the quick brown fox raw jumps over the lazy dog");
  assert.equal(merged.words.length, 2);
});

test("chains three cues of one breath into a single line", () => {
  const plan = planSplitLineMerges([
    seg("a", "in the beginning", 0, 1_000),
    seg("b", "the universe", 1_100, 2_000),
    seg("c", "was created", 2_050, 3_000),
  ]);
  assert.equal(plan.merges.length, 2);
  assert.equal(plan.segments.length, 1);
  assert.equal(
    (plan.segments[0] as TranscriptSegment).text,
    "in the beginning the universe was created",
  );
});

test("never merges across a real pause", () => {
  const gap = SPLIT_MERGE_MAX_GAP_MS + 1;
  const plan = planSplitLineMerges([
    seg("a", "hello everyone", 0, 1_000),
    seg("b", "welcome back", 1_000 + gap, 2_500),
  ]);
  assert.equal(plan.merges.length, 0);
  assert.equal(plan.segments.length, 2);
});

test("a gap of exactly the bound still merges", () => {
  const plan = planSplitLineMerges([
    seg("a", "hello everyone", 0, 1_000),
    seg("b", "welcome back", 1_000 + SPLIT_MERGE_MAX_GAP_MS, 2_500),
  ]);
  assert.equal(plan.merges.length, 1);
});

test("overlapping cues count as the same breath", () => {
  const plan = planSplitLineMerges([
    seg("a", "hello everyone", 0, 2_000),
    seg("b", "welcome back", 1_500, 3_000),
  ]);
  assert.equal(plan.merges.length, 1);
});

test("a contained following line merges without shrinking the kept cue", () => {
  // The planner folds overlapping cues on purpose ("same breath"), but the
  // merged cue must span BOTH parts: a following line temporally contained in
  // the earlier one (ASR overlap, hand trim, drag, reorder) must never pull
  // the kept cue's end backwards. Merging b [1000,3000] into a [0,5000] keeps
  // the end at 5000 — the later of the two — instead of regressing to 3000
  // and stranding a's tail (and a's word timings) past the claimed end.
  const plan = planSplitLineMerges([
    seg("a", "the quick brown fox", 0, 5_000),
    seg("b", "jumps over", 1_000, 3_000),
  ]);
  assert.equal(plan.merges.length, 1);
  const merged = plan.segments[0] as TranscriptSegment;
  assert.equal(merged.id, "a");
  assert.equal(merged.start_ms, 0);
  assert.equal(merged.end_ms, 5_000);
  assert.equal(merged.text, "the quick brown fox jumps over");
  assert.equal(merged.words.length, 2);
  for (const word of merged.words) {
    assert.ok(word.end_ms <= merged.end_ms, "no word past the merged cue end");
  }
});

test("time-reversed list neighbours are never merged", () => {
  // Alt+↑/↓ reordering can leave list-adjacent lines time-reversed. Their
  // gap reads as negative — the same-breath check alone would fold them —
  // but the merge keeps prev's start, takes seg's end, and joins
  // prev.text + seg.text, so a reversed pair must be refused: merging it
  // would produce an inverted cue with the two texts in playback-wrong order.
  const plan = planSplitLineMerges([
    seg("b", "how are you", 1_000, 2_000),
    seg("a", "hello there", 0, 1_000),
    seg("c", "fine thanks", 2_000, 3_000),
  ]);
  assert.deepEqual(plan.merges, []);
  assert.equal(plan.segments.length, 3);

  // A partially reversed pair is refused too: b [1000,2000] followed by
  // a [500,1500] runs backwards in time even though the windows overlap.
  const partial = planSplitLineMerges([
    seg("b", "how are you", 1_000, 2_000),
    seg("a", "hello there", 500, 1_500),
  ]);
  assert.deepEqual(partial.merges, []);

  // A genuine ASR seam still folds when other lines were reordered around
  // it: x is time-reversed against a (refused), but a [0,1000] + b
  // [1100,2000] run forwards and share one breath.
  const seam = planSplitLineMerges([
    seg("x", "unrelated line", 5_000, 6_000),
    seg("a", "the quick brown fox", 0, 1_000),
    seg("b", "jumps over the lazy dog", 1_100, 2_000),
  ]);
  assert.deepEqual(seam.merges, [{ keptId: "a", removedId: "b" }]);
});

test("sentence-final punctuation is a boundary, quotes and brackets included", () => {
  const boundaries = ["said the fox.", "Stop!", "Really?", "wait…", 'he said "go."', "done!)"];
  for (const text of boundaries) {
    const plan = planSplitLineMerges([
      seg("a", text, 0, 1_000),
      seg("b", "next line here", 1_050, 2_000),
    ]);
    assert.equal(plan.merges.length, 0, `"${text}" must block the merge`);
  }
});

test("commas and colons are continuations, not sentence ends", () => {
  for (const text of ["the fox,", "note:", "hello"]) {
    const plan = planSplitLineMerges([
      seg("a", text, 0, 1_000),
      seg("b", "kept going", 1_050, 2_000),
    ]);
    assert.equal(plan.merges.length, 1, `"${text}" must not block the merge`);
  }
});

test("a speaker change breaks the merge even mid-sentence", () => {
  const plan = planSplitLineMerges([
    seg("a", "as I mentioned earlier,", 0, 1_000, "Alice"),
    seg("b", "let me add one thing", 1_050, 2_000, "Bob"),
  ]);
  assert.equal(plan.merges.length, 0);
});

test("the same speaker name merges case-insensitively", () => {
  const plan = planSplitLineMerges([
    seg("a", "as I mentioned earlier,", 0, 1_000, "Alice"),
    seg("b", "let me add one thing", 1_050, 2_000, "alice"),
  ]);
  assert.equal(plan.merges.length, 1);
});

test("blank placeholder rows break the chain and are never absorbed", () => {
  const plan = planSplitLineMerges([
    seg("a", "first half", 0, 1_000),
    seg("gap", "", 1_050, 1_500),
    seg("b", "second half", 1_550, 2_500),
  ]);
  assert.equal(plan.merges.length, 0);
  assert.equal(plan.segments.length, 3);
});

test("an empty earlier line does not absorb a following text line", () => {
  const plan = planSplitLineMerges([
    seg("a", "", 0, 1_000),
    seg("b", "second half", 1_050, 2_500),
  ]);
  assert.equal(plan.merges.length, 0);
});

test("untouched lines keep object identity and the input is never mutated", () => {
  const a = seg("a", "first half", 0, 1_000);
  const b = seg("b", "jumps in", 1_050, 2_000);
  const c = seg("c", "after a long pause here", 5_000, 6_000);
  const input = [a, b, c];
  const snapshot = input.map((s) => ({ ...s }));
  const plan = planSplitLineMerges(input);
  assert.equal(plan.segments[1], c, "untouched line keeps identity");
  assert.deepEqual(input, snapshot, "input array untouched");
});

test("no splits, no merges: an empty and a single-line transcript plan cleanly", () => {
  assert.deepEqual(planSplitLineMerges([]).merges, []);
  const one = [seg("a", "solo line", 0, 1_000)];
  const plan = planSplitLineMerges(one);
  assert.equal(plan.merges.length, 0);
  assert.deepEqual(plan.segments, one);
});

// ---------------------------------------------------------------------------
// Badge + wiring
// ---------------------------------------------------------------------------

test("countSplitLineMerges matches the planner", () => {
  const segs = [
    seg("a", "one two", 0, 1_000),
    seg("b", "three four", 1_050, 2_000),
    seg("c", "five six.", 2_050, 3_000),
    seg("d", "seven eight", 3_050, 4_000),
  ];
  assert.equal(countSplitLineMerges(segs), planSplitLineMerges(segs).merges.length);
  // a+b+c chain into one cue (no sentence end until c's period), d is a boundary.
  assert.equal(countSplitLineMerges(segs), 2);
});

test("inspector badge, state action, and palette entry are wired to the planner", () => {
  const inspector = readSrc("components/SubtitlesInspector.tsx");
  assert.ok(inspector.includes("countSplitLineMerges"), "inspector imports the counter");
  assert.ok(inspector.includes("mergeSplitSubtitleLines"), "inspector button calls the action");
  assert.ok(inspector.includes("Splits ("), "inspector shows the Splits badge");

  const state = readSrc("state.ts");
  assert.ok(state.includes("planSplitLineMerges"), "state imports the planner");
  assert.ok(state.includes("function mergeSplitSubtitleLines"), "state defines the action");
  assert.ok(state.includes("Merge mid-sentence split subtitle lines"), "undo step is named");
  // Beep arming transfers to the surviving cue instead of being dropped.
  assert.ok(state.includes("keptOf.get(id)"), "absorbed beep arms transfer to the kept cue");

  const palette = readSrc("components/CommandPalette.tsx");
  assert.ok(palette.includes("merge-split-subtitles"), "palette command exists");
  assert.ok(palette.includes("state.mergeSplitSubtitleLines()"), "palette runs the action");
});

test("the surviving cue inherits the absorbed line's beep arm", () => {
  // Simulated state transfer: arm on the absorbed id must land on the kept id.
  const plan = planSplitLineMerges([
    seg("a", "call me on", 0, 1_000),
    seg("b", "my private line", 1_050, 2_000),
  ]);
  const keptOf = new Map(plan.merges.map((m) => [m.removedId, m.keptId]));
  const beeped = new Set(["b"]);
  const next = new Set(beeped);
  for (const id of [...next]) {
    if (plan.removedIds.includes(id)) {
      next.delete(id);
      const keptId = keptOf.get(id);
      if (keptId) next.add(keptId);
    }
  }
  assert.deepEqual([...next], ["a"]);
});