import { For, Show, createEffect, createMemo, createSignal, type Component } from "solid-js";
import type {
  CutReason,
  CutSpan,
  RedactionKind,
  RedactionTrack,
  Transcript,
} from "../bindings";
import { commands, isTauriRuntime } from "../bridge";
import {
  formatSegTime,
  frameToMs,
  msToFrame,
  resolveSpokenPii,
  trackFrameBounds,
} from "../domainExt";
import { sampleSilences, useStudio } from "../state";
import {
  IconClose,
  IconEdit,
  IconFace,
  IconMagnet,
  IconMonitor,
  IconPlate,
  IconPlus,
  IconScissors,
  IconSubtitles,
  IconWave,
  IconZoomIn,
  IconZoomOut,
} from "./Icons";
import { FeedbackConsentPill } from "./ManualEditBanner";

function cutReasonLabel(reason: CutReason): string {
  switch (reason) {
    case "silence":
      return "Silence";
    case "repeated_take":
      return "Repeated Take";
    case "manual":
      return "Manual Cut";
  }
}

function normalizeTakeWords(text: string): string[] {
  return text
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s]+/gu, " ")
    .split(/\s+/)
    .filter((w) => w.length > 0);
}

function detectRepeatedTakesFallback(transcript: Transcript): CutSpan[] {
  const segs = transcript.segments;
  const spans: CutSpan[] = [];
  for (let i = 0; i + 1 < segs.length; i++) {
    const a = segs[i];
    const b = segs[i + 1];
    if (a.end_ms <= a.start_ms) continue;
    const wa = normalizeTakeWords(a.text);
    const wb = normalizeTakeWords(b.text);
    if (wa.length < 2 || wb.length < 2) continue;

    let prefixMatch = 0;
    const maxPrefix = Math.min(wa.length, wb.length, 4);
    while (prefixMatch < maxPrefix && wa[prefixMatch] === wb[prefixMatch]) {
      prefixMatch++;
    }
    const setB = new Set(wb);
    const overlap = wa.filter((w) => setB.has(w)).length / wa.length;
    if (prefixMatch >= 2 || overlap >= 0.6) {
      spans.push({
        start_ms: a.start_ms,
        end_ms: a.end_ms,
        reason: "repeated_take",
        enabled: true,
      });
    }
  }
  return spans;
}

function mergeCutSpans(
  existing: CutSpan[],
  incoming: CutSpan[],
  replaceReason: CutReason
): CutSpan[] {
  const kept = existing.filter((c) => c.reason !== replaceReason);
  return [...kept, ...incoming].sort((a, b) => a.start_ms - b.start_ms);
}

function totalCutSeconds(spans: CutSpan[]): number {
  const ms = spans
    .filter((c) => c.enabled && c.end_ms > c.start_ms)
    .reduce((acc, c) => acc + (c.end_ms - c.start_ms), 0);
  return ms / 1000;
}

