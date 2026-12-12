import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import type { RedactionTrack } from "../src/bindings.ts";
import {
  findAdjacentShieldTrack,
  type ShieldTrackVerdict,
} from "../src/domainExt.ts";

/** Builds a minimal shield track spanning frames [fromFrame, toFrame]. */
function track(
  id: number,
  fromFrame: number,
  toFrame: number,
  kind: RedactionTrack["kind"] = "qr_code",
  overrides: Partial<RedactionTrack> = {}
): RedactionTrack {
  const keyframes = [];
  for (let f = fromFrame; f <= toFrame; f++) {
    keyframes.push({
      frame_index: f,
      bbox: { x: 0.1, y: 0.1, w: 0.2, h: 0.2 },
      confidence: 0.9,
    });
  }
  return {
    track_id: id,
    kind,
    enabled: true,
    whitelisted: false,
    keyframes,
    ...overrides,
  };
}

const EMPTY_VERDICTS: Record<number, ShieldTrackVerdict> = {};

test("forward finds the first flagged track starting strictly after the playhead", () => {
  const tracks = [track(1, 0, 30), track(2, 100, 120), track(3, 200, 210)];
  const hit = findAdjacentShieldTrack(tracks, EMPTY_VERDICTS, 0, 1, 30);
  assert.ok(hit);
  assert.equal(hit.track.track_id, 2);
  assert.equal(hit.startMs, 3333); // frame 100 @ 30fps (rounded)

  // A playhead exactly on a track's start skips that track (strictly after).
  const hit2 = findAdjacentShieldTrack(tracks, EMPTY_VERDICTS, 3333, 1, 30);
  assert.ok(hit2);
  assert.equal(hit2.track.track_id, 3);
});

test("backward finds the latest flagged track that fully ended at or before the playhead", () => {
  const tracks = [track(1, 0, 30), track(2, 100, 120), track(3, 200, 210)];
  const hit = findAdjacentShieldTrack(tracks, EMPTY_VERDICTS, 5000, -1, 30);
  assert.ok(hit);
  assert.equal(hit.track.track_id, 2);

  // Mid-track does not count as "ended": backward from inside track 2 lands on 1.
  const mid = findAdjacentShieldTrack(tracks, EMPTY_VERDICTS, 3500, -1, 30);
  assert.ok(mid);
  assert.equal(mid.track.track_id, 1);
});

test("neither direction wraps around the timeline", () => {
  const tracks = [track(1, 0, 30), track(2, 100, 120)];
  assert.equal(findAdjacentShieldTrack(tracks, EMPTY_VERDICTS, 5000, 1, 30), null);
  assert.equal(findAdjacentShieldTrack(tracks, EMPTY_VERDICTS, 0, -1, 30), null);
});

test("dismissed (not_pii) and whitelisted tracks are never jump targets", () => {
  const tracks = [
    track(1, 0, 30),
    track(2, 100, 120, "face", { whitelisted: true }),
    track(3, 200, 210),
  ];
  const verdicts: Record<number, ShieldTrackVerdict> = { 1: "not_pii" };
  const hit = findAdjacentShieldTrack(tracks, verdicts, 0, 1, 30);
  assert.ok(hit);
  assert.equal(hit.track.track_id, 3);
  const back = findAdjacentShieldTrack(tracks, verdicts, 1500, -1, 30);
  assert.equal(back, null);
});

test("a flagged track whose blur is switched off still counts (unblurred is worth revisiting)", () => {
  const tracks = [track(1, 30, 60, "screen_pii", { enabled: false })];
  const hit = findAdjacentShieldTrack(tracks, EMPTY_VERDICTS, 0, 1, 30);
  assert.ok(hit);
  assert.equal(hit.track.track_id, 1);
});

test("tracks without keyframes and unsorted keyframes are handled", () => {
  const empty = track(1, 0, 0);
  empty.keyframes = [];
  const unsorted = track(2, 0, 0);
  unsorted.keyframes = [
    { frame_index: 60, bbox: { x: 0, y: 0, w: 0.1, h: 0.1 }, confidence: 0.8 },
    { frame_index: 30, bbox: { x: 0, y: 0, w: 0.1, h: 0.1 }, confidence: 0.8 },
  ];
  const hit = findAdjacentShieldTrack([empty, unsorted], EMPTY_VERDICTS, 0, 1, 30);
  assert.ok(hit);
  assert.equal(hit.track.track_id, 2);
  assert.equal(hit.startMs, 1000); // min frame 30 @ 30fps
  assert.equal(hit.endMs, 2000); // max frame 60 @ 30fps
});

test("ties on start time resolve deterministically by track id", () => {
  const tracks = [track(9, 100, 110), track(4, 100, 110, "face")];
  const hit = findAdjacentShieldTrack(tracks, EMPTY_VERDICTS, 0, 1, 30);
  assert.ok(hit);
  assert.equal(hit.track.track_id, 4);
});

test("a non-finite or zero fps falls back to 30 instead of producing NaN targets", () => {
  const tracks = [track(1, 30, 60)];
  const hit = findAdjacentShieldTrack(tracks, EMPTY_VERDICTS, 0, 1, 0);
  assert.ok(hit);
  assert.equal(hit.startMs, 1000);
  assert.ok(Number.isFinite(hit.startMs) && Number.isFinite(hit.endMs));
});

// ---------------------------------------------------------------------------
// Wiring guards: the palette, the key handler, and the studio action exist.
// ---------------------------------------------------------------------------

test("palette, key handler and state action are wired for G / ⇧G shield flag nav", () => {
  const stateSrc = readFileSync(new URL("../src/state.ts", import.meta.url), "utf8");
  const paletteSrc = readFileSync(
    new URL("../src/components/CommandPalette.tsx", import.meta.url),
    "utf8"
  );
  const appSrc = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
  const overlaysSrc = readFileSync(
    new URL("../src/components/Overlays.tsx", import.meta.url),
    "utf8"
  );

  assert.match(stateSrc, /function jumpToAdjacentShieldTrack\(direction: 1 \| -1\)/);
  assert.match(paletteSrc, /jump-next-shield-track/);
  assert.match(paletteSrc, /jump-prev-shield-track/);
  assert.match(appSrc, /lower === "g"/);
  assert.match(appSrc, /jumpToAdjacentShieldTrack\(evt\.shiftKey \? -1 : 1\)/);
  assert.match(overlaysSrc, /Jump to Next \/ Previous Privacy Track/, "G / ⇧G");
});