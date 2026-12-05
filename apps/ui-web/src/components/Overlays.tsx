import { For, Show, type Component } from "solid-js";
import { msToFrame } from "../domainExt";
import { useFocusTrap } from "../focus";
import { useStudio, type ToastSeverity } from "../state";
import { IconAlert, IconCheck, IconClose } from "./Icons";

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

  const fps = () => Math.max(1, state.project().media.fps);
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
        <For each={state.toasts()}>
          {(t) => (
            <div class="tc-toast tc-glass-thick">
              <span class={toastIconClass(t.severity)}>
                <Show when={t.severity === "success"} fallback={<IconAlert />}>
                  <IconCheck />
                </Show>
              </span>
              <span>{t.message}</span>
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
  ["Mute / Unmute Preview Audio", "V"],
  ["Prev / Next Subtitle", "↑ / ↓"],
  ["Move Subtitle Up / Down", "Alt+↑ / Alt+↓"],
  ["Preview Selected Subtitle", "Enter"],
  ["Seek Back / Forward 1s", "← / →"],
  ["Step One Frame", "⇧← / ⇧→"],
  ["Seek ±5% of Timeline", "PgUp / PgDn"],
  ["Jump to Start / End", "Home / End"],
  ["Split Selected Subtitle", "S"],
  ["Merge Subtitle With Next", "X"],
  ["Delete Selected Subtitle", "Del / ⌫"],
  ["Nudge Subtitle ∓1 Frame", ", / ."],
  ["Nudge Subtitle ∓1s", "⇧, / ⇧."],
  ["Duplicate Selected Subtitle", "Ctrl/⌘+D"],
  ["Copy Selected Subtitle Text", "C"],
  ["Next / Prev Search Match", "Enter / ⇧Enter in search"],
  ["Toggle Inline Diff", "D"],
  ["Toggle Blur Masks", "M"],
  ["Whitelist Selected Face", "W"],
  ["Mark Track Not PII", "N"],
  ["Timeline Zoom In / Out", "⌘+ / ⌘−"],
  ["Reset Timeline Zoom to Default", "⌘0"],
  ["Switch Light / Dark", "⌘⇧L"],
  ["Save workspace to SQLite", "Ctrl/⌘+S"],
  ["Export", "⌘E"],
  ["Open Media Library", "⌘O"],
  ["Open Settings", "⌘,"],
  ["Keyboard Shortcuts", "?"],
  ["Undo / Redo", "⌘Z / ⌘⇧Z"],
  ["Close Sheet / Popover", "Esc"],
];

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
