import { For, Show, createEffect, createMemo, createSignal, type Component } from "solid-js";
import type { BlurStyle, RedactionKind, RedactionTrack } from "../bindings";
import { commands, isTauriRuntime } from "../bridge";
import {
  adjustTrackFrameRange,
  collectBlurredShieldTracks,
  collectUnblurredShieldTracks,
  formatSegTime,
  frameToMs,
  interpolateTrackAt,
  msToFrame,
  safeFrameRate,
} from "../domainExt";
import { sampleTracks, sampleTrackVerdicts, useStudio } from "../state";
import { EmptyState } from "./EmptyState";
import { IconClose, IconEdit, IconPlus, IconShield } from "./Icons";
import { ManualEditBanner } from "./ManualEditBanner";

const BLUR_STYLES: [BlurStyle, string][] = [
  ["gaussian", "Gaussian"],
  ["pixelate", "Pixelate"],
  ["solid_mask", "Solid"],
];

const MANUAL_MASK_KINDS: [RedactionKind, string][] = [
  ["license_plate", "Plate"],
  ["face", "Face"],
  ["screen_pii", "Screen PII"],
  ["qr_code", "QR"],
];

const TrackTimingEditor: Component<{
  track: RedactionTrack;
  fps: number;
  durationMs: number;
  currentMs: number;
  onFocusField: () => void;
  onBlurField: () => void;
  onCommitRange: (nextStartMs: number, nextEndMs: number) => void;
  onPinKeyframe: () => void;
}> = (props) => {
  const firstMs = () =>
    props.track.keyframes[0]
      ? frameToMs(props.track.keyframes[0].frame_index, props.fps)
      : 0;
  const lastMs = () =>
    props.track.keyframes.length > 0
      ? frameToMs(
          props.track.keyframes[props.track.keyframes.length - 1].frame_index,
          props.fps
        )
      : firstMs();

  const [startDraft, setStartDraft] = createSignal((firstMs() / 1000).toFixed(2));
  const [endDraft, setEndDraft] = createSignal((lastMs() / 1000).toFixed(2));
  let editingStart = false;
  let editingEnd = false;

  createEffect(() => {
    const s = (firstMs() / 1000).toFixed(2);
    if (!editingStart) setStartDraft(s);
  });
  createEffect(() => {
    const e = (lastMs() / 1000).toFixed(2);
    if (!editingEnd) setEndDraft(e);
  });

  function commit(): void {
    const sSec = Number.parseFloat(startDraft().trim());
    const eSec = Number.parseFloat(endDraft().trim());
    const maxDur = Math.max(100, props.durationMs);
    if (!Number.isFinite(sSec) || !Number.isFinite(eSec) || sSec < 0 || eSec < 0) {
      setStartDraft((firstMs() / 1000).toFixed(2));
      setEndDraft((lastMs() / 1000).toFixed(2));
      return;
    }
    const nextStart = Math.max(0, Math.min(maxDur, Math.round(sSec * 1000)));
    const nextEnd = Math.max(nextStart, Math.min(maxDur, Math.round(eSec * 1000)));
    if (nextStart !== firstMs() || nextEnd !== lastMs()) {
      props.onCommitRange(nextStart, nextEnd);
    }
    setStartDraft((nextStart / 1000).toFixed(2));
    setEndDraft((nextEnd / 1000).toFixed(2));
  }

  return (
    <div class="tc-track-manual-box" onClick={(e) => e.stopPropagation()}>
      <div class="tc-timing-row">
        <label class="tc-timing-field">
          <span class="tc-timing-field__label">Start (s)</span>
          <input
            type="number"
            step="0.1"
            min="0"
            class="tc-input tc-timing-input tc-mono"
            value={startDraft()}
            onFocus={() => {
              editingStart = true;
              props.onFocusField();
            }}
            onInput={(e) => setStartDraft(e.currentTarget.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.isComposing) e.currentTarget.blur();
            }}
            onBlur={() => {
              editingStart = false;
              commit();
              props.onBlurField();
            }}
          />
        </label>
        <label class="tc-timing-field">
          <span class="tc-timing-field__label">End (s)</span>
          <input
            type="number"
            step="0.1"
            min="0"
            class="tc-input tc-timing-input tc-mono"
            value={endDraft()}
            onFocus={() => {
              editingEnd = true;
              props.onFocusField();
            }}
            onInput={(e) => setEndDraft(e.currentTarget.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.isComposing) e.currentTarget.blur();
            }}
            onBlur={() => {
              editingEnd = false;
              commit();
              props.onBlurField();
            }}
          />
        </label>
      </div>
      <div class="tc-flex-row tc-gap-1" style={{ "flex-wrap": "wrap" }}>
        <button aria-label="Set track start to current playhead"
          class="tc-btn tc-btn--ghost tc-btn--sm"
          title="Set track start to current playhead"
          onClick={() => {
            const cur = Math.max(0, Math.round(props.currentMs));
            props.onCommitRange(cur, Math.max(cur, lastMs()));
          }}
        >
          In @ Playhead
        </button>
        <button aria-label="Set track end to current playhead"
          class="tc-btn tc-btn--ghost tc-btn--sm"
          title="Set track end to current playhead"
          onClick={() => {
            const cur = Math.max(0, Math.round(props.currentMs));
            props.onCommitRange(Math.min(firstMs(), cur), cur);
          }}
        >
          Out @ Playhead
        </button>
        <button aria-label="Pin an explicit keyframe at the current playhead"
          class="tc-btn tc-btn--ghost tc-btn--sm"
          title="Pin an explicit keyframe at the current playhead"
          onClick={() => props.onPinKeyframe()}
        >
          + Keyframe
        </button>
      </div>
    </div>
  );
};

