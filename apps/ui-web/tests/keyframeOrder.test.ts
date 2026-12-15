import assert from "node:assert/strict";
import test from "node:test";
import type {
  ProjectWorkspaceState,
  RedactionKeyframe,
  RedactionTrack,
  ShieldConfig,
} from "../src/bindings.ts";
import {
  PROJECT_TRANSFER_FORMAT,
  PROJECT_TRANSFER_VERSION,
  interpolateTrackAt,
  planProjectTransferImport,
  trackFrameBounds,
} from "../src/domainExt.ts";

// ---------------------------------------------------------------------------
// Out-of-order shield keyframes (imported or hand-edited project files)
//
// Rust's export path (`interpolate_boxes_for_frame`) sorts unsorted keyframes
// defensively, so exports were always correct — but the web Stage/Timeline
// readers binary-searched the stored array and treated kfs[0]/kfs.at(-1) as
// the temporally first/last keyframe. A file whose keyframes were written out
// of order drew privacy boxes at the wrong frames (or none at all on the
// Stage) while the export stayed right: a preview-side zero-leak.
// ---------------------------------------------------------------------------

const CFG: ShieldConfig = {
  detect_plates: true,
  detect_faces: true,
  detect_screen_pii: true,
  detect_qr: true,
  blur_style: "gaussian",
  spatial_padding_ratio: 0.05,
  temporal_padding_frames: 12,
};

function kf(frameIndex: number, x: number): RedactionKeyframe {
  return { frame_index: frameIndex, bbox: { x, y: 0.1, w: 0.2, h: 0.3 }, confidence: 0.9 };
}

const SORTED: RedactionKeyframe[] = [kf(10, 0.1), kf(40, 0.3), kf(90, 0.5), kf(150, 0.7)];

function track(keyframes: RedactionKeyframe[]): RedactionTrack {
  return { track_id: 7, kind: "face", enabled: true, whitelisted: false, keyframes };
}

// Deterministic shuffle that genuinely reorders this fixture.
const SHUFFLED: RedactionKeyframe[] = [SORTED[2], SORTED[0], SORTED[3], SORTED[1]];

test("interpolateTrackAt reads shuffled keyframes exactly like sorted ones", () => {
  const frames = [0, 1, 5, 9, 10, 11, 20, 39, 40, 65, 90, 120, 149, 150, 161, 162, 163, 400];
  for (const frame of frames) {
    assert.deepEqual(
      interpolateTrackAt(track(SHUFFLED), frame, CFG),
      interpolateTrackAt(track(SORTED), frame, CFG),
      `frame ${frame}: shuffled track diverges from the sorted track`
    );
  }
});

test("interpolateTrackAt still holds first/last boxes across the temporal pad", () => {
  // Frame 5 is inside the 12-frame lead-in pad: it holds the first keyframe's box,
  // not null and not an extrapolation (the pad window reaches below frame 0, so even
  // frame 0 holds).
  const leadIn = interpolateTrackAt(track(SHUFFLED), 5, CFG);
  assert.ok(leadIn);
  assert.deepEqual(leadIn.raw, SORTED[0].bbox);
  // Frame 161 is inside the trailing pad of the last keyframe (150 + 12).
  const tailHold = interpolateTrackAt(track(SHUFFLED), 161, CFG);
  assert.ok(tailHold);
  assert.deepEqual(tailHold.raw, SORTED[3].bbox);
  // Beyond the pads (frame > 150 + 12) there is no box — for either ordering.
  assert.equal(interpolateTrackAt(track(SHUFFLED), 163, CFG), null);
  assert.equal(interpolateTrackAt(track(SHUFFLED), 400, CFG), null);
});

test("interpolateTrackAt interpolates between shuffled keyframes like the sorted pass", () => {
  // Frame 65 sits between keyframes 40 and 90: the shuffled array must produce the
  // same midpoint box as the sorted one (t = 0.5 across a 50-frame span).
  const shuffledMid = interpolateTrackAt(track(SHUFFLED), 65, CFG);
  const sortedMid = interpolateTrackAt(track(SORTED), 65, CFG);
  assert.ok(shuffledMid && sortedMid);
  assert.deepEqual(shuffledMid, sortedMid);
  assert.ok(Math.abs(shuffledMid.raw.x - 0.4) < 1e-9);
});

test("trackFrameBounds spans the true first/last keyframe despite input order", () => {
  assert.deepEqual(trackFrameBounds(track(SHUFFLED), CFG, 300), [10, 150, 0, 162]);
  assert.deepEqual(trackFrameBounds(track(SORTED), CFG, 300), [10, 150, 0, 162]);
});

test("importing a project file sorts each track's keyframes into temporal order", () => {
  const workspace: ProjectWorkspaceState = {
    project_id: "11111111-1111-4111-8111-111111111111",
    transcript: {
      locale: "en-US",
      segments: [],
      asr_model_version: "test",
      llm_model_version: "test",
    },
    tracks: [track(SHUFFLED)],
    shield_config: CFG,
  };
  const file = JSON.stringify({
    format: PROJECT_TRANSFER_FORMAT,
    version: PROJECT_TRANSFER_VERSION,
    project: {
      title: "Out-of-order keyframes",
      media: { id: "m1", path: "/tmp/clip.mp4", duration_ms: 60_000, width: 1920, height: 1080, fps: 30 },
    },
    workspace,
  });
  const plan = planProjectTransferImport(file, "22222222-2222-4222-8222-222222222222");
  assert.ok(plan.ok, `import failed: ${plan.error}`);
  const imported = plan.workspace?.tracks[0];
  assert.ok(imported);
  assert.deepEqual(
    imported.keyframes.map((k) => k.frame_index),
    [10, 40, 90, 150]
  );
  // Each keyframe kept its own bbox: sorting reorders rows, it never rewrites them.
  assert.deepEqual(
    imported.keyframes.map((k) => k.bbox.x),
    [0.1, 0.3, 0.5, 0.7]
  );
});

test("a single-keyframe or empty track is untouched by the ordering guard", () => {
  const single = track([kf(42, 0.2)]);
  assert.deepEqual(interpolateTrackAt(single, 42, CFG)?.raw, kf(42, 0.2).bbox);
  assert.deepEqual(trackFrameBounds(single, CFG, 100), [42, 42, 30, 54]);
  const empty = track([]);
  assert.equal(interpolateTrackAt(empty, 0, CFG), null);
  assert.equal(trackFrameBounds(empty, CFG, 100), null);
});