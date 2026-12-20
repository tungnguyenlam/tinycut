/**
 * Find & replace over subtitle lines.
 *
 * The subtitle search box already finds every case-insensitive occurrence of
 * a query; this run adds the replace half: "Replace" swaps the focused match,
 * "Replace all" sweeps every visible line in one named undo step. The risky
 * parts are all pure-string, so they are tested here directly:
 *
 *  - the replace-all count must equal the `<mark>` highlights (same matching
 *    rules as `findSearchMatches`),
 *  - a replacement that re-contains the query must never be re-replaced,
 *  - the raw ASR record and word timestamps stay untouched (they are the
 *    machine history, like the glossary re-apply path),
 *  - an empty query or a no-match pass returns `null` so the caller never
 *    pushes an empty undo step.
 */
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
  countSearchMatches,
  findSearchMatches,
  formatReplaceAllToast,
  planSubtitleSearchReplacement,
  replaceSearchTermInText,
  subtitleReplaceUndoLabel,
  type SearchMatchRange,
} from "../src/domainExt.ts";
import type { Transcript, TranscriptSegment } from "../src/bindings.ts";

const srcDir = fileURLToPath(new URL("../src/", import.meta.url));
const readSrc = (f: string): string => readFileSync(srcDir + f, "utf8");

function seg(id: string, text: string, llmDraft: string | null = null): TranscriptSegment {
  return {
    id,
    start_ms: 0,
    end_ms: 1_000,
    raw_asr: `raw ${id} ${text}`,
    llm_draft: llmDraft,
    text,
    speaker: null,
    words: [{ word: text, start_ms: 0, end_ms: 1_000, confidence: 0.9 }],
  };
}

function transcript(...segments: TranscriptSegment[]): Transcript {
  return {
    locale: "en-US",
    asr_model_version: "whisper-test",
    llm_model_version: "qwen-test",
    segments,
  };
}

test("countSearchMatches mirrors findSearchMatches highlighting", () => {
  assert.equal(countSearchMatches("Clawed code and clawed code", "code"), 2);
  assert.equal(countSearchMatches("Clawed Code", "clawed"), 1);
  assert.equal(countSearchMatches("nothing here", "code"), 0);
  // Whitespace-only queries never match, exactly like the highlighter.
  assert.equal(countSearchMatches("some text", "   "), 0);
  // Overlapping candidates count once, like the non-overlapping scan.
  assert.equal(countSearchMatches("aaaa", "aa"), 2);
  assert.equal(countSearchMatches("aaa", "aa"), 1);
});

test("replaceSearchTermInText is case-insensitive and never re-replaces", () => {
  const one = replaceSearchTermInText("Hello World", "hello", "Hi");
  assert.equal(one.text, "Hi World");
  assert.equal(one.count, 1);

  // The replacement contains the query: a naive re-scan would loop or
  // double-apply, the scan must advance past the swapped span.
  const loop = replaceSearchTermInText("a", "a", "ab");
  assert.equal(loop.text, "ab");
  assert.equal(loop.count, 1);

  const none = replaceSearchTermInText("Hello", "bye", "x");
  assert.equal(none.text, "Hello");
  assert.equal(none.count, 0);

  // Empty replacement deletes every occurrence.
  const del = replaceSearchTermInText("uh, um… er!", "uh", "");
  assert.equal(del.text, ", um… er!");
  assert.equal(del.count, 1);
});

