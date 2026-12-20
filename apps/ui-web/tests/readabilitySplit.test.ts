import assert from "node:assert/strict";
import test from "node:test";
import {
  RECOMMENDED_MAX_CUE_LINES,
  RECOMMENDED_MAX_LINE_CHARS,
  proportionalBoundaries,
  renderExportLocal,
  splitCuesForReadability,
} from "../src/domainExt.ts";
import type { MediaRef, Transcript, TranscriptSegment, WordTiming } from "../src/bindings.ts";

function seg(
  text: string,
  start_ms: number,
  end_ms: number,
  speaker: string | null = null,
  words: WordTiming[] = []
): TranscriptSegment {
  return {
    id: `seg-${start_ms}-${end_ms}`,
    start_ms,
    end_ms,
    raw_asr: "",
    llm_draft: null,
    text,
    speaker,
    words,
  };
}

function tr(segments: TranscriptSegment[], locale = "en-US"): Transcript {
  return {
    locale,
    asr_model_version: "t",
    llm_model_version: null,
    segments,
  };
}

const media: MediaRef = {
  id: "m",
  path: "/tmp/demo.mp4",
  duration_ms: 30_000,
  width: 1920,
  height: 1080,
  fps: 30,
};

const cp = (s: string): number => [...s].length;

test("the readability pass leaves fitting cues byte-for-byte unchanged", () => {
  const transcript = tr([
    seg("First line here\nSecond line", 0, 1_000),
    seg("https://example.com/a/very/long/unbroken/url/path/segment", 1_000, 2_000),
  ]);
  const cues = splitCuesForReadability(transcript);
  assert.equal(cues.length, 2);
  // Manual breaks and an unbreakable over-long word are never reflowed.
  assert.deepEqual(cues[0].lines, ["First line here", "Second line"]);
  assert.deepEqual(cues[1].lines, [
    "https://example.com/a/very/long/unbroken/url/path/segment",
  ]);
  const srt = renderExportLocal(transcript, media, "srt");
  assert.ok(srt.includes("00:00:00,000 --> 00:00:01,000\nFirst line here\nSecond line\n\n"));
});

test("a long single-line utterance splits into consecutive readable cues", () => {
  const text =
    "the quick brown fox jumps over the lazy dog while the creator keeps talking for a very long time indeed";
  assert.ok(cp(text) > 100);
  const transcript = tr([seg(text, 1_000, 9_000)]);
  const srt = renderExportLocal(transcript, media, "srt");
  const blocks = srt.split("\n\n").filter((b) => b.length > 0);
  assert.ok(blocks.length >= 2, "expected the cue to split");
  let prevEnd: number | null = null;
  blocks.forEach((block, i) => {
    const [index, times, ...body] = block.split("\n");
    assert.equal(index, String(i + 1));
    const [start, end] = times.split(" --> ");
    assert.ok(body.length <= 2, `cue ${i + 1} has ${body.length} lines`);
    for (const line of body) {
      assert.ok(cp(line) <= RECOMMENDED_MAX_LINE_CHARS, `line too long: ${line}`);
    }
    const startMs = srtMs(start);
    const endMs = srtMs(end);
    assert.ok(endMs > startMs);
    if (prevEnd === null) assert.equal(startMs, 1_000);
    else assert.equal(startMs, prevEnd);
    assert.ok(endMs <= 9_000);
    prevEnd = endMs;
  });
  assert.equal(prevEnd, 9_000);
});

function srtMs(tc: string): number {
  const [hms, ms] = tc.split(",");
  const [h, m, s] = hms.split(":").map(Number);
  return h * 3_600_000 + m * 60_000 + s * 1_000 + Number(ms);
}

test("ASR word timings give each split part its exact span", () => {
  const wordsText = [
    "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota",
    "kappa", "lambda", "mu", "nu", "xi", "omicron", "pi", "rho", "sigma",
  ];
  const words: WordTiming[] = wordsText.map((word, i) => ({
    word,
    start_ms: 2_000 + i * 400,
    end_ms: 2_000 + i * 400 + 350,
    confidence: 0.9,
  }));
  const transcript = tr([seg(wordsText.join(" "), 2_000, 9_150, null, words)]);
  const cues = splitCuesForReadability(transcript);
  assert.ok(cues.length >= 2);
  for (let i = 1; i < cues.length; i += 1) {
    assert.ok(cues[i].start_ms >= cues[i - 1].end_ms, "parts never overlap");
    assert.ok(cues[i].start_ms > cues[i - 1].start_ms, "parts advance");
  }
  assert.equal(cues[0].start_ms, 2_000);
  assert.equal(cues[cues.length - 1].end_ms, 9_150);
  // The words of every part print in order with no loss or duplication.
  const printed = cues
    .flatMap((c) => c.lines)
    .flatMap((l) => l.split(/\s+/));
  assert.deepEqual(printed, wordsText);
});

