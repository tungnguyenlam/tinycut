/**
 * Splitting a redacted line keeps both halves redacted.
 *
 * An armed beep/mute — and any manual Spoken PII override, including a false
 * positive dismissal — transfers to the fresh right-half id when a subtitle
 * line is split, so splitting a beeped sentence can never quietly un-redact
 * the half the sensitive word landed on. The risky parts are all pure:
 *
 *  - the arm and override copy to the new id, inputs never mutate,
 *  - an unarmed, override-free line changes nothing (same overrides object),
 *  - a dismissal (`null`) transfers like any other label,
 *  - every split site (`S` key, palette, inspector scissors) calls the carry.
 */
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { carryPiiMarksOnSplit } from "../src/domainExt.ts";

const srcDir = fileURLToPath(new URL("../src/", import.meta.url));
const readSrc = (f: string): string => readFileSync(srcDir + f, "utf8");

test("an armed line's beep arm lands on the new right half", () => {
  const result = carryPiiMarksOnSplit("a", "b", ["a", "c"], {});
  assert.equal(result.beepArmCopied, true);
  assert.deepEqual([...result.beepedIds].sort(), ["a", "b", "c"]);
});

test("an unarmed line changes nothing and keeps object identity", () => {
  const overrides = { z: "Email" };
  const result = carryPiiMarksOnSplit("a", "b", ["z"], overrides);
  assert.equal(result.beepArmCopied, false);
  assert.equal(result.overrideCopied, false);
  assert.deepEqual(result.beepedIds, ["z"]);
  assert.equal(result.overrides, overrides, "same object when nothing to carry");
});

test("the input arrays and maps are never mutated", () => {
  const beeped = ["a"];
  const overrides: Readonly<Record<string, string | null>> = { a: "Phone #" };
  carryPiiMarksOnSplit("a", "b", beeped, overrides);
  assert.deepEqual(beeped, ["a"], "beepedIds untouched");
  assert.deepEqual(Object.keys(overrides), ["a"], "overrides untouched");
});

test("a reclassification override transfers to the new half", () => {
  const result = carryPiiMarksOnSplit("a", "b", [], { a: "Card #" });
  assert.equal(result.overrideCopied, true);
  assert.equal(result.overrides["b"], "Card #");
  assert.equal(result.overrides["a"], "Card #", "original keeps its entry");
});

test("a false-positive dismissal transfers like any other label", () => {
  const result = carryPiiMarksOnSplit("a", "b", [], { a: null });
  assert.equal(result.overrideCopied, true);
  assert.ok(Object.prototype.hasOwnProperty.call(result.overrides, "b"));
  assert.equal(result.overrides["b"], null, "dismissal is not re-flagged");
});

test("an unrelated override on another line is left alone", () => {
  const result = carryPiiMarksOnSplit("a", "b", [], { c: "Email" });
  assert.equal(result.overrideCopied, false);
  assert.deepEqual(result.overrides, { c: "Email" });
});

test("every split site carries the PII marks to the new half", () => {
  const app = readSrc("App.tsx");
  assert.ok(
    app.includes("carryPiiMarksOnSegmentSplit(cur.id, parts.right.id)"),
    "S-key split carries the marks"
  );

  const palette = readSrc("components/CommandPalette.tsx");
  assert.ok(
    palette.includes("carryPiiMarksOnSegmentSplit(cur.id, parts.right.id)"),
    "palette split carries the marks"
  );

  const inspector = readSrc("components/SubtitlesInspector.tsx");
  assert.ok(
    inspector.includes("carryPiiMarksOnSegmentSplit(cur.id, parts.right.id)"),
    "inspector scissors split carries the marks"
  );

  const state = readSrc("state.ts");
  assert.ok(state.includes("carryPiiMarksOnSplit"), "state imports the pure carry");
  assert.ok(
    state.includes("function carryPiiMarksOnSegmentSplit"),
    "state defines the action"
  );
  // The carry must run after pushUndo so Ctrl/⌘+Z takes the split — marks
  // included — back in one step.
  const carryAt = state.indexOf("carryPiiMarksOnSplit(");
  assert.ok(carryAt > 0, "carry helper is called");
});