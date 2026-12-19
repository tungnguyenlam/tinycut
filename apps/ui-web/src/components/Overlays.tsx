import { For, Show, createSignal, type Component } from "solid-js";
import { HISTORY_PANEL_SHORTCUT, msToFrame, safeFrameRate } from "../domainExt";
import { useFocusTrap } from "../focus";
import { useStudio, type ToastSeverity } from "../state";
import { IconAlert, IconCheck, IconClose, IconPause } from "./Icons";

function statusMsgClass(sev: ToastSeverity): string {
  switch (sev) {
    case "info":
      return "tc-status__msg--info";
    case "success":
      return "tc-status__msg--success";
    case "warning":
      return "tc-status__msg--warning";
    case "error":
      return "tc-status__msg--error";
  }
}

function toastIconClass(sev: ToastSeverity): string {
  switch (sev) {
    case "info":
      return "tc-toast__icon tc-toast__icon--info";
    case "success":
      return "tc-toast__icon tc-toast__icon--success";
    case "warning":
      return "tc-toast__icon tc-toast__icon--warning";
    case "error":
      return "tc-toast__icon tc-toast__icon--error";
  }
}

export const StatusBar: Component = () => {
  const state = useStudio();

  const fps = () => safeFrameRate(state.project().media.fps);
  const curFrame = () => msToFrame(state.currentMs(), fps());
  const totalFrames = () =>
    msToFrame(Math.max(1, state.project().media.duration_ms), fps());
  const activeMasks = () =>
    state.tracks().filter((t) => t.enabled && !t.whitelisted).length;

  const activeJob = () => state.jobProgress() !== null || state.busyJob() !== null;
  const clampedPercent = () => {
    const p = state.jobProgress();
    if (!p) return null;
    return Math.max(0, Math.min(100, Math.round(p.percent)));
  };

  return (
    <footer class="tc-status">
      <div class="tc-status__group" role="status" aria-live="polite">
        <Show
          when={activeJob()}
          fallback={
            <span class={statusMsgClass(state.statusMsg()[0])}>
              {state.statusMsg()[1]}
            </span>
          }
        >
          <div class="tc-status__progress">
            <div class="tc-progress-bar">
              <Show
                when={clampedPercent() !== null}
                fallback={
                  <div class="tc-progress-bar__fill tc-progress-bar__fill--indeterminate" />
                }
              >
                <div
                  class="tc-progress-bar__fill"
                  style={{ width: `${clampedPercent() ?? 0}%` }}
                />
              </Show>
            </div>
            <Show when={clampedPercent() !== null}>
              <span class="tc-mono tc-status__pct">{clampedPercent()}%</span>
            </Show>
            <span class="tc-status__job-msg">
              {state.jobProgress()?.message ||
                (state.busyJob() ? `${state.busyJob()}…` : "Working…")}
            </span>
          </div>
        </Show>
      </div>

      <div class="tc-status__group tc-mono">
        <span>
          Frame {curFrame()} / {totalFrames()}
        </span>
        <span class="tc-status__sep">·</span>
        <span>{activeMasks()} shield</span>
        <span class="tc-status__sep">·</span>
        <span>
          {state.project().inference_mode === "local" ? "Local" : "Cloud Boost"}
        </span>
      </div>
    </footer>
  );
};

export const ToastStack: Component = () => {
  const state = useStudio();

  return (
    <Show when={state.toasts().length > 0}>
      <div class="tc-toasts" role="status" aria-live="polite">
        {/* A quiet cue that the countdown is frozen while a toast is held, so
            the pause reads as intentional rather than a stuck notification.
            Decorative: hidden from assistive tech, which already benefits from
            the toast simply staying put. */}
        <Show when={state.toastPaused()}>
          <div class="tc-toasts__paused" aria-hidden="true">
            <IconPause />
            <span>Auto-dismiss paused</span>
          </div>
        </Show>
        <For each={state.toasts()}>
          {(t) => (
            <div
              class="tc-toast tc-glass-thick"
              onMouseEnter={() => state.holdToast(t.id)}
              onMouseLeave={() => state.releaseToast(t.id)}
              onFocusIn={() => state.holdToast(t.id)}
              onFocusOut={() => state.releaseToast(t.id)}
            >
              <span class={toastIconClass(t.severity)}>
                <Show when={t.severity === "success"} fallback={<IconAlert />}>
                  <IconCheck />
                </Show>
              </span>
              <span>{t.message}</span>
              {/* A toast whose message promises a reversal — a history gesture
                  or a custom one-shot like restoring a deleted project —
                  carries a one-click button for it: no need to find the
                  keyboard shortcut while the notification fades. Dismissing
                  first keeps the click from resurrecting a toast that is on
                  its way out. */}
              <Show when={t.action}>
                {(action) => (
                  <button
                    class="tc-btn tc-btn--sm tc-toast__action"
                    title={
                      action().shortcut
                        ? `${action().label} (${action().shortcut})`
                        : action().label
                    }
                    aria-label={
                      action().shortcut
                        ? `${action().label} (${action().shortcut})`
                        : action().label
                    }
                    onClick={() => {
                      state.dismissToast(t.id);
                      const activate = action().onActivate;
                      if (activate) activate();
                      else if (action().direction === "undo") state.undo();
                      else state.redo();
                    }}
                  >
                    {action().label}
                  </button>
                )}
              </Show>
              <button
                class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                title="Dismiss notification"
                aria-label="Dismiss notification"
                onClick={() => state.dismissToast(t.id)}
              >
                <IconClose />
              </button>
            </div>
          )}
        </For>
      </div>
    </Show>
  );
};