test("mismatched word timings fall back to proportional timing", () => {
  const text =
    "we restructured the whole sentence so nothing matches the original word list at all anymore here";
  const words: WordTiming[] = ["completely", "different", "words"].map((word, i) => ({
    word,
    start_ms: 1_000 + i * 100,
    end_ms: 1_000 + i * 100 + 50,
    confidence: 0.9,
  }));
  const transcript = tr([seg(text, 1_000, 11_000, null, words)]);
  const cues = splitCuesForReadability(transcript);
  assert.ok(cues.length >= 2);
  assert.equal(cues[0].start_ms, 1_000);
  assert.equal(cues[cues.length - 1].end_ms, 11_000);
  for (let i = 1; i < cues.length; i += 1) {
    assert.ok(cues[i].start_ms > cues[i - 1].start_ms);
    assert.ok(cues[i].end_ms > cues[i].start_ms);
  }
});

test("word timings that overshoot the segment end never push split cues past it", () => {
  // A cue trimmed in the editor (or ASR word ends past the segment) makes the
  // word-timing tiling infeasible: the part after the overshooting word has no
  // room left inside the cue. The split must fall back to proportional timing
  // that stays inside the segment instead of emitting 1 ms slivers marching
  // past the segment end and overlapping the next cue (parity with Rust
  // `overshooting_word_timings_never_push_split_cues_past_the_segment`).
  const wordsText = [
    "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota",
    "kappa", "lambda", "mu", "nu", "xi", "omicron", "pi", "rho", "sigma",
  ];
  const words: WordTiming[] = wordsText.map((word, i) => ({
    word,
    start_ms: 1_000 + i * 200,
    end_ms: 1_000 + i * 200 + 150,
    confidence: 0.9,
  }));
  // "omicron" ends the first wrapped part; let its timing overshoot by 500 ms.
  words[14].end_ms = 5_500;
  const transcript = tr([seg(wordsText.join(" "), 1_000, 5_000, null, words)]);
  const cues = splitCuesForReadability(transcript);
  assert.ok(cues.length >= 2);
  for (const cue of cues) {
    assert.ok(cue.start_ms >= 1_000, `cue starts before the segment: ${cue.start_ms}`);
    assert.ok(cue.end_ms <= 5_000, `cue escapes the segment: ${cue.start_ms}-${cue.end_ms}`);
    assert.ok(cue.end_ms > cue.start_ms);
  }
  assert.equal(cues[0].start_ms, 1_000);
  assert.equal(cues[cues.length - 1].end_ms, 5_000);
  for (let i = 1; i < cues.length; i += 1) {
    assert.ok(cues[i].start_ms >= cues[i - 1].end_ms, "parts never overlap");
  }
});

test("proportionalBoundaries stay inside the cue for skewed weights", () => {
  // One part carrying most of the character weight used to let the
  // strict-increase chain march the final boundary past the duration, so the
  // last split cue overran the source segment (parity with Rust
  // `proportional_boundaries_stay_inside_the_cue_for_skewed_weights`).
  const cases: Array<[number[], number]> = [
    [[90, 5, 5], 10],
    [[90, 1, 1, 1, 1], 5],
    [[5, 0, 0], 10],
  ];
  for (const [weights, duration] of cases) {
    const bounds = proportionalBoundaries(weights, duration);
    assert.equal(bounds[0], 0);
    assert.equal(bounds[bounds.length - 1], duration);
    for (let i = 1; i < bounds.length; i += 1) {
      assert.ok(bounds[i] > bounds[i - 1], `bounds must strictly increase: ${bounds}`);
      assert.ok(bounds[i] <= duration, `bound past the cue: ${bounds}`);
    }
  }
});