export const ShieldInspector: Component = () => {
  const state = useStudio();

  const cfg = () => state.shieldCfg();
  const tracks = () => state.tracks();
  const fps = () => safeFrameRate(state.project().media.fps);
  const busy = () => state.busyJob() !== null;

  const plateCount = () =>
    tracks().filter((t) => t.kind === "license_plate").length;
  const faceCount = () => tracks().filter((t) => t.kind === "face").length;
  const piiCount = () =>
    tracks().filter((t) => t.kind === "screen_pii").length;
  const qrCount = () => tracks().filter((t) => t.kind === "qr_code").length;
  // Privacy-flagged tracks whose blur is switched off — the "Blur all" sweep.
  const unblurredShieldCount = createMemo(() =>
    collectUnblurredShieldTracks(tracks(), state.trackVerdicts()).length
  );
  // Tracks actively blurring right now — the "Disarm all" bulk reversal.
  const blurredShieldCount = createMemo(() =>
    collectBlurredShieldTracks(tracks(), state.trackVerdicts()).length
  );

  function updateShieldCfg(
    updater: (c: ReturnType<typeof state.shieldCfg>) => ReturnType<typeof state.shieldCfg>
  ): void {
    state.setShieldCfg(updater);
    state.setDirty(true);
  }

  async function onScan(): Promise<void> {
    const media = state.project().media;
    const scanCfg = state.shieldCfg();
    state.setBusyJob("Privacy Shield Scan");
    try {
      if (isTauriRuntime() && !state.isDemoMedia()) {
        const detected = await commands.detectPrivacyLocal(media, scanCfg);
        state.pushUndo("Run Privacy Shield scan");
        state.setTracks(detected);
        state.setManualTrackIds(new Set<number>());
        state.setTrackVerdicts(sampleTrackVerdicts(detected));
        state.setSelectedTrackId(detected[0]?.track_id ?? null);
        state.notify("success", `Detected ${detected.length} privacy track(s)`);
      } else {
        state.pushUndo("Run Privacy Shield scan");
        const demoTracks = sampleTracks();
        state.setTracks(demoTracks);
        state.setManualTrackIds(new Set<number>());
        state.setTrackVerdicts(sampleTrackVerdicts(demoTracks));
        state.setSelectedTrackId(demoTracks[0]?.track_id ?? null);
        state.notify(
          "success",
          state.isDemoMedia()
            ? `Demo preview: loaded ${demoTracks.length} tracked privacy masks`
            : `Preview: ByteTrack + Zero-Leak updated ${demoTracks.length} tracks`
        );
      }
    } catch (e) {
      state.notify("error", `Shield scan failed: ${String(e)}`);
    } finally {
      state.clearBusyJob();
    }
  }

  function swatchClass(track: RedactionTrack, isRejected: boolean): string {
    if (isRejected) return "tc-swatch tc-swatch--muted";
    if (track.whitelisted) return "tc-swatch tc-swatch--wl";
    switch (track.kind) {
      case "license_plate":
        return "tc-swatch tc-swatch--plate";
      case "face":
        return "tc-swatch tc-swatch--face";
      case "screen_pii":
      case "qr_code":
        return "tc-swatch tc-swatch--pii";
    }
  }

  function kindTitle(track: RedactionTrack): string {
    switch (track.kind) {
      case "license_plate":
        return "License Plate";
      case "face":
        return track.whitelisted ? "Creator Face" : "Bystander Face";
      case "screen_pii":
        return "Screen PII";
      case "qr_code":
        return "QR Code";
    }
  }

  return (
    <>
      <div class="tc-insp-header">
        <div class="tc-insp-header__title">
          <span>Privacy Shield</span>
          <span class="tc-insp-header__count tc-mono">{tracks().length}</span>
        </div>
        <div class="tc-flex-row tc-gap-1">
          <button aria-label="Toggle Manual Edit Mode to draw missed masks, relabel classes, adjust frame spans, or mark false positives"
            class={
              state.shieldManualEdit()
                ? "tc-btn tc-btn--sm tc-btn--active"
                : "tc-btn tc-btn--ghost tc-btn--sm"
            }
            aria-pressed={state.shieldManualEdit()}
            title="Toggle Manual Edit Mode to draw missed masks, relabel classes, adjust frame spans, or mark false positives"
            onClick={() => {
              const next = !state.shieldManualEdit();
              state.setShieldManualEdit(next);
              if (!next) {
                state.setDrawingMaskKind(null);
              }
            }}
          >
            <IconEdit />
            Manual
          </button>
          <button
            class="tc-btn tc-btn--sm"
            disabled={busy()}
            onClick={() => void onScan()}
          >
            {busy() ? "Scanning…" : "Detect"}
          </button>
        </div>
      </div>

      <Show when={state.shieldManualEdit()}>
        <ManualEditBanner
          hint="Draw missed masks on the video, drag/resize boxes, relabel classes, or mark false detections as Not PII."
          actions={
            <div class="tc-seg tc-w-full">
              <For each={MANUAL_MASK_KINDS}>
                {([kindOpt, label]) => (
                  <button
                    class={
                      state.drawingMaskKind() === kindOpt
                        ? "tc-seg__btn tc-seg__btn--active"
                        : "tc-seg__btn"
                    }
                    title={`Click then drag on video to draw a missing ${label} mask`}
                    onClick={() =>
                      state.setDrawingMaskKind(
                        state.drawingMaskKind() === kindOpt ? null : kindOpt
                      )
                    }
                  >
                    + {label}
                  </button>
                )}
              </For>
            </div>
          }
        />
      </Show>

      <div class="tc-insp-body">
        <div class="tc-insp-body--form">
          {/* 1. Detectors Group */}
          <div class="tc-group">
            <div class="tc-group__title">
              <span>Detectors</span>
              <span class="tc-group__sub">Local ONNX</span>
            </div>
            <div class="tc-group__card">
              <div class="tc-form-row">
                <div class="tc-form-row__label">
                  <span class="tc-swatch tc-swatch--plate" />
                  <span>License plates</span>
                  <span class="tc-form-row__sub tc-mono">{plateCount()}</span>
                </div>
                <button
                  class={
                    cfg().detect_plates
                      ? "tc-switch tc-switch--on"
                      : "tc-switch"
                  }
                  role="switch"
                  aria-checked={cfg().detect_plates}
                  onClick={() =>
                    updateShieldCfg((c) => ({
                      ...c,
                      detect_plates: !c.detect_plates,
                    }))
                  }
                />
              </div>

              <div class="tc-form-row">
                <div class="tc-form-row__label">
                  <span class="tc-swatch tc-swatch--face" />
                  <span>Faces</span>
                  <span class="tc-form-row__sub tc-mono">{faceCount()}</span>
                </div>
                <button
                  class={
                    cfg().detect_faces ? "tc-switch tc-switch--on" : "tc-switch"
                  }
                  role="switch"
                  aria-checked={cfg().detect_faces}
                  onClick={() =>
                    updateShieldCfg((c) => ({
                      ...c,
                      detect_faces: !c.detect_faces,
                    }))
                  }
                />
              </div>

              <div class="tc-form-row">
                <div class="tc-form-row__label">
                  <span class="tc-swatch tc-swatch--pii" />
                  <span>Screen PII</span>
                  <span class="tc-form-row__sub tc-mono">{piiCount()}</span>
                </div>
                <button
                  class={
                    cfg().detect_screen_pii
                      ? "tc-switch tc-switch--on"
                      : "tc-switch"
                  }
                  role="switch"
                  aria-checked={cfg().detect_screen_pii}
                  onClick={() =>
                    updateShieldCfg((c) => ({
                      ...c,
                      detect_screen_pii: !c.detect_screen_pii,
                    }))
                  }
                />
              </div>

              <div class="tc-form-row">
                <div class="tc-form-row__label">
                  <span class="tc-swatch tc-swatch--pii" />
                  <span>QR codes</span>
                  <span class="tc-form-row__sub tc-mono">{qrCount()}</span>
                </div>
                <button
                  class={
                    cfg().detect_qr ? "tc-switch tc-switch--on" : "tc-switch"
                  }
                  role="switch"
                  aria-checked={cfg().detect_qr}
                  onClick={() =>
                    updateShieldCfg((c) => ({
                      ...c,
                      detect_qr: !c.detect_qr,
                    }))
                  }
                />
              </div>
            </div>
          </div>

          {/* 2. Mask Style & Zero-Leak Padding Group */}
          <div class="tc-group">
            <div class="tc-group__title">
              <span>Redaction &amp; Zero-Leak</span>
              <span class="tc-group__sub">Live canvas + FFmpeg</span>
            </div>
            <div class="tc-group__card">
              <div class="tc-form-row tc-form-row--stack">
                <div class="tc-seg">
                  <For each={BLUR_STYLES}>
                    {([styleOpt, label]) => (
                      <button
                        class={
                          cfg().blur_style === styleOpt
                            ? "tc-seg__btn tc-seg__btn--active"
                            : "tc-seg__btn"
                        }
                        onClick={() =>
                          updateShieldCfg((c) => ({
                            ...c,
                            blur_style: styleOpt,
                          }))
                        }
                      >
                        {label}
                      </button>
                    )}
                  </For>
                </div>
              </div>

              <div class="tc-form-row">
                <span class="tc-form-row__label">Spatial box margin</span>
                <div class="tc-stepper">
                  <button
                    class="tc-stepper__btn"
                    aria-label="Decrease spatial box margin"
                    onClick={() =>
                      updateShieldCfg((c) => ({
                        ...c,
                        spatial_padding_ratio: Math.max(
                          0,
                          Number((c.spatial_padding_ratio - 0.05).toFixed(2))
                        ),
                      }))
                    }
                  >
                    −
                  </button>
                  <span class="tc-stepper__val tc-mono">
                    +{Math.round(cfg().spatial_padding_ratio * 100)}%
                  </span>
                  <button
                    class="tc-stepper__btn"
                    aria-label="Increase spatial box margin"
                    onClick={() =>
                      updateShieldCfg((c) => ({
                        ...c,
                        spatial_padding_ratio: Math.min(
                          0.3,
                          Number((c.spatial_padding_ratio + 0.05).toFixed(2))
                        ),
                      }))
                    }
                  >
                    +
                  </button>
                </div>
              </div>

              <div class="tc-form-row">
                <span class="tc-form-row__label">Temporal lead / trail</span>
                <div class="tc-stepper">
                  <button
                    class="tc-stepper__btn"
                    aria-label="Decrease temporal lead / trail frames"
                    onClick={() =>
                      updateShieldCfg((c) => ({
                        ...c,
                        temporal_padding_frames: Math.max(
                          0,
                          c.temporal_padding_frames - 1
                        ),
                      }))
                    }
                  >
                    −
                  </button>
                  <span class="tc-stepper__val tc-mono">
                    ±{cfg().temporal_padding_frames}f
                  </span>
                  <button
                    class="tc-stepper__btn"
                    aria-label="Increase temporal lead / trail frames"
                    onClick={() =>
                      updateShieldCfg((c) => ({
                        ...c,
                        temporal_padding_frames: Math.min(
                          15,
                          c.temporal_padding_frames + 1
                        ),
                      }))
                    }
                  >
                    +
                  </button>
                </div>
              </div>
            </div>
          </div>

          {/* 3. Creator Face Whitelist Group */}
          <div class="tc-group">
            <div class="tc-group__title">
              <span>Creator Face Whitelist</span>
              <span class="tc-group__sub tc-mono">
                {state.settings().enableFaceWhitelist
                  ? `${state.whitelistedFaces().length} enrolled`
                  : "Paused in Settings"}
              </span>
            </div>
            <div class="tc-group__card">
              <Show
                when={state.whitelistedFaces().length > 0}
                fallback={
                  <div class="tc-form-row">
                    <span class="tc-form-row__sub">
                      No creator faces enrolled. Select a face track and click
                      Keep Unblurred.
                    </span>
                  </div>
                }
              >
                <For each={state.whitelistedFaces()}>
                  {(face) => (
                    <div class="tc-form-row">
                      <div class="tc-form-row__label">
                        <span class="tc-swatch tc-swatch--wl" />
                        <span>{face.label}</span>
                        <span class="tc-form-row__sub tc-mono">
                          {face.embedding_dim}d SFace
                        </span>
                      </div>
                      <button
                        class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                        title={`Remove ${face.label} from Creator Face Whitelist`}
                        onClick={() => state.removeWhitelistedFace(face)}
                      >
                        <IconClose />
                      </button>
                    </div>
                  )}
                </For>
              </Show>
            </div>
          </div>

          {/* 4. Manual Mask Draw Toolbar + Tracked Objects Heading */}
          <div class="tc-group">
            <div class="tc-group__title">
              <span>Tracked Objects</span>
              <button
                class={
                  state.drawingMaskKind() !== null
                    ? "tc-btn tc-btn--sm tc-btn--active"
                    : "tc-btn tc-btn--sm"
                }
                title="Draw a manual redaction mask directly on the video"
                onClick={() =>
                  state.setDrawingMaskKind(
                    state.drawingMaskKind() !== null ? null : "screen_pii"
                  )
                }
              >
                <IconPlus />
                {state.drawingMaskKind() !== null ? "Drawing…" : "Draw Mask"}
              </button>
            </div>
            <Show when={state.drawingMaskKind() !== null}>
              <div class="tc-group__card">
                <div class="tc-form-row tc-form-row--stack">
                  <div class="tc-seg">
                    <For each={MANUAL_MASK_KINDS}>
                      {([kindOpt, label]) => (
                        <button
                          class={
                            state.drawingMaskKind() === kindOpt
                              ? "tc-seg__btn tc-seg__btn--active"
                              : "tc-seg__btn"
                          }
                          onClick={() => state.setDrawingMaskKind(kindOpt)}
                        >
                          {label}
                        </button>
                      )}
                    </For>
                  </div>
                  <div class="tc-flex-between">
                    <span class="tc-form-row__sub">
                      Drag on video to draw mask · Esc to cancel
                    </span>
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() => state.setDrawingMaskKind(null)}
                    >
                      Cancel
                    </button>
                  </div>
                </div>
              </div>
            </Show>
          </div>
        </div>

        {/* 4b. Bulk blur actions for the flagged tracks below */}
        <Show when={unblurredShieldCount() > 0 || blurredShieldCount() > 0}>
          <div class="tc-flex-row" style={{ "flex-wrap": "wrap", padding: "0 2px 8px" }}>
            <Show when={unblurredShieldCount() > 0}>
              <button
                aria-label="Switch the blur back on for every privacy track that is not blurred yet, in one undoable step"
                class="tc-filter-btn tc-filter-btn--warn"
                title="Some flagged tracks are playing unblurred — switch the blur back on for all of them at once (whitelisted faces and Not-PII dismissals stay untouched)"
                onClick={() => state.blurAllShieldTracks()}
              >
                Blur all ({unblurredShieldCount()})
              </button>
            </Show>
            <Show when={blurredShieldCount() > 0}>
              <button
                aria-label="Switch the blur off for every privacy track that is blurring now, in one undoable step"
                class="tc-filter-btn"
                title="Switch the blur off for every track blurring right now, in one undoable step (whitelisted faces and Not-PII dismissals stay untouched)"
                onClick={() => state.disarmAllShieldTracks()}
              >
                Disarm all ({blurredShieldCount()})
              </button>
            </Show>
          </div>
        </Show>

        {/* 5. Flat Track List Rows */}
        <div class="tc-insp-body--list">
          <Show
            when={tracks().length > 0}
            fallback={
              <EmptyState
                icon={<IconShield />}
                title="Nothing detected yet"
                hint="Run an on-device Privacy Shield scan to find faces, license plates, and screen PII, or draw a mask manually."
                action={
                  <button
                    class="tc-btn tc-btn--primary"
                    disabled={busy()}
                    onClick={() => void onScan()}
                  >
                    Detect Privacy Tracks
                  </button>
                }
              />
            }
          >
          <For each={tracks()}>
            {(track) => {
              const tid = track.track_id;
              const isSelected = () => state.selectedTrackId() === tid;
              const isRejected = () => state.trackVerdicts()[tid] === "not_pii";
              const firstMs = () =>
                track.keyframes[0]
                  ? frameToMs(track.keyframes[0].frame_index, fps())
                  : 0;
              const lastMs = () =>
                track.keyframes.length > 0
                  ? frameToMs(
                      track.keyframes[track.keyframes.length - 1].frame_index,
                      fps()
                    )
                  : firstMs();
              const confPct = () =>
                Math.round((track.keyframes[0]?.confidence ?? 0.9) * 100);
              const isBlurring = () =>
                track.enabled && !track.whitelisted && !isRejected();

              return (
                <div
                  class={isSelected() ? "tc-row tc-row--active" : "tc-row"}
                  onClick={() => {
                    state.setSelectedTrackId(tid);
                    state.seekMs(firstMs());
                  }}
                >
                  <div class="tc-track-row">
                    <div class="tc-track-row__top">
                      <div class="tc-track-row__title">
                        <span class={swatchClass(track, isRejected())} />
                        <span>
                          {kindTitle(track)} #{tid}
                        </span>
                        <span class="tc-manual-badge">
                          {state.manualTrackIds().has(tid) ? "Manual" : "AI"}
                        </span>
                        <span class="tc-track-row__meta tc-mono">
                          {confPct()}%
                        </span>
                      </div>
                      <span class="tc-track-row__meta tc-mono">
                        {formatSegTime(firstMs())} – {formatSegTime(lastMs())}
                      </span>
                    </div>

                    <Show when={isSelected()}>
                      <div
                        class="tc-track-row__controls"
                        style={{ "flex-wrap": "wrap" }}
                      >
                        <button
                          class={
                            isBlurring()
                              ? "tc-btn tc-btn--sm tc-btn--active"
                              : "tc-btn tc-btn--sm"
                          }
                          onClick={(e) => {
                            e.stopPropagation();
                            state.pushUndo("Toggle privacy track blur");
                            let nowEnabled = false;
                            state.setTracks((prev) =>
                              prev.map((t) => {
                                if (t.track_id === tid) {
                                  nowEnabled = !t.enabled;
                                  return {
                                    ...t,
                                    enabled: nowEnabled,
                                    whitelisted: nowEnabled
                                      ? false
                                      : t.whitelisted,
                                  };
                                }
                                return t;
                              })
                            );
                            if (nowEnabled) {
                              state.setTrackVerdicts((v) => {
                                const next = { ...v };
                                delete next[tid];
                                return next;
                              });
                            }
                          }}
                        >
                          {isBlurring() ? "Blurring" : "Enable blur"}
                        </button>

                        <Show when={track.kind === "face"}>
                          <button
                            class={
                              track.whitelisted
                                ? "tc-btn tc-btn--sm tc-btn--active"
                                : "tc-btn tc-btn--sm"
                            }
                            onClick={(e) => {
                              e.stopPropagation();
                              state.toggleFaceWhitelist(tid, "Host");
                            }}
                          >
                            {track.whitelisted ? "Whitelisted" : "Keep Unblurred"}
                          </button>
                        </Show>

                        <button
                          class={
                            isRejected()
                              ? "tc-btn tc-btn--sm tc-btn--danger"
                              : "tc-btn tc-btn--ghost tc-btn--sm"
                          }
                          onClick={(e) => {
                            e.stopPropagation();
                            state.markTrackNotPii(tid);
                          }}
                        >
                          {isRejected() ? "Restore" : "Not PII"}
                        </button>

                        <button
                          class="tc-btn tc-btn--ghost tc-btn--sm"
                          disabled={track.keyframes.length === 0}
                          title="Report this detection as a false positive: uploads a small cropped image of the flagged region (capped at 256px) to improve the detector. Requires opt-in model-improvement telemetry and a configured backend; NDA-private projects are always blocked."
                          onClick={(e) => {
                            e.stopPropagation();
                            void state.reportTrackFalsePositive(tid);
                          }}
                        >
                          Report FP
                        </button>

                        <button
                          class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                          title={`Delete Track #${tid}`}
                          onClick={(e) => {
                            e.stopPropagation();
                            state.pushUndo("Delete privacy track");
                            const wasManual = state.manualTrackIds().has(tid);
                            state.setTracks((prev) =>
                              prev.filter((t) => t.track_id !== tid)
                            );
                            state.setManualTrackIds((prev) => {
                              if (!prev.has(tid)) return prev;
                              const next = new Set(prev);
                              next.delete(tid);
                              return next;
                            });
                            state.setTrackVerdicts((v) => {
                              const next = { ...v };
                              delete next[tid];
                              return next;
                            });
                            if (state.selectedTrackId() === tid) {
                              state.setSelectedTrackId(null);
                            }
                            if (!wasManual) {
                              const firstKf = track.keyframes[0];
                              state.recordLabelCorrection({
                                feature: "vision_shield",
                                correction: "false_label",
                                machine_label: track.kind,
                                user_label: null,
                                machine_bbox: firstKf?.bbox ?? null,
                                machine_start_ms: firstMs(),
                                machine_end_ms: lastMs(),
                                model_version: state.visionModelVersionForKind(
                                  track.kind
                                ),
                                machine_confidence: firstKf?.confidence ?? null,
                              });
                            }
                            state.notify("info", `Deleted Track #${tid}`);
                          }}
                        >
                          <IconClose />
                        </button>
                      </div>

                      {/* Manual Label Reclassification & Frame Span Editor */}
                      <Show when={state.shieldManualEdit()}>
                        <div
                          class="tc-track-manual-section"
                          onClick={(e) => e.stopPropagation()}
                        >
                          <div class="tc-timing-field__label">Relabel Class</div>
                          <div class="tc-seg">
                            <For each={MANUAL_MASK_KINDS}>
                              {([kindOpt, label]) => (
                                <button
                                  class={
                                    track.kind === kindOpt
                                      ? "tc-seg__btn tc-seg__btn--active"
                                      : "tc-seg__btn"
                                  }
                                  onClick={() => {
                                    if (track.kind === kindOpt) return;
                                    const oldKind = track.kind;
                                    const firstKf = track.keyframes[0];
                                    state.pushUndo("Reclassify privacy track");
                                    state.setTracks((prev) =>
                                      prev.map((t) =>
                                        t.track_id === tid
                                          ? {
                                              ...t,
                                              kind: kindOpt,
                                              whitelisted:
                                                kindOpt === "face"
                                                  ? t.whitelisted
                                                  : false,
                                            }
                                          : t
                                      )
                                    );
                                    state.recordLabelCorrection({
                                      feature: "vision_shield",
                                      correction: "reclassified_label",
                                      machine_label: oldKind,
                                      user_label: kindOpt,
                                      machine_bbox: firstKf?.bbox ?? null,
                                      user_bbox: firstKf?.bbox ?? null,
                                      machine_start_ms: firstMs(),
                                      machine_end_ms: lastMs(),
                                      user_start_ms: firstMs(),
                                      user_end_ms: lastMs(),
                                      model_version:
                                        state.visionModelVersionForKind(oldKind),
                                      machine_confidence:
                                        firstKf?.confidence ?? null,
                                    });
                                    state.notify(
                                      "success",
                                      `Relabeled Track #${tid} to ${label}`
                                    );
                                  }}
                                >
                                  {label}
                                </button>
                              )}
                            </For>
                          </div>

                          <TrackTimingEditor
                            track={track}
                            fps={fps()}
                            durationMs={state.project().media.duration_ms}
                            currentMs={state.currentMs()}
                            onFocusField={() => state.setEditingText(true)}
                            onBlurField={() => state.setEditingText(false)}
                            onCommitRange={(nextStartMs, nextEndMs) => {
                              const prevStartMs = firstMs();
                              const prevEndMs = lastMs();
                              const nextStartF = msToFrame(nextStartMs, fps());
                              const nextEndF = msToFrame(nextEndMs, fps());
                              state.pushUndo("Retime privacy track");
                              state.setTracks((prev) =>
                                prev.map((t) =>
                                  t.track_id === tid
                                    ? adjustTrackFrameRange(
                                        t,
                                        nextStartF,
                                        nextEndF
                                      )
                                    : t
                                )
                              );
                              state.recordLabelCorrection({
                                feature: "vision_shield",
                                correction: "adjusted_bounds",
                                machine_label: track.kind,
                                user_label: track.kind,
                                machine_start_ms: prevStartMs,
                                machine_end_ms: prevEndMs,
                                user_start_ms: nextStartMs,
                                user_end_ms: nextEndMs,
                                model_version: state.visionModelVersionForKind(
                                  track.kind
                                ),
                                machine_confidence:
                                  track.keyframes[0]?.confidence ?? null,
                              });
                              state.notify(
                                "info",
                                `Updated Track #${tid} span (${formatSegTime(nextStartMs)} – ${formatSegTime(nextEndMs)})`
                              );
                            }}
                            onPinKeyframe={() => {
                              const curF = msToFrame(state.currentMs(), fps());
                              const interp = interpolateTrackAt(
                                track,
                                curF,
                                state.shieldCfg()
                              );
                              const box =
                                interp?.raw ??
                                track.keyframes[0]?.bbox ?? {
                                  x: 0.35,
                                  y: 0.35,
                                  w: 0.2,
                                  h: 0.2,
                                };
                              state.pushUndo("Add keyframe to privacy track");
                              state.setTracks((prev) =>
                                prev.map((t) => {
                                  if (t.track_id !== tid) return t;
                                  const existingIdx = t.keyframes.findIndex(
                                    (kf) => kf.frame_index === curF
                                  );
                                  if (existingIdx >= 0) return t;
                                  const nextKfs = [
                                    ...t.keyframes,
                                    {
                                      frame_index: curF,
                                      bbox: { ...box },
                                      confidence: 1.0,
                                    },
                                  ].sort(
                                    (a, b) => a.frame_index - b.frame_index
                                  );
                                  return { ...t, keyframes: nextKfs };
                                })
                              );
                              state.notify(
                                "info",
                                `Pinned keyframe at frame ${curF} for Track #${tid}`
                              );
                            }}
                          />
                        </div>
                      </Show>
                    </Show>
                  </div>
                </div>
              );
            }}
          </For>
          </Show>
        </div>
      </div>
    </>
  );
};
