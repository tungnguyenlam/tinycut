import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  PREVIEW_VOLUME_LOW_TIER,
  createDefaultStudioSettings,
  normalizeStudioSettings,
  previewVolumePercent,
  resolvePreviewVolumeTier,
  stepPreviewVolume,
} from "../src/settings.ts";

// ---------------------------------------------------------------------------
// Source under test, read as text for the wiring guards below
// ---------------------------------------------------------------------------

const stateSrc = readFileSync(new URL("../src/state.ts", import.meta.url), "utf8");
const stageSrc = readFileSync(new URL("../src/components/Stage.tsx", import.meta.url), "utf8");
const appSrc = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
const paletteSrc = readFileSync(
  new URL("../src/components/CommandPalette.tsx", import.meta.url),
  "utf8"
);
const overlaysSrc = readFileSync(
  new URL("../src/components/Overlays.tsx", import.meta.url),
  "utf8"
);
const studioCss = readFileSync(new URL("../src/styles/studio.css", import.meta.url), "utf8");

// ---------------------------------------------------------------------------
// Pure: defaults, normalization, and persistence round-trip
// ---------------------------------------------------------------------------

test("a fresh workspace opens at full preview volume", () => {
  assert.equal(createDefaultStudioSettings().previewVolume, 1);
});

test("normalize keeps a valid persisted volume and repairs anything else", () => {
  const base = createDefaultStudioSettings();

  // A valid value survives untouched.
  assert.equal(normalizeStudioSettings({ previewVolume: 0.35 }).previewVolume, 0.35);
  assert.equal(normalizeStudioSettings({ previewVolume: 0 }).previewVolume, 0);
  assert.equal(normalizeStudioSettings({ previewVolume: 1 }).previewVolume, 1);

  // Out-of-range values clamp into 0..1 instead of silencing or overdriving.
  assert.equal(normalizeStudioSettings({ previewVolume: 4 }).previewVolume, 1);
  assert.equal(normalizeStudioSettings({ previewVolume: -2 }).previewVolume, 0);

  // Missing, hand-edited, or non-numeric values fall back to full volume —
  // never to a silent preview.
  assert.equal(normalizeStudioSettings({}).previewVolume, 1);
  assert.equal(normalizeStudioSettings(null).previewVolume, 1);
  assert.equal(normalizeStudioSettings({ previewVolume: "loud" }).previewVolume, 1);
  assert.equal(normalizeStudioSettings({ previewVolume: NaN }).previewVolume, 1);
  assert.equal(
    normalizeStudioSettings({ previewVolume: base.previewVolume }).previewVolume,
    base.previewVolume
  );
});

// ---------------------------------------------------------------------------
// Pure: the icon / accessible-name tier
// ---------------------------------------------------------------------------

test("mute always wins the tier, then a quiet slider reads low", () => {
  assert.equal(resolvePreviewVolumeTier(1, true), "muted");
  assert.equal(resolvePreviewVolumeTier(0.2, true), "muted");
  assert.equal(resolvePreviewVolumeTier(0, false), "muted");

  assert.equal(resolvePreviewVolumeTier(0.01, false), "low");
  assert.equal(resolvePreviewVolumeTier(PREVIEW_VOLUME_LOW_TIER - 0.01, false), "low");
  // The threshold itself is no longer "low".
  assert.equal(resolvePreviewVolumeTier(PREVIEW_VOLUME_LOW_TIER, false), "full");
  assert.equal(resolvePreviewVolumeTier(1, false), "full");

  // Garbage input never crashes the transport render: treat as full volume.
  assert.equal(resolvePreviewVolumeTier(undefined, false), "full");
  assert.equal(resolvePreviewVolumeTier(NaN, false), "full");
});

test("the percent label is a whole number within 0–100", () => {
  assert.equal(previewVolumePercent(1), 100);
  assert.equal(previewVolumePercent(0), 0);
  assert.equal(previewVolumePercent(0.357), 36);
  assert.equal(previewVolumePercent(7), 100);
  assert.equal(previewVolumePercent(-1), 0);
  assert.equal(previewVolumePercent(undefined), 100);
});

// ---------------------------------------------------------------------------
// Pure: the exact-step path
// ---------------------------------------------------------------------------

test("stepping the volume is quantized, clamped, and honest at the edges", () => {
  // Repeated nudges never drift into float noise.
  let v = 0.1;
  for (let i = 0; i < 9; i++) v = stepPreviewVolume(v, 1).value;
  assert.equal(v, 1);

  assert.deepEqual(stepPreviewVolume(0.5, 1), { value: 0.6, unchanged: false });
  assert.deepEqual(stepPreviewVolume(0.5, -1), { value: 0.4, unchanged: false });

  // At an edge the step reports unchanged instead of silently clamping.
  assert.deepEqual(stepPreviewVolume(1, 1), { value: 1, unchanged: true });
  assert.deepEqual(stepPreviewVolume(0, -1), { value: 0, unchanged: true });

  // Garbage current value recovers to full volume.
  assert.deepEqual(stepPreviewVolume("x", -1), { value: 0.9, unchanged: false });
});

// ---------------------------------------------------------------------------
// Wiring: the slider, the element volume, and the mute interplay
// ---------------------------------------------------------------------------

test("the transport renders a volume slider that commits through setPreviewVolume", () => {
  assert.match(stageSrc, /class="tc-volume-slider"/);
  assert.match(stageSrc, /type="range"/);
  // The slider commits to the persisted setting, not a session-only signal.
  assert.match(stageSrc, /state\.setPreviewVolume\(next\)/);
  // Dragging away from silence unmutes, so the preview never stays silent
  // against the user's intent.
  assert.match(stageSrc, /next > 0 && state\.previewMuted\(\)/);
  // The element volume follows the setting (or the in-flight drag value).
  assert.match(stageSrc, /videoEl\.volume = volume/);
  assert.match(stageSrc, /dragVolume\(\) \?\? state\.settings\(\)\.previewVolume/);
});

test("setPreviewVolume clamps and persists through the settings blob", () => {
  assert.match(stateSrc, /function setPreviewVolume\(volume: number\)/);
  assert.match(stateSrc, /updateSettings\(\(prev\) => \(\{ \.\.\.prev, previewVolume: clamped \}\)\)/);
  assert.ok(stateSrc.includes("setPreviewVolume,"), "setPreviewVolume must be exposed on the context");
});

test("unmuting from a zeroed slider restores audible volume everywhere", () => {
  // V key, transport button, and palette command all bump a dead-zero level
  // back to full instead of unmuting into silence.
  for (const [name, src] of [
    ["App.tsx", appSrc],
    ["Stage.tsx", stageSrc],
    ["CommandPalette.tsx", paletteSrc],
  ] as const) {
    assert.match(
      src,
      /previewVolume <= 0/,
      `${name} must restore volume when unmuting from zero`
    );
    assert.match(src, /setPreviewVolume\(1\)/, `${name} must restore full volume`);
  }
});

test("the shortcuts sheet and stylesheet know about the volume control", () => {
  assert.match(overlaysSrc, /Preview Volume/);
  assert.match(studioCss, /\.tc-volume-slider/);
  // The slider must stay keyboard-focusable (native range input, no
  // outline suppression without a replacement).
  assert.match(studioCss, /\.tc-volume-slider:focus-visible/);
});