test("a cue too short to give every part a millisecond stays whole", () => {
  const text = "one two three four five six seven eight nine ten eleven twelve thirteen";
  const transcript = tr([seg(text, 5_000, 5_002)]);
  const cues = splitCuesForReadability(transcript);
  assert.equal(cues.length, 1);
  assert.equal(cues[0].start_ms, 5_000);
  assert.equal(cues[0].end_ms, 5_002);
  assert.equal(cues[0].lines.join(" "), text);
});

test("split parts keep speaker attribution in VTT and ASS", () => {
  const text =
    "this is a long spoken sentence that will definitely need to split into more than two caption lines when exported";
  const transcript = tr([seg(text, 0, 12_000, "Host")]);
  const vtt = renderExportLocal(transcript, media, "vtt");
  const spans = vtt.split("<v Host>").length - 1;
  assert.ok(spans >= 2, `every split part carries the voice span, got ${spans}`);
  const ass = renderExportLocal(transcript, media, "ass");
  const dialogues = ass.split(",Default,Host,0,0,0,,").length - 1;
  assert.ok(dialogues >= 2, `every split part keeps the speaker name, got ${dialogues}`);
});

test("the readability pass honors a custom per-line character cap", () => {
  const text = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";
  const wide = splitCuesForReadability(tr([seg(text, 0, 8_000)]), 200);
  const narrow = splitCuesForReadability(tr([seg(text, 0, 8_000)]), 20);
  assert.equal(wide.length, 1);
  assert.ok(narrow.length >= 2);
  for (const cue of narrow) {
    assert.ok(cue.lines.length <= RECOMMENDED_MAX_CUE_LINES);
    for (const line of cue.lines) {
      assert.ok(cp(line) <= 20, `line too long: ${line}`);
    }
  }
});
// ---------------------------------------------------------------------------
// Unicode whitespace parity with the Rust exporter: `split_whitespace` and
// `str::trim` use the Unicode White_Space property, while JS `\s`/`trim`
// differ in both directions (they miss U+0085 NEL and treat U+FEFF as
// whitespace). Golden values below were captured from the Rust
// `split_cues_for_readability` itself.
// ---------------------------------------------------------------------------

test("NEL (U+0085) splits a word like Rust split_whitespace", () => {
  // "NEL\u0085only-line" is two Rust tokens; JS /\s+/ would keep it as one.
  const cues = splitCuesForReadability(tr([seg("NEL\u0085only-line hello world", 0, 4000)]), 8, 2);
  assert.deepEqual(cues, [
    { start_ms: 0, end_ms: 2181, lines: ["NEL", "only-line"], sourceIdx: 0 },
    { start_ms: 2181, end_ms: 4000, lines: ["hello", "world"], sourceIdx: 0 },
  ]);
});

test("U+FEFF stays inside a Rust token instead of splitting like JS \\s", () => {
  const cues = splitCuesForReadability(tr([seg("\ufeffabc def", 0, 1400)]), 5, 1);
  assert.deepEqual(cues, [
    { start_ms: 0, end_ms: 800, lines: ["\ufeffabc"], sourceIdx: 0 },
    { start_ms: 800, end_ms: 1400, lines: ["def"], sourceIdx: 0 },
  ]);
});

test("a NEL-only line trims to empty like Rust str::trim and is dropped", () => {
  const cues = splitCuesForReadability(tr([seg("hello\n\u0085\nworld", 0, 3000)]));
  assert.deepEqual(cues, [{ start_ms: 0, end_ms: 3000, lines: ["hello", "world"], sourceIdx: 0 }]);
});

test("word timings still map one-to-one across NEL-split tokens", () => {
  const cues = splitCuesForReadability(
    tr([
      seg("abc\u0085def ghi", 0, 2000, null, [
        { word: "abc", start_ms: 0, end_ms: 500, confidence: 0.9 },
        { word: "def", start_ms: 500, end_ms: 1000, confidence: 0.9 },
        { word: "ghi", start_ms: 1000, end_ms: 2000, confidence: 0.9 },
      ]),
    ]),
    4,
    1
  );
  assert.deepEqual(cues, [
    { start_ms: 0, end_ms: 500, lines: ["abc"], sourceIdx: 0 },
    { start_ms: 500, end_ms: 1000, lines: ["def"], sourceIdx: 0 },
    { start_ms: 1000, end_ms: 2000, lines: ["ghi"], sourceIdx: 0 },
  ]);
});
