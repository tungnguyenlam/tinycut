import assert from "node:assert/strict";
import test from "node:test";
import {
  formatGlossaryAppliedToast,
  glossaryHitsAcrossTranscript,
  glossaryHitsInText,
} from "../src/domainExt.ts";
import type { GlossaryEntry, Transcript } from "../src/bindings.ts";

function entry(spoken_variant: string, preferred_term: string): GlossaryEntry {
  return { spoken_variant, preferred_term, hit_count: 0 };
}

function transcript(texts: string[]): Transcript {
  return {
    locale: "en-US",
    asr_model_version: "whisper-test",
    llm_model_version: null,
    segments: texts.map((text, i) => ({
      id: `seg-${i}`,
      start_ms: i * 2000,
      end_ms: (i + 1) * 2000,
      raw_asr: text,
      llm_draft: null,
      text,
      speaker: null,
      words: [],
    })),
  };
}

// ---------------------------------------------------------------------------
// glossaryHitsInText — demo-path mirror of the Rust apply report
// ---------------------------------------------------------------------------

test("glossaryHitsInText counts repeated and case-insensitive matches", () => {
  const hits = glossaryHitsInText("curser and CURSER again", [
    entry("curser", "Cursor"),
  ]);
  assert.equal(hits.length, 1);
  assert.equal(hits[0].spoken_variant, "curser");
  assert.equal(hits[0].preferred_term, "Cursor");
  assert.equal(hits[0].hits, 2);
});

test("glossaryHitsInText maps matches back over a length-changing case fold (Turkish İ)", () => {
  // `İ` (U+0130) lowercases to two UTF-16 units, so a plain
  // `text.toLowerCase()` scan drifts every later `indexOf` offset by one and
  // judges word boundaries on the wrong characters: the old code read the
  // unit before `bul` as the `b` of `bul` itself (a word char) and dropped
  // the hit, while the mapped scan sees the real space before it.
  const hits = glossaryHitsInText("İstanbul bul!", [entry("bul", "bullet")]);
  assert.equal(hits.length, 1);
  assert.equal(hits[0].spoken_variant, "bul");
  assert.equal(hits[0].preferred_term, "bullet");
  assert.equal(hits[0].hits, 1);

  // A genuinely glued occurrence (no space) is still rejected after the fold.
  assert.deepEqual(
    glossaryHitsInText("İstanbulbul!", [entry("bul", "bullet")]),
    []
  );
});

test("glossaryHitsInText returns nothing when no term matches", () => {
  assert.deepEqual(glossaryHitsInText("nothing here", [entry("curser", "Cursor")]), []);
  assert.deepEqual(glossaryHitsInText("   ", [entry("curser", "Cursor")]), []);
  assert.deepEqual(glossaryHitsInText("curser", []), []);
  assert.deepEqual(glossaryHitsInText("curser", [entry("  ", "Cursor")]), []);
});

test("glossaryHitsInText keeps the longest variant and masks its span", () => {
  const glossary = [entry("mác búc", "MacBook"), entry("mác búc e", "MacBook Air")];
  const hits = glossaryHitsInText("trên mác búc e với mác búc", glossary);
  assert.equal(hits.length, 2);
  // Most hits / deterministic order: both have 1 hit, so variant order decides.
  assert.equal(hits[0].preferred_term, "MacBook");
  assert.equal(hits[1].preferred_term, "MacBook Air");

  // The bare term alone still matches its own (shorter) entry.
  const bare = glossaryHitsInText("một cái mác búc", glossary);
  assert.equal(bare.length, 1);
  assert.equal(bare[0].preferred_term, "MacBook");
});

test("glossaryHitsInText respects word boundaries", () => {
  const hits = glossaryHitsInText("supersize and supercalifragilistic", [
    entry("super", "Super"),
  ]);
  assert.deepEqual(hits, []);
  const word = glossaryHitsInText("use super now", [entry("super", "Super")]);
  assert.equal(word.length, 1);
  assert.equal(word[0].hits, 1);
});

// ---------------------------------------------------------------------------
// glossaryHitsAcrossTranscript — whole-document aggregation
// ---------------------------------------------------------------------------

test("glossaryHitsAcrossTranscript aggregates rows and orders by hits", () => {
  const glossary = [entry("curser", "Cursor"), entry("clawed code", "Claude Code")];
  const t = transcript([
    "I open the curser first",
    "then I ask clawed code",
    "and the curser answers",
    "   ",
  ]);
  const hits = glossaryHitsAcrossTranscript(t, glossary);
  assert.equal(hits.length, 2);
  assert.equal(hits[0].preferred_term, "Cursor");
  assert.equal(hits[0].hits, 2);
  assert.equal(hits[1].preferred_term, "Claude Code");
  assert.equal(hits[1].hits, 1);
});

// ---------------------------------------------------------------------------
// formatGlossaryAppliedToast — the user-visible report
// ---------------------------------------------------------------------------

test("formatGlossaryAppliedToast names applied terms and counts", () => {
  const toast = formatGlossaryAppliedToast("Fix complete", [
    { spoken_variant: "curser", preferred_term: "Cursor", hits: 2 },
    { spoken_variant: "clawed code", preferred_term: "Claude Code", hits: 1 },
  ]);
  assert.equal(
    toast,
    "Fix complete — Personal Glossary applied 2 terms (3 hits): curser → Cursor, clawed code → Claude Code"
  );
});

test("formatGlossaryAppliedToast says so when nothing matched", () => {
  assert.equal(
    formatGlossaryAppliedToast("Fix complete", []),
    "Fix complete — no Personal Glossary terms matched"
  );
});

test("formatGlossaryAppliedToast uses the singular and caps named terms", () => {
  const single = formatGlossaryAppliedToast("Fix", [
    { spoken_variant: "curser", preferred_term: "Cursor", hits: 1 },
  ]);
  assert.equal(single, "Fix — Personal Glossary applied 1 term (1 hit): curser → Cursor");

  const many = formatGlossaryAppliedToast("Fix", [
    { spoken_variant: "a", preferred_term: "A", hits: 1 },
    { spoken_variant: "b", preferred_term: "B", hits: 1 },
    { spoken_variant: "c", preferred_term: "C", hits: 1 },
    { spoken_variant: "d", preferred_term: "D", hits: 1 },
  ]);
  assert.ok(many.includes("applied 4 terms (4 hits)"));
  assert.ok(many.endsWith("a → A, b → B, c → C, …"));
});