test("search offsets survive a length-changing case fold (Turkish İ)", () => {
  // `İ` (U+0130) is one UTF-16 unit that lowercases to TWO (`i` + combining
  // dot U+0307), so a plain `text.toLowerCase()` haystack drifts every offset
  // after it. The search must map matches back onto the original string.
  const text = "İstanbul theater";
  const ranges = findSearchMatches(text, "the");
  assert.deepEqual(ranges, [{ start: 9, end: 12 }]);
  assert.equal(text.slice(ranges[0].start, ranges[0].end), "the");

  // The old drifted offsets highlighted/replaced `hea` (hay index 10) and
  // shredded the word into "İstanbul tTHEter"; the replacement must land on
  // the real `the`.
  const swapped = replaceSearchTermInText(text, "the", "THE");
  assert.equal(swapped.text, "İstanbul THEater");
  assert.equal(swapped.count, 1);

  // A match on the fold of İ (`i` + combining dot) covers the İ itself —
  // highlighting and replacing the whole character, never its neighbours.
  const dotted = findSearchMatches(text, "i\u0307");
  assert.deepEqual(dotted, [{ start: 0, end: 1 }]);
  const dottedSwap = replaceSearchTermInText(text, "i\u0307", "I");
  assert.equal(dottedSwap.text, "Istanbul theater");
  assert.equal(dottedSwap.count, 1);

  // The highlight count and the replace-all count stay equal on folded text.
  assert.equal(countSearchMatches(text, "the"), 1);

  // Multi-fold drift: several length-changing characters before a match must
  // not shift the replacement off target.
  const multi = "İzmir İstanbul and the coast";
  const multiSwap = replaceSearchTermInText(multi, "and", "&");
  assert.equal(multiSwap.text, "İzmir İstanbul & the coast");
  assert.equal(multiSwap.count, 1);
});

test("planSubtitleSearchReplacement swaps text and llm_draft, keeps raw ASR", () => {
  const tr = transcript(
    seg("s1", "clawed code is great", "Clawed Code is great"),
    seg("s2", "no match here")
  );
  const plan = planSubtitleSearchReplacement(tr, null, "clawed code", "Claude Code");
  assert.ok(plan);
  // The user-facing count covers the visible line text; the draft is kept in
  // lockstep but is a hidden preview layer, not an extra "occurrence".
  assert.equal(plan.replacements, 1);
  assert.equal(plan.linesChanged, 1);
  assert.equal(plan.transcript.segments[0]?.text, "Claude Code is great");
  assert.equal(plan.transcript.segments[0]?.llm_draft, "Claude Code is great");
  // The raw ASR record and word timings are machine history: untouched.
  assert.equal(plan.transcript.segments[0]?.raw_asr, "raw s1 clawed code is great");
  assert.deepEqual(
    plan.transcript.segments[0]?.words,
    tr.segments[0]?.words
  );
  // Untouched lines keep object identity (no churn for the rest of the list).
  assert.equal(plan.transcript.segments[1], tr.segments[1]);
});

test("planSubtitleSearchReplacement scopes to the given segment ids", () => {
  const tr = transcript(
    seg("s1", "the the one"),
    seg("s2", "the two")
  );
  const plan = planSubtitleSearchReplacement(tr, ["s1"], "the", "a");
  assert.ok(plan);
  // Scoped to s1 only: "the the" (2) replaced, s2's "The" left alone.
  assert.equal(plan.replacements, 2);
  assert.equal(plan.linesChanged, 1);
  assert.equal(plan.transcript.segments[0]?.text, "a a one");
  assert.equal(plan.transcript.segments[1]?.text, "the two");
});

test("planSubtitleSearchReplacement returns null on empty query or no match", () => {
  const tr = transcript(seg("s1", "hello world"));
  assert.equal(planSubtitleSearchReplacement(tr, null, "", "x"), null);
  assert.equal(planSubtitleSearchReplacement(tr, null, "   ", "x"), null);
  assert.equal(planSubtitleSearchReplacement(tr, null, "goodbye", "x"), null);
  assert.equal(planSubtitleSearchReplacement(tr, ["nope"], "hello", "x"), null);
});

test("planSubtitleSearchReplacement deletes with an empty replacement", () => {
  const tr = transcript(seg("s1", "uh so uh today"));
  const plan = planSubtitleSearchReplacement(tr, null, "uh", "");
  assert.ok(plan);
  assert.equal(plan.replacements, 2);
  // Deletion removes exactly the term; surrounding spaces stay (filler-word
  // cleanup is a separate one-click pass that also tidies the punctuation).
  assert.equal(plan.transcript.segments[0]?.text, " so  today");
});

