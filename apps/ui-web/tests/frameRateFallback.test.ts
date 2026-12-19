import assert from "node:assert/strict";
import test from "node:test";
import {
  formatSmpte,
  frameToMs,
  msToFrame,
  safeFrameRate,
} from "../src/domainExt.ts";

// An unprobed media ref carries `fps: 0`, and an older workspace build can restore
// `fps: NaN` (media-engine documents both states). Every frame↔time computation in the
// live UI must apply the one published fallback policy — a non-finite or non-positive
// rate reads 30 fps, parity with the Rust `safe_fps` helper and `formatSmpte` — instead
// of clamping to 1 fps (`Math.max(1, 0)`) or propagating `NaN` (`Math.max(1, NaN)`).

test("safeFrameRate keeps a usable rate and falls back to 30 for a broken one", () => {
  assert.equal(safeFrameRate(30), 30);
  assert.equal(safeFrameRate(29.97), 29.97);
  assert.equal(safeFrameRate(23.976), 23.976);
  assert.equal(safeFrameRate(0), 30);
  assert.equal(safeFrameRate(-5), 30);
  assert.equal(safeFrameRate(Number.NaN), 30);
  assert.equal(safeFrameRate(Number.POSITIVE_INFINITY), 30);
  assert.equal(safeFrameRate(Number.NEGATIVE_INFINITY), 30);
});

test("msToFrame reads an unprobed or NaN rate as 30 fps, never 1 fps or NaN", () => {
  const oneSecond = 1_000;
  // Parity: broken rates behave exactly like an explicit 30 fps.
  assert.equal(msToFrame(oneSecond, 0), msToFrame(oneSecond, 30));
  assert.equal(msToFrame(oneSecond, Number.NaN), msToFrame(oneSecond, 30));
  assert.equal(msToFrame(oneSecond, 0), 30);
  assert.equal(msToFrame(500, Number.NaN), 15);
  // Never the old 1 fps clamp (a 30× coarser grid than every export path).
  assert.notEqual(msToFrame(oneSecond, 0), 1);
  // Usable rates keep counting at their exact rate.
  assert.equal(msToFrame(1_000, 25), 25);
  assert.equal(msToFrame(200, 29.97), 5); // floor(5.994)
});

test("frameToMs reads an unprobed or NaN rate as 30 fps, never 1 fps or NaN", () => {
  assert.equal(frameToMs(30, 0), 1_000);
  assert.equal(frameToMs(30, Number.NaN), 1_000);
  assert.equal(frameToMs(15, Number.NaN), 500);
  // Never the old 1 fps clamp (frame 30 would read as 30 seconds instead of 1).
  assert.notEqual(frameToMs(30, 0), 30_000);
  // Usable rates keep converting at their exact rate.
  assert.equal(frameToMs(25, 25), 1_000);
});

test("formatSmpte and the frame helpers agree on a broken rate", () => {
  // The transport readout already fell back to 30 fps; the scrub math must now match
  // it instead of scrubbing on a different frame grid than the timecode displays.
  assert.equal(formatSmpte(1_000, Number.NaN), "00:00:01:00");
  assert.equal(formatSmpte(1_000, 0), formatSmpte(1_000, 30));
  assert.equal(msToFrame(1_000, Number.NaN), 30);
  assert.equal(frameToMs(msToFrame(1_000, 0), 0), 1_000);
});

test("frame↔ms round-trips stay finite for every rate class", () => {
  for (const fps of [0, Number.NaN, -1, 23.976, 29.97, 30, 60]) {
    const frame = msToFrame(12_345, fps);
    assert.ok(Number.isFinite(frame), `msToFrame finite at fps=${fps}`);
    const back = frameToMs(frame, fps);
    assert.ok(Number.isFinite(back), `frameToMs finite at fps=${fps}`);
    // Round-trip drift stays within one frame at the resolved rate.
    const rate = safeFrameRate(fps);
    assert.ok(Math.abs(back - 12_345) <= 1_000 / rate + 1);
  }
});