const SHORTCUTS: [string, string][] = [
  ["Command Palette", "⌘K"],
  ["Play / Pause", "Space"],
  ["Reverse / Pause / Forward", "J / K / L"],
  ["Toggle Loop Playback", "R"],
  ["Set A/B Loop Points (repeat a passage)", "{ / }"],
  ["Mute / Unmute Preview Audio", "V"],
  ["Preview Volume", "transport slider"],
  ["Prev / Next Subtitle", "↑ / ↓"],
  ["Switch Inspector Panel", "1 / 2 / 3 / 4"],
  ["Move Subtitle Up / Down", "Alt+↑ / Alt+↓"],
  ["Preview Selected Subtitle", "Enter"],
  ["Seek Back / Forward 1s", "← / →"],
  ["Step One Frame", "⇧← / ⇧→"],
  ["Seek ±5% of Timeline", "PgUp / PgDn"],
  ["Jump to Start / End", "Home / End"],
  ["Split Subtitle at Playhead / Midpoint", "S"],
  ["Merge Subtitle With Next", "X"],
  ["Delete Selected Subtitle", "Del / ⌫"],
  ["Insert New Subtitle Line", "I"],
  ["Nudge Subtitle ∓1 Frame", ", / ."],
  ["Nudge Subtitle ∓1s", "⇧, / ⇧."],
  ["Trim Subtitle In / Out to Playhead", "[ / ]"],
  ["Duplicate Selected Subtitle", "Ctrl/⌘+D"],
  ["Copy Selected Subtitle Text", "C / ⌘C"],
  ["Beep / Censor Selected Subtitle", "B"],
  ["Jump to Next / Previous Spoken-PII Line", "P / ⇧P"],
  ["Jump to Next / Previous Privacy Track", "G / ⇧G"],
  ["Fullscreen Preview", "F"],
  ["Search Subtitles", "⌘F"],
  ["Next / Prev Search Match", "Enter / ⇧Enter in search"],
  ["Clear Subtitle Search", "Esc in search"],
  ["Find & Replace in Subtitles", "⌘⌥F"],
  ["Replace Match / All Visible", "Enter / ⇧Enter in replace"],
  ["Toggle Inline Diff", "D"],
  ["Toggle Blur Masks", "M"],
  ["Whitelist Selected Face", "W"],
  ["Mark Track Not PII", "N"],
  ["Timeline Zoom In / Out", "⌘+ / ⌘−"],
  ["Reset Timeline Zoom to Default", "⌘0"],
  ["Fit Timeline to View", "0"],
  ["Switch Light / Dark", "⌘⇧L"],
  ["Larger / Smaller Interface Text", "⌘⌥↑ / ⌘⌥↓"],
  ["Save workspace to SQLite", "Ctrl/⌘+S"],
  ["Export", "⌘E"],
  ["Open Media Library", "⌘O"],
  ["Open Settings", "⌘,"],
  ["Keyboard Shortcuts", "?"],
  ["Undo / Redo", "⌘Z / ⌘⇧Z"],
  ["Jump to any edit in history", HISTORY_PANEL_SHORTCUT],
  ["Deselect Subtitle Line", "Esc"],
  ["Close Sheet / Popover", "Esc"],
];

/** Quick sync-offset presets for the "Retime all subtitles" sheet, in ms. */
const RETIME_PRESETS_MS: number[] = [-500, -250, -100, 100, 250, 500];

