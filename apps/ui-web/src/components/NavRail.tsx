import { Show, type Component } from "solid-js";
import { useStudio } from "../state";
import {
  IconGlossary,
  IconKeyboard,
  IconMedia,
  IconSettings,
  IconShield,
  IconSubtitles,
} from "./Icons";

export const NavRail: Component = () => {
  const state = useStudio();

  const segCount = () => state.transcript().segments.length;
  const activeTracks = () =>
    state.tracks().filter((t) => t.enabled && !t.whitelisted).length;
  const glossCount = () => state.glossary().length;

  return (
    <div class="tc-rail-slot">
      <nav class="tc-rail tc-glass" aria-label="Studio Navigation">
        <div class="tc-rail__group">
          <button
            class={
              state.mode() === "media"
                ? "tc-rail__btn tc-rail__btn--active"
                : "tc-rail__btn"
            }
            title="Media & Projects (Ctrl/⌘+O)"
            aria-label="Media & Projects"
            aria-current={state.mode() === "media" ? "page" : undefined}
            onClick={() => state.setMode("media")}
          >
            <IconMedia />
          </button>

          <button
            class={
              state.mode() === "subtitles"
                ? "tc-rail__btn tc-rail__btn--active"
                : "tc-rail__btn"
            }
            title={`Subtitles & 3-Way Diff (${segCount()})`}
            aria-label="Subtitles & 3-Way Diff"
            aria-current={state.mode() === "subtitles" ? "page" : undefined}
            onClick={() => state.setMode("subtitles")}
          >
            <IconSubtitles />
            <Show when={segCount() > 0}>
              <span class="tc-rail__badge tc-mono">{segCount()}</span>
            </Show>
          </button>

          <button
            class={
              state.mode() === "shield"
                ? "tc-rail__btn tc-rail__btn--active"
                : "tc-rail__btn"
            }
            title={`Visual Privacy Shield (${activeTracks()} active)`}
            aria-label="Visual Privacy Shield"
            aria-current={state.mode() === "shield" ? "page" : undefined}
            onClick={() => state.setMode("shield")}
          >
            <IconShield />
            <Show when={activeTracks() > 0}>
              <span class="tc-rail__badge tc-rail__badge--alert tc-mono">
                {activeTracks()}
              </span>
            </Show>
          </button>

          <button
            class={
              state.mode() === "glossary"
                ? "tc-rail__btn tc-rail__btn--active"
                : "tc-rail__btn"
            }
            title={`Personal Glossary (${glossCount()})`}
            aria-label="Personal Glossary"
            aria-current={state.mode() === "glossary" ? "page" : undefined}
            onClick={() => state.setMode("glossary")}
          >
            <IconGlossary />
            <Show when={glossCount() > 0}>
              <span class="tc-rail__badge tc-mono">{glossCount()}</span>
            </Show>
          </button>
        </div>

        <div class="tc-rail__group">
          <button
            class={
              state.mode() === "settings"
                ? "tc-rail__btn tc-rail__btn--active"
                : "tc-rail__btn"
            }
            title="Settings (Ctrl/⌘+,)"
            aria-label="Settings"
            aria-current={state.mode() === "settings" ? "page" : undefined}
            onClick={() => {
              state.closeOverlays();
              state.setMode(
                state.mode() === "settings" ? state.lastEditorMode() : "settings"
              );
            }}
          >
            <IconSettings />
          </button>

          <button
            class="tc-rail__btn"
            title="Keyboard Shortcuts (?)"
            aria-label="Keyboard Shortcuts"
            onClick={() => {
              const cur = state.showShortcutsModal();
              state.closeOverlays();
              state.setShowShortcutsModal(!cur);
            }}
          >
            <IconKeyboard />
          </button>
        </div>
      </nav>
    </div>
  );
};
