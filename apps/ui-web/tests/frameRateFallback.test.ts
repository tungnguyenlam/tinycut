import assert from "node:assert/strict";
import test from "node:test";
import {
  formatSmpte,
  frameToMs,
  msToFrame,
  safeFrameRate,
  stepFrameSeek,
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

test("safeFrameRate refuses an over-cap mistagged rate like Rust resolve_export_fps does", () => {
  // A hand-edited or mistagged project can carry `fps: 90000` — the project
  // importer accepts any `fps > 0` verbatim (a bare positive check, no cap),
  // so the mistag reaches the live UI intact. Rust refuses an over-cap ref at
  // the point of use (`resolve_export_fps` re-applies `MAX_PROBED_VIDEO_FPS`
  // and falls through to a fresh container probe, ultimately the 30 fps
  // fallback). The live-UI grid must read the same mistag the same way, or
  // the preview runs on a 90,000 fps frame grid while the export runs at the
  // probed rate: a keyframe pinned from the preview lands at 3600× the
  // intended exported frame — the face it guards never gets redacted — and
  // the SMPTE readout counts an absurd FF field.
  assert.equal(safeFrameRate(90000), 30);
  assert.equal(safeFrameRate(241), 30); // just over the cap: unknown, not clamped
  assert.equal(safeFrameRate(240), 240); // the cap itself stays trusted
  assert.equal(msToFrame(5000, 90000), 150); // the preview grid is the capped one
  assert.equal(frameToMs(150, 90000), 5000);
  // Counting and labelling read one and the same rate: a mistagged ref must
  // not count at the capped rate and label at the raw one (a 10 s clip used
  // to read 00:00:00:300 once the count was capped but the label was not).
  assert.equal(formatSmpte(10_000, 90000), "00:00:10:00");
  assert.equal(formatSmpte(1_000, 90000), formatSmpte(1_000, 30));
  // Usable rates are untouched: the cap only refuses what Rust refuses.
  assert.equal(formatSmpte(60_000, 29.97), "00:00:59:28");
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

test("stepFrameSeek snaps on the safe policy's grid, never a 1 fps clamp", () => {
  // The frame-seek shortcut used to snap with `Math.max(1, fps)` while converting
  // with `frameToMs`'s safe rate — two clocks inside one function. A broken rate
  // must step exactly one frame at the shared 30 fps fallback, and never hand the
  // playhead `NaN`.
  assert.equal(stepFrameSeek(1_000, 1, 0, 60_000), 1_033); // frame 30 → 31
  assert.equal(stepFrameSeek(1_000, -1, 0, 60_000), 967); // frame 30 → 29
  assert.equal(stepFrameSeek(1_000, 1, Number.NaN, 60_000), 1_033);
  assert.equal(stepFrameSeek(1_000, 1, -5, 60_000), stepFrameSeek(1_000, 1, 30, 60_000));
  assert.ok(Number.isFinite(stepFrameSeek(1_000, 1, Number.NaN, 60_000)));
  // Usable integer rates are unchanged.
  assert.equal(stepFrameSeek(1_000, 1, 25, 60_000), 1_040);
  assert.equal(stepFrameSeek(1_000, -1, 30, 60_000), 967); // frame 30 → 29
});

test("stepFrameSeek keeps sub-1 fps media on its true frame grid", () => {
  // A VFR capture tagged at a sub-1 fps rate is legal: the old 1 fps snap grid
  // overshot every step (4s + one frame stepped to 10s instead of 6s, three
  // frames at once). The snap grid must be the same 0.5 fps clock `frameToMs`
  // converts with.
  assert.equal(stepFrameSeek(4_000, 1, 0.5, 20_000), 6_000); // frame 2 → 3
  assert.equal(stepFrameSeek(4_000, -1, 0.5, 20_000), 2_000); // frame 2 → 1
  // Repeated presses from mid-frame positions land on frame boundaries and
  // never stall: 3.5s snaps to frame 2, then steps to frame 3 (6s).
  assert.equal(stepFrameSeek(3_500, 1, 0.5, 20_000), 6_000);
  assert.equal(stepFrameSeek(2_500, 1, 0.5, 20_000), 4_000); // snap frame 1 → step to 2
});