export const RetimeSheet: Component = () => {
  const state = useStudio();
  const trapFocus = useFocusTrap();
  const [offsetMs, setOffsetMs] = createSignal<string>("");

  const parsed = (): number | null => {
    const raw = Number(offsetMs().trim());
    if (!Number.isFinite(raw) || raw === 0 || !Number.isInteger(raw)) return null;
    return raw;
  };

  const lineCount = (): number => state.transcript().segments.length;

  const apply = (): void => {
    const delta = parsed();
    if (delta === null) return;
    state.shiftAllSubtitles(delta);
    setOffsetMs("");
    state.setShowRetimeSheet(false);
  };

  return (
    <Show when={state.showRetimeSheet()}>
      <div
        class="tc-backdrop"
        onClick={() => state.setShowRetimeSheet(false)}
      />
      <div
        class="tc-sheet tc-sheet--compact tc-glass-thick"
        role="dialog"
        aria-modal="true"
        aria-label="Retime all subtitles"
        ref={trapFocus}
      >
        <div class="tc-sheet__head">
          <div>
            <div class="tc-sheet__title">Retime All Subtitles</div>
            <div class="tc-sheet__sub">
              Shift every line's timing by one offset to fix a globally drifted
              transcript. No line starts before t=0. Ctrl/⌘+Z undoes it.
            </div>
          </div>
          <button
            class="tc-btn tc-btn--ghost tc-btn--icon"
            aria-label="Close retime sheet"
            onClick={() => state.setShowRetimeSheet(false)}
          >
            <IconClose />
          </button>
        </div>

        <div class="tc-sheet__body">
          <div class="tc-flex-row tc-gap-1">
            <label class="tc-flex-col" for="tc-retime-offset">
              <span>Offset (ms, negative = earlier)</span>
              <input
                id="tc-retime-offset"
                class="tc-search-input"
                type="number"
                step="1"
                placeholder="e.g. -250"
                value={offsetMs()}
                data-autofocus
                onInput={(e) => setOffsetMs(e.currentTarget.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !e.isComposing) {
                    e.preventDefault();
                    apply();
                  }
                }}
              />
            </label>
          </div>
          <div class="tc-flex-row tc-gap-1" role="group" aria-label="Offset presets">
            <For each={RETIME_PRESETS_MS}>
              {(preset) => (
                <button
                  class="tc-btn tc-btn--ghost tc-btn--sm tc-mono"
                  onClick={() => setOffsetMs(String(preset))}
                >
                  {preset > 0 ? `+${preset}` : preset}
                </button>
              )}
            </For>
          </div>
          <div class="tc-flex-row tc-gap-1">
            <button
              class="tc-btn tc-btn--primary tc-btn--sm"
              disabled={parsed() === null || lineCount() === 0}
              onClick={apply}
            >
              Apply to {lineCount()} line{lineCount() === 1 ? "" : "s"}
            </button>
            <button
              class="tc-btn tc-btn--ghost tc-btn--sm"
              onClick={() => {
                setOffsetMs("");
                state.setShowRetimeSheet(false);
              }}
            >
              Cancel
            </button>
          </div>
        </div>
      </div>
    </Show>
  );
};

export const ShortcutsModal: Component = () => {
  const state = useStudio();
  const trapFocus = useFocusTrap();

  return (
    <Show when={state.showShortcutsModal()}>
      <div
        class="tc-backdrop"
        onClick={() => state.setShowShortcutsModal(false)}
      />
      <div
        class="tc-sheet tc-sheet--compact tc-glass-thick"
        role="dialog"
        aria-modal="true"
        aria-label="Keyboard Shortcuts"
        ref={trapFocus}
      >
        <div class="tc-sheet__head">
          <div>
            <div class="tc-sheet__title">Keyboard Shortcuts</div>
            <div class="tc-sheet__sub">
              Single-key shortcuts pause automatically while editing text.
            </div>
          </div>
          <button
            class="tc-btn tc-btn--ghost tc-btn--icon"
            onClick={() => state.setShowShortcutsModal(false)}
          >
            <IconClose />
          </button>
        </div>

        <div class="tc-sheet__body">
          <div class="tc-shortcut-grid">
            <For each={SHORTCUTS}>
              {([desc, keys]) => (
                <div class="tc-shortcut-row">
                  <span>{desc}</span>
                  <span class="tc-kbd">{keys}</span>
                </div>
              )}
            </For>
          </div>
        </div>
      </div>
    </Show>
  );
};
