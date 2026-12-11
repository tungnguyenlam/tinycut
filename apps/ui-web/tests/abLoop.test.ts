import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  AB_LOOP_MIN_SPAN_MS,
  clearABLoopPoints,
  describeABLoopRegion,
  formatABLoopSpan,
  resolveABLoopRegion,
  setABLoopPoint,
  wrapPlayheadInABLoop,
} from "../src/domainExt.ts";

const appSrc = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
const stageSrc = readFileSync(
  new URL("../src/components/Stage.tsx", import.meta.url),
  "utf8"
);
const stateSrc = readFileSync(new URL("../src/state.ts", import.meta.url), "utf8");
const paletteSrc = readFileSync(
  new URL("../src/components/CommandPalette.tsx", import.meta.url),
  "utf8"
);

// ---------------------------------------------------------------------------
// Point placement
// ---------------------------------------------------------------------------

test("setABLoopPoint places A then B without swapping a valid pair", () => {
  const one = setABLoopPoint({ aMs: null, bMs: null }, 4_200, "a");
  assert.deepEqual(one, { aMs: 4_200, bMs: null });
  const two = setABLoopPoint(one, 9_800, "b");
  assert.deepEqual(two, { aMs: 4_200, bMs: 9_800 });
});

test("setABLoopPoint swaps a crossed placement so A stays earlier", () => {
  // Setting B *before* A must not destroy the range: the pair swaps instead.
  const crossed = setABLoopPoint({ aMs: 9_000, bMs: null }, 2_000, "b");
  assert.deepEqual(crossed, { aMs: 2_000, bMs: 9_000 });
  // Re-setting A across B swaps the other way round.
  const crossedBack = setABLoopPoint(crossed, 15_000, "a");
  assert.deepEqual(crossedBack, { aMs: 9_000, bMs: 15_000 });
});

test("setABLoopPoint clamps negatives and rounds, ignores non-finite playheads", () => {
  const clamped = setABLoopPoint({ aMs: null, bMs: null }, -500, "a");
  assert.equal(clamped.aMs, 0);
  const rounded = setABLoopPoint({ aMs: null, bMs: null }, 1_000.6, "a");
  assert.equal(rounded.aMs, 1_001);
  // A not-yet-measured project must not poison the region with NaN.
  const ignored = setABLoopPoint({ aMs: 100, bMs: null }, Number.NaN, "b");
  assert.deepEqual(ignored, { aMs: 100, bMs: null });
});

test("clearABLoopPoints drops both points", () => {
  assert.deepEqual(clearABLoopPoints(), { aMs: null, bMs: null });
});

// ---------------------------------------------------------------------------
// Region resolution
// ---------------------------------------------------------------------------

test("resolveABLoopRegion needs both points and a reviewable span", () => {
  assert.equal(resolveABLoopRegion({ aMs: null, bMs: 500 }, 10_000), null);
  assert.equal(resolveABLoopRegion({ aMs: 500, bMs: null }, 10_000), null);
  // A zero or sub-minimum span would strobe the playhead: refused, not armed.
  assert.equal(
    resolveABLoopRegion({ aMs: 500, bMs: 500 }, 10_000),
    null
  );
  assert.equal(
    resolveABLoopRegion({ aMs: 500, bMs: 500 + AB_LOOP_MIN_SPAN_MS - 1 }, 10_000),
    null
  );
  assert.deepEqual(
    resolveABLoopRegion({ aMs: 500, bMs: 500 + AB_LOOP_MIN_SPAN_MS }, 10_000),
    { startMs: 500, endMs: 500 + AB_LOOP_MIN_SPAN_MS }
  );
});

test("resolveABLoopRegion clamps a stale end to the trimmed media duration", () => {
  // Region recorded against a longer cut still loops on a trimmed timeline.
  const region = resolveABLoopRegion({ aMs: 8_000, bMs: 30_000 }, 12_000);
  assert.deepEqual(region, { startMs: 8_000, endMs: 12_000 });
  // Clamping can also collapse the span below the minimum: then no loop.
  assert.equal(
    resolveABLoopRegion({ aMs: 11_980, bMs: 30_000 }, 12_000),
    null
  );
});

// ---------------------------------------------------------------------------
// Wrap rule — shared by the demo ticker and the real-video player
// ---------------------------------------------------------------------------

test("wrapPlayheadInABLoop wraps at B and is a no-op without a region", () => {
  const region = { startMs: 4_000, endMs: 9_000 };
  assert.equal(wrapPlayheadInABLoop(9_000, region), 4_000);
  assert.equal(wrapPlayheadInABLoop(12_000, region), 4_000);
  assert.equal(wrapPlayheadInABLoop(8_999, region), 8_999);
  assert.equal(wrapPlayheadInABLoop(1_000, region), 1_000);
  assert.equal(wrapPlayheadInABLoop(77_000, null), 77_000);
});

// ---------------------------------------------------------------------------
// Labels
// ---------------------------------------------------------------------------

test("formatABLoopSpan picks ms, seconds, or minutes", () => {
  assert.equal(formatABLoopSpan(850), "850ms");
  assert.equal(formatABLoopSpan(5_600), "5.6s");
  assert.equal(formatABLoopSpan(12_400), "12s");
  assert.equal(formatABLoopSpan(64_000), "1m 04s");
});

test("describeABLoopRegion names both edges and the span", () => {
  assert.equal(
    describeABLoopRegion({ startMs: 4_200, endMs: 9_800 }),
    "00:04.200 \u2192 00:09.800 \u00b7 5.6s"
  );
});

// ---------------------------------------------------------------------------
// Wiring guards — the pure rules only matter if every player applies them
// ---------------------------------------------------------------------------

test("both playback paths and the state layer apply the A/B loop", () => {
  // Demo playback (no media file) wraps in the App RAF ticker.
  assert.match(appSrc, /wrapPlayheadInABLoop/);
  // Real-video playback wraps the <video> element in the Stage RAF ticker.
  assert.match(stageSrc, /wrapPlayheadInABLoop/);
  assert.match(stageSrc, /abLoopRegion/);
  // State exposes the points, the resolved region, and both actions.
  assert.match(stateSrc, /setABLoopPointAtPlayhead/);
  assert.match(stateSrc, /clearABLoop/);
  // A project switch must not carry stale absolute timestamps into new media.
  const loadFn = stateSrc.slice(
    stateSrc.indexOf("async function loadProjectWorkspace"),
    stateSrc.indexOf("async function loadProjectWorkspace") + 2_000
  );
  assert.match(loadFn, /setLoopPointAMs\(null\)/);
  assert.match(loadFn, /setLoopPointBMs\(null\)/);
  // The palette offers all three gestures.
  assert.match(paletteSrc, /set-loop-point-a/);
  assert.match(paletteSrc, /set-loop-point-b/);
  assert.match(paletteSrc, /clear-ab-loop/);
});