import assert from "node:assert/strict";
import test from "node:test";
import {
  GLOSSARY_IMPORT_MAX_TERMS,
  buildGlossaryExport,
  formatGlossaryImportToast,
  mergeGlossaryImport,
  planGlossaryImport,
} from "../src/domainExt.ts";
import type { GlossaryEntry } from "../src/bindings.ts";

function entry(
  spoken_variant: string,
  preferred_term: string,
  hit_count = 1
): GlossaryEntry {
  return { spoken_variant, preferred_term, hit_count };
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

test("buildGlossaryExport writes the canonical versioned JSON document", () => {
  const json = buildGlossaryExport([
    entry("clawed code", "Claude Code"),
    entry("curser", "Cursor"),
  ]);
  const parsed = JSON.parse(json);
  assert.equal(parsed.format, "tinycut-glossary");
  assert.equal(parsed.version, 1);
  assert.deepEqual(parsed.terms, [
    { spoken_variant: "clawed code", preferred_term: "Claude Code" },
    { spoken_variant: "curser", preferred_term: "Cursor" },
  ]);
  assert.ok(json.endsWith("\n"));
});

test("buildGlossaryExport trims, drops blank rows, and de-duplicates case-insensitively", () => {
  const json = buildGlossaryExport([
    entry("  cursor ", "  Cursor  "),
    entry("CURSOR", "Cursor (case variant)"),
    entry("   ", "no spoken side"),
    entry("um ok", "   "),
  ]);
  const parsed = JSON.parse(json);
  // Same spoken variant in different case: the later row wins, keeping its slot.
  assert.deepEqual(parsed.terms, [
    { spoken_variant: "CURSOR", preferred_term: "Cursor (case variant)" },
  ]);
});

test("buildGlossaryExport of an empty glossary still round-trips as a valid file", () => {
  const parsed = JSON.parse(buildGlossaryExport([]));
  assert.deepEqual(parsed.terms, []);
});

// ---------------------------------------------------------------------------
// Import planning
// ---------------------------------------------------------------------------

const EXISTING = [entry("cursor", "Cursor", 5), entry("claude code", "Claude Code", 2)];

test("planGlossaryImport separates new terms from re-pointed ones", () => {
  const raw = JSON.stringify({
    format: "tinycut-glossary",
    version: 1,
    terms: [
      { spoken_variant: "cursor", preferred_term: " Cursor IDE " },
      { spoken_variant: "tinny cut", preferred_term: "TinyCut" },
    ],
  });
  const plan = planGlossaryImport(raw, EXISTING);
  assert.equal(plan.ok, true);
  assert.equal(plan.error, null);
  assert.deepEqual(plan.accepted, [
    { spoken_variant: "cursor", preferred_term: "Cursor IDE" },
    { spoken_variant: "tinny cut", preferred_term: "TinyCut" },
  ]);
  assert.deepEqual(plan.updated, [
    { spoken_variant: "cursor", preferred_term: "Cursor IDE" },
  ]);
  assert.deepEqual(plan.added, [
    { spoken_variant: "tinny cut", preferred_term: "TinyCut" },
  ]);
  assert.equal(plan.skipped, 0);
});

test("planGlossaryImport accepts a bare array of terms", () => {
  const plan = planGlossaryImport(
    JSON.stringify([{ spoken_variant: "opps", preferred_term: "Oops" }]),
    []
  );
  assert.equal(plan.ok, true);
  assert.equal(plan.added.length, 1);
});

test("planGlossaryImport counts malformed rows as skipped instead of failing the file", () => {
  const raw = JSON.stringify({
    terms: [
      { spoken_variant: "a", preferred_term: "A" },
      { spoken_variant: "  ", preferred_term: "blank" },
      { spoken_variant: 7, preferred_term: "non-string" },
      "not-an-object",
      { spoken_variant: "no-preferred" },
    ],
  });
  const plan = planGlossaryImport(raw, []);
  assert.equal(plan.ok, true);
  assert.equal(plan.accepted.length, 1);
  assert.equal(plan.skipped, 4);
});

test("a later term with the same spoken variant wins within one file", () => {
  const raw = JSON.stringify({
    terms: [
      { spoken_variant: "cursor", preferred_term: "First" },
      { spoken_variant: "CURSOR", preferred_term: "Second" },
    ],
  });
  const plan = planGlossaryImport(raw, []);
  assert.deepEqual(plan.accepted, [
    { spoken_variant: "CURSOR", preferred_term: "Second" },
  ]);
});

test("planGlossaryImport rejects empty, unparseable, and wrong-shaped files with a reason", () => {
  assert.equal(planGlossaryImport("", []).error, "The glossary file is empty.");
  assert.equal(
    planGlossaryImport("<html>502</html>", []).error,
    "The glossary file is not valid JSON."
  );
  assert.equal(
    planGlossaryImport(JSON.stringify(42), []).error,
    "The glossary file does not contain a terms list."
  );
  assert.equal(
    planGlossaryImport(JSON.stringify({ terms: "nope" }), []).error,
    'The glossary file\'s "terms" field is not a list.'
  );
  assert.equal(
    planGlossaryImport(JSON.stringify({ terms: [] }), []).error,
    "The glossary file does not contain any terms."
  );
  const allBlank = planGlossaryImport(
    JSON.stringify({ terms: [{ spoken_variant: "x", preferred_term: " " }] }),
    []
  );
  assert.equal(allBlank.ok, false);
  assert.match(allBlank.error ?? "", /no usable terms/);
});

test("planGlossaryImport caps runaway files at the import limit", () => {
  const terms = Array.from({ length: GLOSSARY_IMPORT_MAX_TERMS + 250 }, (_, i) => ({
    spoken_variant: `term-${i}`,
    preferred_term: `Term ${i}`,
  }));
  const plan = planGlossaryImport(JSON.stringify({ terms }), []);
  assert.equal(plan.ok, true);
  assert.equal(plan.accepted.length, GLOSSARY_IMPORT_MAX_TERMS);
  assert.equal(plan.truncated, true);
  assert.match(formatGlossaryImportToast(plan), /Capped at 1000 terms/);
});

// ---------------------------------------------------------------------------
// Merge + toast
// ---------------------------------------------------------------------------

test("mergeGlossaryImport re-points existing rows keeping hit counts and appends new ones", () => {
  const plan = planGlossaryImport(
    JSON.stringify({
      terms: [
        { spoken_variant: "CURSOR", preferred_term: "Cursor IDE" },
        { spoken_variant: "tinny cut", preferred_term: "TinyCut" },
      ],
    }),
    EXISTING
  );
  const merged = mergeGlossaryImport(EXISTING, plan);
  assert.equal(merged.length, 3);
  const cursor = merged.find((e) => e.spoken_variant.toLowerCase() === "cursor");
  assert.equal(cursor?.preferred_term, "Cursor IDE");
  assert.equal(cursor?.hit_count, 5);
  const added = merged.find((e) => e.spoken_variant === "tinny cut");
  assert.equal(added?.hit_count, 1);
});

test("formatGlossaryImportToast summarizes added, updated, and skipped counts", () => {
  const plan = planGlossaryImport(
    JSON.stringify({
      terms: [
        { spoken_variant: "cursor", preferred_term: "Cursor IDE" },
        { spoken_variant: "new one", preferred_term: "New One" },
        { spoken_variant: "", preferred_term: "blank" },
      ],
    }),
    EXISTING
  );
  assert.equal(
    formatGlossaryImportToast(plan),
    "Imported 1 new and 1 updated glossary terms. 1 malformed row skipped."
  );
  assert.equal(formatGlossaryImportToast(planGlossaryImport("", [])), "");
});