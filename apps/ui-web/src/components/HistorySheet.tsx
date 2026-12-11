import { For, Show, createMemo, type Component } from "solid-js";
import {
  buildHistoryRows,
  UNDO_LABEL_FALLBACK,
  type HistoryRow,
} from "../domainExt";
import { useFocusTrap } from "../focus";
import { useStudio } from "../state";
import { IconClose, IconHistory } from "./Icons";

/** Compact distance a row would move, for the row's right-hand slot. */
function distanceWord(row: HistoryRow): string {
  return row.offset > 0 ? `back ${row.offset}` : `ahead ${-row.offset}`;
}

/** Arrow keys walk the list; Tab still leaves it for the sheet's own buttons. */
function moveRowFocus(
  list: HTMLElement,
  from: HTMLElement,
  delta: number
): void {
  const rows = Array.from(
    list.querySelectorAll<HTMLButtonElement>("button.tc-history-row:not([disabled])")
  );
  const at = rows.findIndex((row) => row === from);
  if (at < 0) return;
  const next = rows[at + delta];
  if (!next) return;
  next.focus();
  next.scrollIntoView({ block: "nearest" });
}

/**
 * Edit history: every undoable step of the session, oldest → newest, with the
 * live workspace marked in the middle.
 *
 * `Ctrl/⌘+Z` walks this list one row at a time. After a long editing stretch
 * that is the wrong gesture — ten edits back means ten presses and ten toasts.
 * One click on a row moves the workspace there instead, and the steps it walks
 * over stay parked on the other stack, so nothing is discarded and the Undo /
 * Redo buttons keep working from wherever you land.
 */
export const HistorySheet: Component = () => {
  const state = useStudio();
  const trapFocus = useFocusTrap();

  // The panel only ever renders names and positions, so the snapshot type is
  // irrelevant here; `currentState` is a slot the row builder never reads.
  const rows = createMemo(() =>
    buildHistoryRows<unknown>({
      undoStack: state.undoStack().map((snap) => ({ label: snap.label, state: snap })),
      redoStack: state.redoStack().map((snap) => ({ label: snap.label, state: snap })),
      currentState: null,
    })
  );

  const recordedEdits = () => state.undoStack().length + state.redoStack().length;
  const redoDepth = () => state.redoStack().length;

  // Focus lands on the nearest row that can actually move: from the top of the
  // stack downwards, so opening the panel does not park the caret on "You are
  // here" (which is inert) nor jump the caret to the oldest edit first.
  const autoFocusKey = createMemo(() => {
    const list = rows();
    const here = list.findIndex((r) => r.isCurrent);
    for (let i = here - 1; i >= 0; i--) {
      const row = list[i];
      if (row && row.zone === "past") return row.key;
    }
    const next = list[here + 1];
    return next?.key ?? null;
  });

  function jumpTo(target: number): void {
    state.closeOverlays();
    state.jumpHistory(target);
  }

  return (
    <Show when={state.showHistorySheet()}>
      <div class="tc-backdrop" onClick={() => state.setShowHistorySheet(false)} />
      <div
        class="tc-sheet tc-sheet--compact tc-glass-thick"
        role="dialog"
        aria-modal="true"
        aria-label="Edit history"
        ref={trapFocus}
      >
        <div class="tc-sheet__head">
          <div>
            <div class="tc-sheet__title tc-flex-row tc-gap-1">
              <IconHistory />
              <span>Edit History</span>
            </div>
            <div class="tc-sheet__sub">
              {recordedEdits() === 0
                ? "No recorded edits yet"
                : `${recordedEdits()} edit${
                    recordedEdits() === 1 ? "" : "s"
                  } recorded · ${redoDepth()} available to redo`}
            </div>
          </div>
          <button
            class="tc-btn tc-btn--ghost tc-btn--icon"
            aria-label="Close edit history"
            onClick={() => state.setShowHistorySheet(false)}
          >
            <IconClose />
          </button>
        </div>

        <div class="tc-sheet__body tc-sheet__body--flush">
          <Show
            when={recordedEdits() > 0}
            fallback={
              <div class="tc-history-empty">
                Every change you make — a split, a retime, a blur, a cut — lands
                here with its own name. Click any row to move the workspace
                straight to that point instead of pressing Ctrl/⌘+Z once per step.
              </div>
            }
          >
            <ol
              class="tc-history-list"
              aria-label="Recorded edits, oldest first"
              onKeyDown={(evt) => {
                if (evt.key !== "ArrowDown" && evt.key !== "ArrowUp") return;
                const from = evt.target;
                if (!(from instanceof HTMLElement)) return;
                evt.preventDefault();
                moveRowFocus(evt.currentTarget, from, evt.key === "ArrowDown" ? 1 : -1);
              }}
            >
              <For each={rows()}>
                {(row) => (
                  <li class="tc-history-item">
                    <button
                      type="button"
                      class={`tc-history-row tc-history-row--${row.zone}`}
                      title={row.detail}
                      aria-current={row.isCurrent ? "step" : undefined}
                      aria-label={
                        row.isCurrent
                          ? `You are here${
                              row.label ? `, after ${row.label}` : ""
                            }`
                          : `${row.actionLabel}${
                              row.label
                                ? ` — ${row.label}`
                                : ` — ${UNDO_LABEL_FALLBACK}`
                            }`
                      }
                      disabled={row.isCurrent}
                      data-autofocus={autoFocusKey() === row.key ? true : undefined}
                      onClick={() => {
                        if (!row.isCurrent) jumpTo(row.target);
                      }}
                    >
                      <span class="tc-history-row__mark" aria-hidden="true" />
                      <span class="tc-history-row__label">
                        {row.isCurrent
                          ? row.label
                            ? `You are here — after “${row.label}”`
                            : "You are here"
                          : row.label || UNDO_LABEL_FALLBACK}
                      </span>
                      <Show when={!row.isCurrent}>
                        <span class="tc-history-row__action tc-mono">
                          {distanceWord(row)}
                        </span>
                      </Show>
                    </button>
                  </li>
                )}
              </For>
            </ol>
          </Show>
        </div>

        <div class="tc-sheet__foot">
          <span class="tc-history-foot">
            A jump keeps every step it walks over: skipped edits stay on the Undo
            / Redo stacks, so nothing is lost.
          </span>
          <button
            class="tc-btn tc-btn--ghost tc-btn--sm"
            onClick={() => state.setShowHistorySheet(false)}
          >
            Done
          </button>
        </div>
      </div>
    </Show>
  );
};