export const Timeline: Component = () => {
  const state = useStudio();
  let canvasEl: HTMLDivElement | undefined;
  let dragging = false;

  const [newCutReason, setNewCutReason] = createSignal<CutReason>("silence");
  const [cutDrawDraft, setCutDrawDraft] = createSignal<{
    pointerId: number;
    anchorMs: number;
    curMs: number;
  } | null>(null);
  let cutResizeDrag: {
    pointerId: number;
    index: number;
    edge: "start" | "end";
    origStart: number;
    origEnd: number;
    undoPushed: boolean;
  } | null = null;

  const selectedCut = createMemo(() => {
    const idx = state.selectedCutIndex();
    if (idx === null) return null;
    const cut = state.cutSpans()[idx];
    return cut ? { cut, idx } : null;
  });

  const [cutStartDraft, setCutStartDraft] = createSignal("");
  const [cutEndDraft, setCutEndDraft] = createSignal("");
  let editingCutStart = false;
  let editingCutEnd = false;

  createEffect(() => {
    const sel = selectedCut();
    if (!sel) return;
    if (!editingCutStart) setCutStartDraft((sel.cut.start_ms / 1000).toFixed(2));
    if (!editingCutEnd) setCutEndDraft((sel.cut.end_ms / 1000).toFixed(2));
  });

  function cutModelVersionForReason(reason: CutReason): string {
    switch (reason) {
      case "silence":
        return "silero-vad-v5";
      case "repeated_take":
        return "repeated-take-v1";
      case "manual":
        return "manual";
    }
  }

  function clientXToTimelineMs(clientX: number): number {
    if (!canvasEl) return 0;
    const rect = canvasEl.getBoundingClientRect();
    if (rect.width <= 0) return 0;
    const x = Math.max(0, Math.min(rect.width, clientX - rect.left));
    const rawMs = Math.round(x / pxPerMs());
    const clamped = Math.max(0, Math.min(durMs(), rawMs));
    return state.timelineSnap()
      ? Math.round(clamped / Math.max(1, 1000 / fps())) * Math.max(1, 1000 / fps())
      : clamped;
  }

  function addManualCutRange(startMs: number, endMs: number, reason: CutReason): void {
    const dur = durMs();
    const s = Math.max(0, Math.min(dur, Math.round(Math.min(startMs, endMs))));
    const e = Math.max(s + 150, Math.min(dur, Math.round(Math.max(startMs, endMs))));
    if (e <= s) return;
    const added: CutSpan = { start_ms: s, end_ms: e, reason, enabled: true };
    state.pushUndo();
    let newIndex = 0;
    state.setCutSpans((prev) => {
      const next = [...prev, added].sort((a, b) => a.start_ms - b.start_ms);
      newIndex = next.findIndex(
        (c) => c.start_ms === added.start_ms && c.end_ms === added.end_ms && c.reason === added.reason
      );
      return next;
    });
    state.setSelectedCutIndex(newIndex >= 0 ? newIndex : null);
    state.recordLabelCorrection({
      feature: "auto_cut",
      correction: "missing_label",
      machine_label: null,
      user_label: reason,
      user_start_ms: s,
      user_end_ms: e,
      model_version: cutModelVersionForReason(reason),
    });
    state.notify(
      "success",
      `Added missed ${cutReasonLabel(reason)} cut (${formatSegTime(s)} – ${formatSegTime(e)})`
    );
  }

  function commitSelectedCutTimes(): void {
    const sel = selectedCut();
    if (!sel) return;
    const sSec = Number.parseFloat(cutStartDraft().trim());
    const eSec = Number.parseFloat(cutEndDraft().trim());
    if (!Number.isFinite(sSec) || !Number.isFinite(eSec) || sSec < 0 || eSec <= sSec) {
      setCutStartDraft((sel.cut.start_ms / 1000).toFixed(2));
      setCutEndDraft((sel.cut.end_ms / 1000).toFixed(2));
      return;
    }
    const nextStart = Math.max(0, Math.min(durMs(), Math.round(sSec * 1000)));
    const nextEnd = Math.max(nextStart + 100, Math.min(durMs(), Math.round(eSec * 1000)));
    if (nextStart === sel.cut.start_ms && nextEnd === sel.cut.end_ms) return;
    const orig = sel.cut;
    state.pushUndo();
    state.setCutSpans((prev) =>
      prev
        .map((c, j) =>
          j === sel.idx ? { ...c, start_ms: nextStart, end_ms: nextEnd } : c
        )
        .sort((a, b) => a.start_ms - b.start_ms)
    );
    state.recordLabelCorrection({
      feature: "auto_cut",
      correction: "adjusted_bounds",
      machine_label: orig.reason,
      user_label: orig.reason,
      machine_start_ms: orig.start_ms,
      machine_end_ms: orig.end_ms,
      user_start_ms: nextStart,
      user_end_ms: nextEnd,
      model_version: cutModelVersionForReason(orig.reason),
    });
  }

  function removeCutSpan(idx: number, markFalse: boolean): void {
    const target = state.cutSpans()[idx];
    if (!target) return;
    state.pushUndo();
    state.setCutSpans((prev) => prev.filter((_, j) => j !== idx));
    state.setSelectedCutIndex(null);
    if (markFalse && target.reason !== "manual") {
      state.recordLabelCorrection({
        feature: "auto_cut",
        correction: "false_label",
        machine_label: target.reason,
        user_label: null,
        machine_start_ms: target.start_ms,
        machine_end_ms: target.end_ms,
        model_version: cutModelVersionForReason(target.reason),
      });
    }
    state.notify(
      "info",
      markFalse && target.reason !== "manual"
        ? `Removed false ${cutReasonLabel(target.reason)} cut`
        : "Removed cut span"
    );
  }

  const durMs = () => Math.max(1, state.project().media.duration_ms);
  const fps = () => Math.max(1, state.project().media.fps);
  const totalFrames = () => Math.max(1, msToFrame(durMs(), fps()));
  const pxPerSec = () => state.timelineZoom();
  const pxPerMs = () => pxPerSec() / 1000;
  const contentWidthPx = () => Math.max(600, durMs() * pxPerMs());
  const playheadPx = () =>
    Math.max(0, Math.min(contentWidthPx(), state.currentMs() * pxPerMs()));

  const silences = createMemo(() => {
    const segs = state.transcript().segments;
    const out: [number, number][] = [];
    let cursor = 0;
    for (const seg of segs) {
      if (seg.start_ms > cursor + 250) {
        out.push([cursor, seg.start_ms]);
      }
      cursor = Math.max(cursor, seg.end_ms);
    }
    if (durMs() > cursor + 250) {
      out.push([cursor, durMs()]);
    }
    return out;
  });

  const ticks = createMemo(() => {
    const z = pxPerSec();
    const majorStep = z >= 140 ? 1_000 : z >= 65 ? 2_000 : 5_000;
    const minorStep = majorStep / 2;
    const major: number[] = [];
    const minor: number[] = [];
    const total = durMs();
    for (let t = 0; t <= total; t += majorStep) {
      major.push(t);
      if (t + minorStep < total) {
        minor.push(t + minorStep);
      }
    }
    return { major, minor };
  });

  // Mirrored SVG waveform path: real peaks from extract_waveform when available, realistic demo fallback otherwise
  const wavPath = createMemo(() => {
    const realPeaks = state.waveformPeaks();
    const segs = state.transcript().segments;
    const total = durMs();

    const samples =
      realPeaks && realPeaks.length > 1 ? realPeaks.length - 1 : 140;
    const topPts: string[] = [];
    const botPts: string[] = [];

    for (let i = 0; i <= samples; i++) {
      const ratio = i / samples;
      const x = ratio * 1000;
      let amp: number;
      if (realPeaks && realPeaks.length > 1) {
        const peak = Math.max(0, Math.min(1, realPeaks[i] ?? 0));
        amp = 2 + peak * 42;
      } else {
        const tMs = Math.round(ratio * total);
        const inSpeech = segs.some((s) => tMs >= s.start_ms && tMs <= s.end_ms);
        amp = inSpeech
          ? 10 + ((i * 37 + 13) % 24)
          : 2 + ((i * 19 + 5) % 4);
      }
      topPts.push(`${x.toFixed(1)},${(50 - amp).toFixed(1)}`);
      botPts.push(`${x.toFixed(1)},${(50 + amp).toFixed(1)}`);
    }
    botPts.reverse();
    return `M ${topPts.join(" L ")} L ${botPts.join(" L ")} Z`;
  });

  function scrubAtClientX(clientX: number): void {
    if (!canvasEl) return;
    const rect = canvasEl.getBoundingClientRect();
    if (rect.width <= 0) return;
    const x = Math.max(0, Math.min(rect.width, clientX - rect.left));
    const rawMs = Math.round(x / pxPerMs());
    const target = state.timelineSnap()
      ? Math.round(rawMs / Math.max(1, 1000 / fps())) * Math.max(1, 1000 / fps())
      : rawMs;
    state.seekMs(target);
  }

  const busy = () => state.busyJob() !== null;
  const enabledCutCount = createMemo(
    () => state.cutSpans().filter((c) => c.enabled).length
  );
  const enabledCutSec = createMemo(() => totalCutSeconds(state.cutSpans()));

  function deriveSilencesFromTranscript(minMs = 400): CutSpan[] {
    const segs = state.transcript().segments;
    const out: CutSpan[] = [];
    let cursor = 0;
    for (const seg of segs) {
      if (seg.start_ms - cursor >= minMs) {
        out.push({
          start_ms: cursor,
          end_ms: seg.start_ms,
          reason: "silence",
          enabled: true,
        });
      }
      cursor = Math.max(cursor, seg.end_ms);
    }
    if (durMs() - cursor >= minMs) {
      out.push({
        start_ms: cursor,
        end_ms: durMs(),
        reason: "silence",
        enabled: true,
      });
    }
    return out;
  }

  async function onDetectSilences(): Promise<void> {
    state.setBusyJob("Detect Silences");
    try {
      let detected: CutSpan[];
      if (isTauriRuntime() && !state.isDemoMedia()) {
        detected = await commands.detectSilencesLocal(
          state.project().media,
          400
        );
      } else if (state.isDemoMedia()) {
        detected = sampleSilences();
      } else {
        detected = deriveSilencesFromTranscript(400);
      }
      if (detected.length === 0) {
        state.notify("info", "No silence spans >= 0.4s detected");
        return;
      }
      state.pushUndo();
      const merged = mergeCutSpans(state.cutSpans(), detected, "silence");
      state.setCutSpans(merged);
      const savedSec = totalCutSeconds(detected);
      state.notify(
        "success",
        `Detected ${detected.length} silence span(s) (${savedSec.toFixed(1)}s saved)`
      );
    } catch (e) {
      state.notify("error", `Silence detection failed: ${String(e)}`);
    } finally {
      state.clearBusyJob();
    }
  }

  async function onDetectBadTakes(): Promise<void> {
    const tr = state.transcript();
    if (tr.segments.length < 2) return;
    state.setBusyJob("Detect Bad Takes");
    try {
      const detected = isTauriRuntime()
        ? await commands.detectRepeatedTakesLocal(tr)
        : detectRepeatedTakesFallback(tr);
      if (detected.length === 0) {
        state.notify("info", "No repeated takes detected in transcript");
        return;
      }
      state.pushUndo();
      const merged = mergeCutSpans(
        state.cutSpans(),
        detected,
        "repeated_take"
      );
      state.setCutSpans(merged);
      const savedSec = totalCutSeconds(detected);
      state.notify(
        "success",
        `Detected ${detected.length} repeated take(s) (${savedSec.toFixed(1)}s saved)`
      );
    } catch (e) {
      state.notify("error", `Bad take detection failed: ${String(e)}`);
    } finally {
      state.clearBusyJob();
    }
  }

  function onClearCuts(): void {
    if (state.cutSpans().length === 0) return;
    state.pushUndo();
    state.setCutSpans([]);
    state.setSelectedCutIndex(null);
    state.setSkipCutsOnPlayback(false);
    state.notify("info", "Cleared Smart Auto-Cut spans");
  }

  const plateTracks = createMemo(() =>
    state.tracks().filter((t) => t.kind === "license_plate")
  );
  const faceTracks = createMemo(() =>
    state.tracks().filter((t) => t.kind === "face")
  );
  const piiTracks = createMemo(() =>
    state
      .tracks()
      .filter((t) => t.kind === "screen_pii" || t.kind === "qr_code")
  );

  function renderRedactionLane(
    laneTracks: () => RedactionTrack[],
    altBg: boolean
  ) {
    return (
      <div
        class={
          altBg
            ? "tc-tl-lane tc-tl-lane--alt tc-tl-lane--red"
            : "tc-tl-lane tc-tl-lane--red"
        }
      >
        <For each={laneTracks()}>
          {(track) => {
            const bounds = () =>
              trackFrameBounds(track, state.shieldCfg(), totalFrames());
            return (
              <Show when={bounds()}>
                {(b) => {
                  const sMs = () => frameToMs(b()[0], fps());
                  const eMs = () => Math.max(sMs() + 150, frameToMs(b()[1], fps()));
                  const psMs = () => frameToMs(b()[2], fps());
                  const peMs = () => Math.max(eMs(), frameToMs(b()[3], fps()));

                  const padLeft = () => psMs() * pxPerMs();
                  const padWidth = () =>
                    Math.max(16, (peMs() - psMs()) * pxPerMs());
                  const left = () => sMs() * pxPerMs();
                  const width = () => Math.max(20, (eMs() - sMs()) * pxPerMs());

                  const isRejected = () =>
                    state.trackVerdicts()[track.track_id] === "not_pii";
                  const isSelected = () =>
                    state.selectedTrackId() === track.track_id;

                  const kindClass = (k: RedactionKind): [string, string] => {
                    switch (k) {
                      case "license_plate":
                        return [
                          "tc-tl-rbar tc-tl-rbar--plate",
                          "tc-tl-rbar-pad tc-tl-rbar-pad--plate",
                        ];
                      case "face":
                        return [
                          "tc-tl-rbar tc-tl-rbar--face",
                          "tc-tl-rbar-pad tc-tl-rbar-pad--face",
                        ];
                      case "screen_pii":
                      case "qr_code":
                        return [
                          "tc-tl-rbar tc-tl-rbar--pii",
                          "tc-tl-rbar-pad tc-tl-rbar-pad--pii",
                        ];
                    }
                  };

                  const classes = () => {
                    if (isRejected()) {
                      return ["tc-tl-rbar tc-tl-rbar--rejected", ""];
                    }
                    if (track.whitelisted) {
                      return ["tc-tl-rbar tc-tl-rbar--whitelist", ""];
                    }
                    return kindClass(track.kind);
                  };

                  const label = () => {
                    if (track.whitelisted) return `Creator #${track.track_id}`;
                    if (isRejected()) return `Not PII #${track.track_id}`;
                    return `#${track.track_id}`;
                  };

                  return (
                    <>
                      <Show
                        when={
                          state.shieldCfg().temporal_padding_frames > 0 &&
                          classes()[1] !== ""
                        }
                      >
                        <div
                          class={classes()[1]}
                          style={{
                            left: `${padLeft().toFixed(1)}px`,
                            width: `${padWidth().toFixed(1)}px`,
                          }}
                        />
                      </Show>
                      <div
                        class={
                          isSelected()
                            ? `${classes()[0]} tc-tl-rbar--selected`
                            : classes()[0]
                        }
                        style={{
                          left: `${left().toFixed(1)}px`,
                          width: `${width().toFixed(1)}px`,
                        }}
                        onPointerDown={(e) => e.stopPropagation()}
                        onClick={(e) => {
                          e.stopPropagation();
                          state.setSelectedTrackId(track.track_id);
                          state.seekMs(sMs());
                          state.setMode("shield");
                        }}
                      >
                        {label()}
                      </div>
                    </>
                  );
                }}
              </Show>
            );
          }}
        </For>
      </div>
    );
  }

  return (
    <section class="tc-timeline">
      {/* Slim NLE Timeline Toolbar */}
      <div class="tc-tl-topbar">
        <div class="tc-tl-topbar__group">
          <button
            class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
            title="Zoom out (Ctrl/⌘+-)"
            onClick={() =>
              state.setTimelineZoom(Math.max(32, state.timelineZoom() - 20))
            }
          >
            <IconZoomOut />
          </button>
          <input
            class="tc-zoom-slider"
            type="range"
            min="32"
            max="240"
            step="4"
            value={Math.round(pxPerSec())}
            title={`Timeline zoom (${Math.round(pxPerSec())} px/s)`}
            onInput={(e) => {
              const v = Number(e.currentTarget.value);
              if (!Number.isNaN(v)) {
                state.setTimelineZoom(Math.max(32, Math.min(240, v)));
              }
            }}
          />
          <button
            class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
            title="Zoom in (Ctrl/⌘++)"
            onClick={() =>
              state.setTimelineZoom(Math.min(240, state.timelineZoom() + 20))
            }
          >
            <IconZoomIn />
          </button>
          <span class="tc-sep-v" />
          <button
            class={
              state.timelineSnap()
                ? "tc-btn tc-btn--sm tc-btn--active"
                : "tc-btn tc-btn--ghost tc-btn--sm"
            }
            title="Toggle frame-snapped scrubbing"
            aria-pressed={state.timelineSnap()}
            onClick={() => state.setTimelineSnap(!state.timelineSnap())}
          >
            <IconMagnet />
            Snap
          </button>
        </div>

        <div class="tc-tl-topbar__group">
          <button
            class={
              state.autoCutManualEdit()
                ? "tc-btn tc-btn--sm tc-btn--active"
                : "tc-btn tc-btn--ghost tc-btn--sm"
            }
            aria-pressed={state.autoCutManualEdit()}
            title="Toggle Manual Edit Mode for Smart Auto-Cut: add missed silence/take cuts, resize bounds, or dismiss false cuts"
            onClick={() => {
              const next = !state.autoCutManualEdit();
              state.setAutoCutManualEdit(next);
              if (!next) {
                state.setSelectedCutIndex(null);
                setCutDrawDraft(null);
              }
            }}
          >
            <IconEdit />
            Manual Cuts
          </button>

          <button
            class="tc-btn tc-btn--ghost tc-btn--sm"
            disabled={busy()}
            title="Detect silence spans (>= 400ms) with local Silero VAD"
            onClick={() => void onDetectSilences()}
          >
            <IconScissors />
            Detect Silences
          </button>

          <Show when={state.transcript().segments.length >= 2}>
            <button
              class="tc-btn tc-btn--ghost tc-btn--sm"
              disabled={busy()}
              title="Detect repeated / false-start takes from transcript"
              onClick={() => void onDetectBadTakes()}
            >
              Bad Takes
            </button>
          </Show>

          <Show when={state.cutSpans().length > 0}>
            <span class="tc-sep-v" />
            <button
              class={
                state.skipCutsOnPlayback()
                  ? "tc-btn tc-btn--sm tc-btn--active"
                  : "tc-btn tc-btn--ghost tc-btn--sm"
              }
              title="Automatically jump over enabled cut regions during playback"
              aria-pressed={state.skipCutsOnPlayback()}
              onClick={() =>
                state.setSkipCutsOnPlayback(!state.skipCutsOnPlayback())
              }
            >
              Skip Cuts ({enabledCutCount()} · {enabledCutSec().toFixed(1)}s)
            </button>
            <button
              class="tc-btn tc-btn--ghost tc-btn--sm"
              title="Clear all Smart Auto-Cut spans (undoable)"
              onClick={() => onClearCuts()}
            >
              <IconClose />
              Clear Cuts
            </button>
          </Show>
        </div>
      </div>

      {/* Smart Auto-Cut Manual Edit Mode Strip */}
      <Show when={state.autoCutManualEdit()}>
        <div class="tc-cut-bar">
          <div class="tc-cut-bar__group">
            <span class="tc-manual-bar__label">
              <IconEdit />
              <span>Auto-Cut Manual</span>
            </span>
            <select
              class="tc-select"
              aria-label="New Cut Reason"
              value={newCutReason()}
              onFocus={() => state.setEditingText(true)}
              onBlur={() => state.setEditingText(false)}
              onChange={(e) =>
                setNewCutReason(e.currentTarget.value as CutReason)
              }
            >
              <option value="silence">Missed Silence</option>
              <option value="repeated_take">Missed Bad Take</option>
              <option value="manual">Manual Cut</option>
            </select>
            <button
              class="tc-btn tc-btn--sm"
              title="Add a 1.0s cut span starting at the playhead (or drag directly on the Audio lane)"
              onClick={() => {
                const start = Math.round(state.currentMs());
                addManualCutRange(start, start + 1_000, newCutReason());
              }}
            >
              <IconPlus />
              Add Cut
            </button>
            <Show
              when={selectedCut()}
              fallback={
                <span class="tc-muted tc-cut-bar__hint">
                  Drag on Audio lane to paint a missed cut · click a cut to edit or dismiss
                </span>
              }
            >
              {(sel) => (
                <>
                  <span class="tc-sep-v" />
                  <label class="tc-cut-bar__field">
                    <span>In</span>
                    <input
                      type="number"
                      step="0.1"
                      min="0"
                      class="tc-input tc-timing-input tc-mono"
                      value={cutStartDraft()}
                      onFocus={() => {
                        editingCutStart = true;
                        state.setEditingText(true);
                      }}
                      onInput={(e) => setCutStartDraft(e.currentTarget.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" && !e.isComposing)
                          e.currentTarget.blur();
                      }}
                      onBlur={() => {
                        editingCutStart = false;
                        commitSelectedCutTimes();
                        state.setEditingText(false);
                      }}
                    />
                  </label>
                  <label class="tc-cut-bar__field">
                    <span>Out</span>
                    <input
                      type="number"
                      step="0.1"
                      min="0"
                      class="tc-input tc-timing-input tc-mono"
                      value={cutEndDraft()}
                      onFocus={() => {
                        editingCutEnd = true;
                        state.setEditingText(true);
                      }}
                      onInput={(e) => setCutEndDraft(e.currentTarget.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" && !e.isComposing)
                          e.currentTarget.blur();
                      }}
                      onBlur={() => {
                        editingCutEnd = false;
                        commitSelectedCutTimes();
                        state.setEditingText(false);
                      }}
                    />
                  </label>
                  <select
                    class="tc-select"
                    aria-label="Selected Cut Label"
                    value={sel().cut.reason}
                    onFocus={() => state.setEditingText(true)}
                    onBlur={() => state.setEditingText(false)}
                    onChange={(e) => {
                      const nextReason = e.currentTarget.value as CutReason;
                      const prevCut = sel().cut;
                      if (nextReason === prevCut.reason) return;
                      state.pushUndo();
                      state.setCutSpans((prev) =>
                        prev.map((c, j) =>
                          j === sel().idx ? { ...c, reason: nextReason } : c
                        )
                      );
                      state.recordLabelCorrection({
                        feature: "auto_cut",
                        correction: "reclassified_label",
                        machine_label: prevCut.reason,
                        user_label: nextReason,
                        machine_start_ms: prevCut.start_ms,
                        machine_end_ms: prevCut.end_ms,
                        user_start_ms: prevCut.start_ms,
                        user_end_ms: prevCut.end_ms,
                        model_version: cutModelVersionForReason(prevCut.reason),
                      });
                    }}
                  >
                    <option value="silence">Silence</option>
                    <option value="repeated_take">Repeated Take</option>
                    <option value="manual">Manual</option>
                  </select>
                  <button
                    class="tc-btn tc-btn--ghost tc-btn--sm"
                    onClick={() => {
                      const prevCut = sel().cut;
                      const nextEnabled = !prevCut.enabled;
                      state.pushUndo();
                      state.setCutSpans((prev) =>
                        prev.map((c, j) =>
                          j === sel().idx ? { ...c, enabled: nextEnabled } : c
                        )
                      );
                      if (!nextEnabled && prevCut.reason !== "manual") {
                        state.recordLabelCorrection({
                          feature: "auto_cut",
                          correction: "false_label",
                          machine_label: prevCut.reason,
                          user_label: null,
                          machine_start_ms: prevCut.start_ms,
                          machine_end_ms: prevCut.end_ms,
                          model_version: cutModelVersionForReason(prevCut.reason),
                        });
                      }
                    }}
                  >
                    {sel().cut.enabled ? "Disable" : "Enable"}
                  </button>
                  <button
                    class="tc-btn tc-btn--danger tc-btn--sm"
                    title="Mark as false cut and remove"
                    onClick={() => removeCutSpan(sel().idx, true)}
                  >
                    False Cut
                  </button>
                </>
              )}
            </Show>
          </div>

          <FeedbackConsentPill />
        </div>
      </Show>

      <div class="tc-tl-body">
        {/* Fixed 156px Track Headers */}
        <div class="tc-tl-headers">
          <div class="tc-tl-header-cell tc-tl-header-cell--ruler tc-mono">
            Timecode
          </div>
          <div class="tc-tl-header-cell tc-tl-header-cell--sub">
            <span class="tc-tl-swatch tc-tl-swatch--sub" />
            <IconSubtitles />
            <span class="tc-tl-header-name">Subtitles</span>
            <span class="tc-tl-header-count tc-mono">
              {state.transcript().segments.length}
            </span>
          </div>
          <div class="tc-tl-header-cell tc-tl-header-cell--wav">
            <span class="tc-tl-swatch tc-tl-swatch--wav" />
            <IconWave />
            <span class="tc-tl-header-name">Audio</span>
          </div>
          <div class="tc-tl-header-cell tc-tl-header-cell--red">
            <span class="tc-tl-swatch tc-tl-swatch--plate" />
            <IconPlate />
            <span class="tc-tl-header-name">Plates</span>
            <span class="tc-tl-header-count tc-mono">{plateTracks().length}</span>
          </div>
          <div class="tc-tl-header-cell tc-tl-header-cell--red">
            <span class="tc-tl-swatch tc-tl-swatch--face" />
            <IconFace />
            <span class="tc-tl-header-name">Faces</span>
            <span class="tc-tl-header-count tc-mono">{faceTracks().length}</span>
          </div>
          <div class="tc-tl-header-cell tc-tl-header-cell--red">
            <span class="tc-tl-swatch tc-tl-swatch--pii" />
            <IconMonitor />
            <span class="tc-tl-header-name">Screen PII</span>
            <span class="tc-tl-header-count tc-mono">{piiTracks().length}</span>
          </div>
        </div>

        {/* Scrollable Multi-Track Canvas with Drag Scrubbing */}
        <div class="tc-tl-scroll">
          <div
            ref={canvasEl}
            id="tc-timeline-canvas"
            class="tc-tl-canvas"
            style={{ width: `${Math.round(contentWidthPx())}px` }}
            onPointerDown={(e) => {
              if (e.button !== 0) return;
              dragging = true;
              e.currentTarget.setPointerCapture(e.pointerId);
              scrubAtClientX(e.clientX);
            }}
            onPointerMove={(e) => {
              if (dragging) {
                scrubAtClientX(e.clientX);
              }
            }}
            onPointerUp={(e) => {
              if (dragging) {
                dragging = false;
                if (e.currentTarget.hasPointerCapture(e.pointerId)) {
                  e.currentTarget.releasePointerCapture(e.pointerId);
                }
              }
            }}
            onPointerCancel={() => {
              dragging = false;
            }}
            onLostPointerCapture={() => {
              dragging = false;
            }}
          >
            {/* 1. Zoom-Adaptive Ruler */}
            <div class="tc-tl-ruler">
              <For each={ticks().major}>
                {(tickMs) => (
                  <div
                    class="tc-tl-tick tc-mono"
                    style={{ left: `${(tickMs * pxPerMs()).toFixed(1)}px` }}
                  >
                    {formatSegTime(tickMs)}
                  </div>
                )}
              </For>
              <For each={ticks().minor}>
                {(tickMs) => (
                  <div
                    class="tc-tl-tick tc-tl-tick--minor"
                    style={{ left: `${(tickMs * pxPerMs()).toFixed(1)}px` }}
                  />
                )}
              </For>
            </div>

            {/* 2. Subtitle Lane */}
            <div class="tc-tl-lane tc-tl-lane--sub">
              <For each={state.transcript().segments}>
                {(seg) => {
                  const left = () => seg.start_ms * pxPerMs();
                  const width = () =>
                    Math.max(16, (seg.end_ms - seg.start_ms) * pxPerMs());
                  const isActive = () =>
                    state.selectedSegmentId() === seg.id ||
                    (state.currentMs() >= seg.start_ms &&
                      state.currentMs() <= seg.end_ms);
                  return (
                    <div
                      class={
                        isActive()
                          ? "tc-tl-sub-clip tc-tl-sub-clip--active"
                          : "tc-tl-sub-clip"
                      }
                      style={{
                        left: `${left().toFixed(1)}px`,
                        width: `${width().toFixed(1)}px`,
                      }}
                      title={seg.text}
                      onPointerDown={(e) => e.stopPropagation()}
                      onClick={(e) => {
                        e.stopPropagation();
                        state.setSelectedSegmentId(seg.id);
                        state.seekMs(seg.start_ms);
                        state.setMode("subtitles");
                      }}
                    >
                      {seg.text}
                    </div>
                  );
                }}
              </For>
            </div>

            {/* 3. Audio Waveform + Interactive Cut Spans / Silence Hints + Spoken PII Pins */}
            <div
              class={
                state.autoCutManualEdit()
                  ? "tc-tl-lane tc-tl-lane--alt tc-tl-lane--wav tc-tl-lane--cut-draw"
                  : "tc-tl-lane tc-tl-lane--alt tc-tl-lane--wav"
              }
              onPointerDown={(e) => {
                if (!state.autoCutManualEdit() || e.button !== 0) return;
                e.stopPropagation();
                const ms = clientXToTimelineMs(e.clientX);
                setCutDrawDraft({
                  pointerId: e.pointerId,
                  anchorMs: ms,
                  curMs: ms,
                });
                e.currentTarget.setPointerCapture(e.pointerId);
              }}
              onPointerMove={(e) => {
                const draft = cutDrawDraft();
                if (draft && draft.pointerId === e.pointerId) {
                  e.stopPropagation();
                  setCutDrawDraft({
                    ...draft,
                    curMs: clientXToTimelineMs(e.clientX),
                  });
                }
                if (cutResizeDrag && cutResizeDrag.pointerId === e.pointerId) {
                  e.stopPropagation();
                  const drag = cutResizeDrag;
                  const ms = clientXToTimelineMs(e.clientX);
                  if (!drag.undoPushed) {
                    state.pushUndo();
                    drag.undoPushed = true;
                  }
                  state.setCutSpans((prev) =>
                    prev.map((c, j) => {
                      if (j !== drag.index) return c;
                      if (drag.edge === "start") {
                        return {
                          ...c,
                          start_ms: Math.max(0, Math.min(c.end_ms - 150, ms)),
                        };
                      }
                      return {
                        ...c,
                        end_ms: Math.min(durMs(), Math.max(c.start_ms + 150, ms)),
                      };
                    })
                  );
                }
              }}
              onPointerUp={(e) => {
                const draft = cutDrawDraft();
                if (draft && draft.pointerId === e.pointerId) {
                  e.stopPropagation();
                  setCutDrawDraft(null);
                  if (e.currentTarget.hasPointerCapture(e.pointerId)) {
                    e.currentTarget.releasePointerCapture(e.pointerId);
                  }
                  const spanMs = Math.abs(draft.curMs - draft.anchorMs);
                  if (spanMs >= 150) {
                    addManualCutRange(draft.anchorMs, draft.curMs, newCutReason());
                  } else {
                    state.setSelectedCutIndex(null);
                    state.seekMs(draft.anchorMs);
                  }
                }
                if (cutResizeDrag && cutResizeDrag.pointerId === e.pointerId) {
                  e.stopPropagation();
                  const drag = cutResizeDrag;
                  cutResizeDrag = null;
                  if (e.currentTarget.hasPointerCapture(e.pointerId)) {
                    e.currentTarget.releasePointerCapture(e.pointerId);
                  }
                  if (drag.undoPushed) {
                    const updated = state.cutSpans()[drag.index];
                    if (updated) {
                      state.recordLabelCorrection({
                        feature: "auto_cut",
                        correction: "adjusted_bounds",
                        machine_label: updated.reason,
                        user_label: updated.reason,
                        machine_start_ms: drag.origStart,
                        machine_end_ms: drag.origEnd,
                        user_start_ms: updated.start_ms,
                        user_end_ms: updated.end_ms,
                        model_version: cutModelVersionForReason(updated.reason),
                      });
                    }
                  }
                }
              }}
              onPointerCancel={() => {
                setCutDrawDraft(null);
                cutResizeDrag = null;
              }}
            >
              <svg
                class="tc-tl-wav-svg"
                style={{ width: `${(durMs() * pxPerMs()).toFixed(1)}px` }}
                viewBox="0 0 1000 100"
                preserveAspectRatio="none"
              >
                <path d={wavPath()} fill="currentColor" />
              </svg>
              <Show
                when={state.cutSpans().length > 0}
                fallback={
                  <For each={silences()}>
                    {([sStart, sEnd]) => (
                      <div
                        class="tc-tl-silence"
                        style={{
                          left: `${(sStart * pxPerMs()).toFixed(1)}px`,
                          width: `${((sEnd - sStart) * pxPerMs()).toFixed(1)}px`,
                        }}
                        title="Silence span"
                      />
                    )}
                  </For>
                }
              >
                <For each={state.cutSpans()}>
                  {(cut, idx) => {
                    const leftPx = () => cut.start_ms * pxPerMs();
                    const widthPx = () =>
                      Math.max(8, (cut.end_ms - cut.start_ms) * pxPerMs());
                    const durSec = () =>
                      Math.max(0, (cut.end_ms - cut.start_ms) / 1000).toFixed(2);
                    const reasonText = () => cutReasonLabel(cut.reason);
                    const cutStyle = () => {
                      const base = {
                        position: "absolute" as const,
                        left: `${leftPx().toFixed(1)}px`,
                        width: `${widthPx().toFixed(1)}px`,
                        cursor: "pointer",
                        display: "flex",
                        "align-items": "flex-start",
                        "justify-content": "center",
                        overflow: "hidden",
                        "box-sizing": "border-box" as const,
                      };
                      if (cut.enabled) {
                        const hatch =
                          cut.reason === "repeated_take"
                            ? "repeating-linear-gradient(-45deg, rgba(255, 69, 58, 0.36) 0 5px, rgba(255, 159, 10, 0.18) 5px 10px)"
                            : "repeating-linear-gradient(-45deg, rgba(255, 69, 58, 0.34) 0 5px, rgba(255, 69, 58, 0.12) 5px 10px)";
                        return {
                          ...base,
                          top: "0px",
                          bottom: "0px",
                          "z-index": 3,
                          background: hatch,
                          "border-left": "1px solid var(--danger)",
                          "border-right": "1px solid var(--danger)",
                        };
                      }
                      return {
                        ...base,
                        top: "2px",
                        bottom: "2px",
                        "z-index": 2,
                        background: "transparent",
                        border: "1px dashed rgba(255, 69, 58, 0.55)",
                        "border-radius": "3px",
                        opacity: 0.72,
                      };
                    };

                    const isSelectedCut = () =>
                      state.autoCutManualEdit() && state.selectedCutIndex() === idx();

                    return (
                      <div
                        style={{
                          ...cutStyle(),
                          outline: isSelectedCut()
                            ? "1.5px solid var(--accent)"
                            : undefined,
                          "outline-offset": isSelectedCut() ? "-1px" : undefined,
                        }}
                        title={
                          state.autoCutManualEdit()
                            ? `${reasonText()} · ${durSec()}s — Click to select & edit bounds or dismiss`
                            : `${reasonText()} · ${durSec()}s (${cut.enabled ? "Cut active" : "Cut disabled"}) — Click to toggle cut`
                        }
                        onPointerDown={(e) => e.stopPropagation()}
                        onClick={(e) => {
                          e.stopPropagation();
                          const i = idx();
                          if (state.autoCutManualEdit()) {
                            state.setSelectedCutIndex(i);
                            state.seekMs(cut.start_ms);
                            return;
                          }
                          const nextEnabled = !cut.enabled;
                          state.pushUndo();
                          state.setCutSpans((prev) =>
                            prev.map((c, j) =>
                              j === i ? { ...c, enabled: nextEnabled } : c
                            )
                          );
                          if (!nextEnabled && cut.reason !== "manual") {
                            state.recordLabelCorrection({
                              feature: "auto_cut",
                              correction: "false_label",
                              machine_label: cut.reason,
                              user_label: null,
                              machine_start_ms: cut.start_ms,
                              machine_end_ms: cut.end_ms,
                              model_version: cutModelVersionForReason(cut.reason),
                            });
                          }
                        }}
                      >
                        <Show when={state.autoCutManualEdit()}>
                          <div
                            class="tc-tl-cut-handle tc-tl-cut-handle--left"
                            title="Drag to adjust cut start"
                            onPointerDown={(e) => {
                              e.stopPropagation();
                              const i = idx();
                              state.setSelectedCutIndex(i);
                              cutResizeDrag = {
                                pointerId: e.pointerId,
                                index: i,
                                edge: "start",
                                origStart: cut.start_ms,
                                origEnd: cut.end_ms,
                                undoPushed: false,
                              };
                              (e.currentTarget.closest(".tc-tl-lane--wav") as HTMLElement | null)?.setPointerCapture(
                                e.pointerId
                              );
                            }}
                          />
                          <div
                            class="tc-tl-cut-handle tc-tl-cut-handle--right"
                            title="Drag to adjust cut end"
                            onPointerDown={(e) => {
                              e.stopPropagation();
                              const i = idx();
                              state.setSelectedCutIndex(i);
                              cutResizeDrag = {
                                pointerId: e.pointerId,
                                index: i,
                                edge: "end",
                                origStart: cut.start_ms,
                                origEnd: cut.end_ms,
                                undoPushed: false,
                              };
                              (e.currentTarget.closest(".tc-tl-lane--wav") as HTMLElement | null)?.setPointerCapture(
                                e.pointerId
                              );
                            }}
                          />
                        </Show>
                        <Show when={widthPx() >= 34}>
                          <span
                            class="tc-mono"
                            style={{
                              "font-size": "9px",
                              "font-weight": 600,
                              "line-height": "14px",
                              padding: "0 3px",
                              color: cut.enabled
                                ? "var(--danger)"
                                : "var(--fg-3)",
                              "pointer-events": "none",
                              "white-space": "nowrap",
                            }}
                          >
                            {cut.reason === "repeated_take" ? "TAKE" : "CUT"}
                          </span>
                        </Show>
                      </div>
                    );
                  }}
                </For>
              </Show>
              <Show when={cutDrawDraft()}>
                {(draft) => {
                  const s = () => Math.min(draft().anchorMs, draft().curMs);
                  const e = () => Math.max(draft().anchorMs, draft().curMs);
                  return (
                    <div
                      class="tc-tl-cut-preview"
                      style={{
                        left: `${(s() * pxPerMs()).toFixed(1)}px`,
                        width: `${Math.max(4, (e() - s()) * pxPerMs()).toFixed(1)}px`,
                      }}
                    />
                  );
                }}
              </Show>
              <For each={state.transcript().segments}>
                {(seg) => {
                  const resolved = () =>
                    resolveSpokenPii(
                      seg.id,
                      seg.text,
                      state.spokenPiiOverrides()
                    );
                  return (
                    <Show when={resolved().kind !== null}>
                      <div
                        class="tc-tl-pii-pin"
                        style={{
                          left: `${(seg.start_ms * pxPerMs()).toFixed(1)}px`,
                          width: `${Math.max(8, (seg.end_ms - seg.start_ms) * pxPerMs()).toFixed(1)}px`,
                        }}
                        title={
                          state.beepedSegments().has(seg.id)
                            ? `Spoken PII Auto-Beep armed (${resolved().kind})`
                            : resolved().source === "manual_added"
                              ? `Manual Spoken PII (${resolved().kind})`
                              : `Spoken PII detected (${resolved().kind})`
                        }
                      />
                    </Show>
                  );
                }}
              </For>
            </div>

            {/* 4. License Plate Lane */}
            {renderRedactionLane(plateTracks, false)}

            {/* 5. Face Lane */}
            {renderRedactionLane(faceTracks, true)}

            {/* 6. Screen PII / QR Lane */}
            {renderRedactionLane(piiTracks, false)}

            {/* Playhead Needle */}
            <div
              class="tc-playhead"
              style={{ left: `${playheadPx().toFixed(1)}px` }}
            >
              <div class="tc-playhead__head" />
            </div>
          </div>
        </div>
      </div>
    </section>
  );
};