test("subtitleReplaceUndoLabel names the step for the history panel", () => {
  assert.equal(
    subtitleReplaceUndoLabel("clawed code", "Claude Code"),
    'Replace "clawed code" with "Claude Code"'
  );
  // A deletion reads as (delete), never a blank target.
  assert.equal(subtitleReplaceUndoLabel("uh", ""), 'Replace "uh" with (delete)');
  // Surrounding whitespace in the query is trimmed for the label.
  assert.equal(subtitleReplaceUndoLabel("  uh  ", "um"), 'Replace "uh" with "um"');
});

test("formatReplaceAllToast reports occurrences, lines, and the way back", () => {
  assert.equal(
    formatReplaceAllToast("uh", { replacements: 3, linesChanged: 2 }),
    'Replaced 3 occurrences of "uh" across 2 lines — Ctrl/⌘+Z to undo'
  );
  assert.equal(
    formatReplaceAllToast("uh", { replacements: 1, linesChanged: 1 }),
    'Replaced 1 occurrence of "uh" across 1 line — Ctrl/⌘+Z to undo'
  );
});

test("the replace row is wired to the shortcut, palette, and help sheet", () => {
  const app = readSrc("App.tsx");
  const state = readSrc("state.ts");
  const inspector = readSrc("components/SubtitlesInspector.tsx");
  const palette = readSrc("components/CommandPalette.tsx");
  const overlays = readSrc("components/Overlays.tsx");
  const css = readFileSync(srcDir + "styles/studio.css", "utf8");

  // ⌘⌥F (or Ctrl+Alt+F) opens the replace row; Option+F types "ƒ" on macOS,
  // so the modifier is detected by physical key, not the produced character.
  assert.match(app, /evt\.altKey && evt\.code === "KeyF"/);
  assert.match(app, /state\.openSubtitleReplace\(\)/);
  // The store owns the row state and both replace actions (undo + toast
  // live there, like every other one-click edit).
  assert.match(state, /function openSubtitleReplace\(\)/);
  assert.match(state, /function replaceAllSubtitleSearch\(/);
  assert.match(state, /function replaceFirstSubtitleSearch\(/);
  // Both actions snapshot a named undo step before touching the transcript.
  assert.match(
    state,
    /pushUndo\(subtitleReplaceUndoLabel\(q, replacement\)\)/
  );
  // The inspector renders the row with a focusable replacement input and
  // per-match / replace-all buttons.
  assert.match(inspector, /id="subtitle-replace-input"/);
  assert.match(inspector, /aria-label="Replace this match \(Enter\)"/);
  assert.match(inspector, /aria-label="Replace all visible matches \(Shift\+Enter\)"/);
  // Enter / Shift+Enter in the replace field mirror the button titles.
  assert.match(inspector, /if \(e\.shiftKey\) onReplaceAll\(\);\s*\n\s*else onReplaceOne\(\);/);
  // The palette and the help sheet both point at the same gesture.
  assert.match(palette, /id: "replace-in-subtitles"/);
  assert.match(overlays, /Find & Replace in Subtitles", "⌘⌥F"/);
  // The row is styled, not a bare input row.
  assert.match(css, /\.tc-replace-row \{/);
});

test("replace-all count equals the highlight count across visible lines", () => {
  // The UI promise: what the replace row counts is exactly what the search
  // box highlights, so a full sweep can never surprise with extra edits.
  const tr = transcript(
    seg("s1", "Code the code"),
    seg("s2", "codex"),
    seg("s3", "CODE")
  );
  let highlighted = 0;
  for (const s of tr.segments) {
    highlighted += (findSearchMatches(s.text, "code") as SearchMatchRange[]).length;
  }
  const plan = planSubtitleSearchReplacement(tr, null, "code", "law code");
  assert.ok(plan);
  assert.equal(plan.replacements, highlighted);
  // s2's "codex" keeps its x: whole-substring matches only, no word splitting.
  assert.equal(plan.transcript.segments[1]?.text, "law codex");
});