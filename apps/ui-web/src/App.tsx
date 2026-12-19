import {
  Match,
  Show,
  Switch,
  createEffect,
  createMemo,
  on,
  onCleanup,
  onMount,
  type Component,
} from "solid-js";
import {
  commands,
  isTauriRuntime,
  listenFileDrop,
  listenJobProgress,
} from "./bridge";
import {
  advancePlayheadMs,
  clampSeekMs,
  CUT_SKIP_BRIDGE_MS,
  mergeEnabledCutSpans,
  mergeTranscriptSegments,
  pageSeekMs,
  resolveCmdCopyShortcut,
  resolveEscapeStep,
  safeFrameRate,
  resolveTimelineEndMs,
  resolveZoomReset,
  shiftTranscriptSegment,
  splitTranscriptSegment,
  splitTranscriptSegmentAtMs,
  stepFrameSeek,
  trimTranscriptSegmentEdge,
  wrapPlayheadInABLoop,
} from "./domainExt";
import { CommandPalette } from "./components/CommandPalette";
import { ExportDrawer } from "./components/ExportDrawer";
import { FileDropOverlay } from "./components/FileDropOverlay";
import { GlossaryInspector } from "./components/GlossaryInspector";
import { HistorySheet } from "./components/HistorySheet";
import { MediaInspector } from "./components/MediaInspector";
import { NavRail } from "./components/NavRail";
import { RetimeSheet, ShortcutsModal, StatusBar, ToastStack } from "./components/Overlays";
import { SettingsPage } from "./components/SettingsPage";
import { ShieldInspector } from "./components/ShieldInspector";
import { Stage } from "./components/Stage";
import { StudioBar } from "./components/StudioBar";
import { SubtitlesInspector } from "./components/SubtitlesInspector";
import { Timeline } from "./components/Timeline";
import { previewVolumePercent } from "./settings";
import { StudioContext, createStudioState, newUuid } from "./state";

const StudioWorkspace: Component = () => {
  const state = createStudioState();

  // During playback the selected subtitle follows the line under the playhead, so the subtitle
  // list and timeline lane track the audio instead of staying pinned to a stale selection.
  // Never steal the selection while the user is typing in a field (IME / subtitle edits).
  const playheadSegmentId = createMemo(() => {
    const ms = state.currentMs();
    return (
      state.transcript().segments.find((s) => ms >= s.start_ms && ms < s.end_ms)?.id ??
      null
    );
  });
  createEffect(
    on(playheadSegmentId, (segId) => {
      if (
        !state.settings().autoFollowPlayhead ||
        !segId ||
        !state.playing() ||
        segId === state.selectedSegmentId()
      ) {
        return;
      }
      const el = document.activeElement;
      if (
        el instanceof HTMLElement &&
        (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.isContentEditable)
      ) {
        return;
      }
      state.setSelectedSegmentId(segId);
    })
  );

  // Autosave is scheduled inside the store (`markDirty` → `scheduleAutosave`),
  // not by an effect keyed on `dirty`: `dirty` stays true across a failed write,
  // so a reactive effect never re-ran and autosave died for the rest of the
  // session after a single transient store error.

  onMount(() => {
    let unlistenProgress: (() => void) | null = null;
    let unlistenDrop: (() => void) | null = null;

    // Hydrate persisted SQLite glossary, recent projects, face whitelist & model statuses when in Tauri
    if (isTauriRuntime()) {
      void commands
        .listGlossary()
        .then((entries) => {
          state.setGlossary(entries);
        })
        .catch(() => {});

      // Resume-last-session needs both the stored pointer (Studio settings) and
      // the project library: the pointer is only meaningful once we can check the
      // project it names still exists. If the library read fails we skip the
      // resume rather than mistake an unanswered store for a deleted project — but
      // settings still load on their own path either way.
      const settingsReady = state.refreshStudioSettings();
      void commands
        .listRecentProjects()
        .then(async (projects) => {
          if (projects.length > 0) state.setRecentProjects(projects);
          await settingsReady;
          await state.restoreLastSession(true);
        })
        .catch(() => {});

      void commands
        .listModels()
        .then((models) => {
          if (models.length > 0) state.setModels(models);
        })
        .catch(() => {});

      void commands
        .listWhitelistedFaces()
        .then((faces) => {
          state.setWhitelistedFaces(faces);
        })
        .catch(() => {});

      void state.refreshTelemetryStatus();

      void listenJobProgress((payload) => {
        state.setJobProgress(payload);
        if (payload.percent >= 100) {
          window.setTimeout(() => {
            if (state.jobProgress()?.job === payload.job && state.jobProgress()?.percent === 100) {
              state.setJobProgress(null);
            }
          }, 1200);
        }
      }).then((fn) => {
        unlistenProgress = fn;
      });

      void listenFileDrop((paths) => {
        const first = paths[0];
        if (first) {
          const useNda =
            state.project().is_nda_private || state.settings().defaultNdaPrivate;
          void state.openMediaPath(first, useNda).then((ok) => {
            if (ok) state.setMode("subtitles");
          });
        }
      }).then((fn) => {
        unlistenDrop = fn;
      });
    }

    // Smooth 60fps requestAnimationFrame ticker for demo playback & merged cut-skip
    let lastTs = performance.now();
    let rafId = 0;
    let lastCutSkipTarget = -1;

    const findCutSkipEnd = (posMs: number): number | null => {
      // Shared with the cut readouts, but bridged by `CUT_SKIP_BRIDGE_MS` so back-to-back cuts
      // are jumped in a single seek instead of landing in the sliver between them.
      const merged = mergeEnabledCutSpans(state.cutSpans(), {
        bridgeMs: CUT_SKIP_BRIDGE_MS,
      });
      for (const [s, e] of merged) {
        if (posMs >= s && posMs < e) {
          return e + 1;
        }
      }
      return null;
    };

    const tick = (ts: number) => {
      const dtMs = Math.max(0, Math.min(100, ts - lastTs));
      lastTs = ts;

      if (state.playing()) {
        const dur = Math.max(1, state.project().media.duration_ms);
        // NLE-style segment preview (Enter): auto-stop at the armed line end.
        const segEnd = state.segmentPreviewEndMs();
        if (!state.videoReady()) {
          const rate = state.playbackRate();
          const loop = state.loopPlayback();
          let next = advancePlayheadMs(
            state.currentMs(),
            dtMs * rate,
            dur,
            loop
          );
          if (state.skipCutsOnPlayback()) {
            const skipTo = findCutSkipEnd(next);
            if (skipTo !== null) next = skipTo;
          }
          if (next >= dur) {
            // A cut span can end exactly at the timeline end; wrap when looping.
            next = loop ? next % dur : dur;
          }
          if (next >= dur && !loop) {
            state.setCurrentMs(dur);
            state.setPlaying(false);
          } else {
            state.setCurrentMs(next);
          }
          // A/B loop review points: wrap the demo playhead back to A whenever
          // it runs past B, mirroring the real-video player's wrap.
          if (state.playing()) {
            const region = state.abLoopRegion();
            const wrapped = wrapPlayheadInABLoop(state.currentMs(), region);
            if (wrapped !== state.currentMs()) {
              state.setCurrentMs(wrapped);
            }
          }
        } else if (state.skipCutsOnPlayback()) {
          const cur = state.currentMs();
          const skipTo = findCutSkipEnd(cur);
          if (skipTo !== null) {
            const clamped = Math.min(dur, skipTo);
            if (lastCutSkipTarget !== clamped) {
              lastCutSkipTarget = clamped;
              state.seekMs(clamped);
            }
          } else {
            lastCutSkipTarget = -1;
          }
        }
        if (segEnd !== null && state.playing() && state.currentMs() >= segEnd) {
          state.setCurrentMs(segEnd);
          state.setPlaying(false);
          state.setSegmentPreviewEndMs(null);
        }
      } else {
        lastCutSkipTarget = -1;
      }

      rafId = window.requestAnimationFrame(tick);
    };
    rafId = window.requestAnimationFrame(tick);

    const isTextEditableElement = (el: EventTarget | null): boolean => {
      if (!(el instanceof HTMLElement)) return false;
      const tag = el.tagName;
      return (
        tag === "INPUT" ||
        tag === "TEXTAREA" ||
        tag === "SELECT" ||
        el.isContentEditable
      );
    };

    // Global NLE Keyboard Shortcuts (respecting live DOM focus & IME composition)
    const onKeyDown = (evt: KeyboardEvent) => {
      if (evt.isComposing || evt.keyCode === 229) return;

      const key = evt.key;
      const lower = key.toLowerCase();
      const cmdOrCtrl = evt.ctrlKey || evt.metaKey;
      const editing =
        isTextEditableElement(evt.target) ||
        isTextEditableElement(document.activeElement);

      if (key === "Escape") {
        const hadOpenOverlay = state.closeOverlays();
        const wasDrawingMask = state.drawingMaskKind() !== null;
        state.setDrawingMaskKind(null);
        // NLE-style deselect: when no sheet/palette/menu claimed the key and
        // the user is not typing, Escape releases the subtitle selection so
        // single-key actions (S/X/B/C/D…) can't land on a stale line.
        const step = resolveEscapeStep({
          overlayOpen: hadOpenOverlay,
          drawingMaskActive: wasDrawingMask,
          editing,
          hasSelection: state.selectedSegmentId() !== null,
        });
        if (step === "clear-selection") {
          state.setSelectedSegmentId(null);
        }
        return;
      }

      if (cmdOrCtrl) {
        if (lower === "k") {
          evt.preventDefault();
          const cur = state.showCommandPalette();
          state.closeOverlays();
          state.setShowCommandPalette(!cur);
          return;
        }
        if (lower === "s") {
          evt.preventDefault();
          void state.persistWorkspaceNow(false);
          return;
        }
        if (lower === "e") {
          evt.preventDefault();
          const cur = state.showExportDrawer();
          state.closeOverlays();
          state.setShowExportDrawer(!cur);
          return;
        }
        if (lower === "o") {
          evt.preventDefault();
          state.setMode("media");
          return;
        }
        // Option+F types "ƒ" on macOS layouts, so the replace modifier is
        // detected by physical key (Code) rather than the produced character.
        if (lower === "f" || (evt.altKey && evt.code === "KeyF")) {
          // Browser-style find (⌘F / Ctrl+F) jumps to the subtitle filter box;
          // ⌘⌥F / Ctrl+Alt+F additionally opens the find & replace row.
          evt.preventDefault();
          state.closeOverlays();
          if (evt.altKey) {
            state.openSubtitleReplace();
          } else {
            state.focusSubtitleFilter();
          }
          return;
        }
        if (key === ",") {
          evt.preventDefault();
          state.closeOverlays();
          state.setMode(
            state.mode() === "settings" ? state.lastEditorMode() : "settings"
          );
          return;
        }
        if (lower === "l" && evt.shiftKey) {
          evt.preventDefault();
          state.toggleTheme();
          return;
        }
        if (lower === "h" && evt.shiftKey) {
          // Edit history panel (Ctrl/⌘+Shift+H): the whole undo stack in one
          // view, so ten edits back is one click instead of ten presses.
          evt.preventDefault();
          const cur = state.showHistorySheet();
          state.closeOverlays();
          state.setShowHistorySheet(!cur);
          return;
        }
        if (evt.altKey && (key === "ArrowUp" || key === "ArrowDown")) {
          // Interface text size (⌘⌥↑ / ⌘⌥↓). Arrow keys are used deliberately:
          // Option+= types a symbol on macOS, so `⌘⌥+` is not layout-safe, while
          // arrows are. Kept off the bare-arrow prev/next-cue gesture.
          evt.preventDefault();
          state.stepInterfaceTextSize(key === "ArrowUp" ? 1 : -1);
          return;
        }
        if (key === "=" || key === "+") {
          evt.preventDefault();
          state.setTimelineZoom(Math.min(240, state.timelineZoom() + 20));
          return;
        }
        if (key === "-") {
          evt.preventDefault();
          state.setTimelineZoom(Math.max(32, state.timelineZoom() - 20));
          return;
        }
        if (key === "0") {
          // Reset timeline zoom back to the configured default (⌘0 / Ctrl+0).
          evt.preventDefault();
          state.closeOverlays();
          state.setTimelineZoom(
            resolveZoomReset(state.settings().defaultTimelineZoom)
          );
          state.notify("info", "Timeline zoom reset to default (⌘0)");
          return;
        }
        if (lower === "d") {
          // Duplicate the selected subtitle line into a copy below it.
          evt.preventDefault();
          const selId = state.selectedSegmentId();
          if (!selId) {
            state.notify("info", "Select a subtitle line first (Ctrl/⌘+D duplicates it)");
            return;
          }
          state.duplicateSegmentById(selId);
          return;
        }
        if (lower === "z" && !editing) {
          evt.preventDefault();
          if (evt.shiftKey) state.redo();
          else state.undo();
          return;
        }
        if (lower === "c") {
          // ⌘C / Ctrl+C parity with the single-key C shortcut: copy the
          // selected subtitle line, while a live text selection or active
          // text editing keeps the platform's native copy behavior.
          const hasTextSelection =
            (window.getSelection()?.toString().length ?? 0) > 0;
          const decision = resolveCmdCopyShortcut({
            editing,
            hasTextSelection,
            hasSelectedSegment: state.selectedSegmentId() !== null,
          });
          if (decision === "copy-selected") {
            evt.preventDefault();
            void state.copySelectedSegmentText();
          }
          return;
        }
      }

      if (editing || !state.settings().enableSingleKeyShortcuts) return;

      if (key === " ") {
        evt.preventDefault();
        state.togglePlay();
      } else if (key === "Enter") {
        // Enter previews the selected subtitle line: play start → end.
        // Let native activation win when a button/link/select has focus.
        const tgt = evt.target;
        if (
          tgt instanceof HTMLElement &&
          tgt.closest("button, a, select, [role='button']")
        ) {
          return;
        }
        evt.preventDefault();
        state.playSelectedSegment();
      } else if (key === "1" || key === "2" || key === "3" || key === "4") {
        // NLE-style inspector panel switching: 1 Subtitles, 2 Privacy Shield,
        // 3 Personal Glossary, 4 Media library.
        evt.preventDefault();
        const panel =
          key === "1"
            ? "subtitles"
            : key === "2"
              ? "shield"
              : key === "3"
                ? "glossary"
                : "media";
        state.closeOverlays();
        state.setMode(panel);
      } else if (key === "0") {
        // Fit the whole timeline into the viewport (ZOOM FIT, 0) — the
        // keyboard sibling of ⌘0 (reset to the configured default zoom).
        evt.preventDefault();
        if (!state.fitTimelineToView()) {
          state.notify("info", "Open an editor with the timeline to fit it (0)");
        }
      } else if (lower === "k") {
        state.setPlaying(false);
        state.setPlaybackRate(1.0);
      } else if (lower === "l") {
        const nextR = state.playing()
          ? Math.min(2.0, state.playbackRate() * 1.5)
          : 1.0;
        state.setPlaybackRate(nextR);
        state.setPlaying(true);
      } else if (lower === "j") {
        state.setPlaying(false);
        state.seekMs(Math.max(0, state.currentMs() - 1_000));
      } else if (lower === "r") {
        // Toggle seamless loop playback (LOOP, R).
        evt.preventDefault();
        const nextLoop = !state.loopPlayback();
        state.setLoopPlayback(nextLoop);
        state.notify(
          "info",
          nextLoop
            ? "Loop playback on (R) — playhead wraps at the end"
            : "Loop playback off (R)"
        );
      } else if (lower === "v") {
        // Toggle preview audio mute (MUTE, V) — independent of the Spoken
        // PII auto-mute at beeped segments.
        evt.preventDefault();
        const nextMuted = !state.previewMuted();
        if (!nextMuted && state.settings().previewVolume <= 0) {
          // Unmuting into a zeroed slider would stay silent and look broken;
          // bring the level back to full with the mute.
          state.setPreviewVolume(1);
        }
        state.setPreviewMuted(nextMuted);
        state.notify(
          "info",
          nextMuted
            ? "Preview audio muted (V)"
            : `Preview audio on at ${previewVolumePercent(
                state.settings().previewVolume
              )}% (V)`
        );
      } else if (lower === "b") {
        // Arm/disarm spoken-PII audio censorship on the selected line (BEEP, B).
        evt.preventDefault();
        state.toggleBeepForSelectedSegment();
      } else if (lower === "p") {
        // Jump to the nearest spoken-PII flagged line: P forward, ⇧P backward
        // (PII NAV, like a marker-skip gesture in an NLE transport). `F` stays
        // on fullscreen preview, so the flag-nav pair takes the free P.
        evt.preventDefault();
        state.jumpToAdjacentSpokenPii(evt.shiftKey ? -1 : 1);
      } else if (lower === "g") {
        // Jump to the nearest privacy-shield track: G forward, ⇧G backward
        // (SHIELD NAV — the mirror of the P/⇧P spoken-PII flag skip, so a QR
        // code or PII crop that flashes for a few frames is one press away).
        evt.preventDefault();
        state.jumpToAdjacentShieldTrack(evt.shiftKey ? -1 : 1);
      } else if (lower === "c") {
        // Copy the selected subtitle line text to the clipboard (COPY, C).
        evt.preventDefault();
        void state.copySelectedSegmentText();
      } else if (lower === "i") {
        // Insert a brand-new subtitle cue at the playhead (INSERT, I) for
        // phrases the ASR pass missed entirely.
        evt.preventDefault();
        state.insertSubtitleCueAtPlayhead();
      } else if (lower === "d") {
        state.setShowDiffs(!state.showDiffs());
      } else if (lower === "m") {
        state.setShowMasks(!state.showMasks());
      } else if (key === "{" || key === "}") {
        // A/B loop review points: `{` sets A, `}` sets B at the playhead; the
        // passage between them repeats until the points are cleared.
        evt.preventDefault();
        state.setABLoopPointAtPlayhead(key === "{" ? "a" : "b");
      } else if (key === "?") {
        const cur = state.showShortcutsModal();
        state.closeOverlays();
        state.setShowShortcutsModal(!cur);
      } else if (lower === "w") {
        const tid = state.selectedTrackId();
        if (tid !== null) {
          state.toggleFaceWhitelist(tid, "Host");
        }
      } else if (lower === "n") {
        const tid = state.selectedTrackId();
        if (tid !== null) {
          state.markTrackNotPii(tid);
        }
      } else if (lower === "s") {
        // Split the selected subtitle at the playhead when it lands inside the cue
        // (NLE-style), otherwise at its word midpoint (SPLIT, S).
        const segs = state.transcript().segments;
        const selId = state.selectedSegmentId();
        const idx = selId ? segs.findIndex((s) => s.id === selId) : -1;
        const cur = idx >= 0 ? segs[idx] : undefined;
        if (!cur) {
          state.notify("info", "Select a subtitle line first (S splits it)");
          return;
        }
        const atPlayhead = splitTranscriptSegmentAtMs(
          cur,
          newUuid(),
          state.currentMs()
        );
        const parts = atPlayhead ?? splitTranscriptSegment(cur, newUuid());
        if (!parts) {
          state.notify("info", "Need at least two words to split a subtitle");
          return;
        }
        state.pushUndo(atPlayhead ? "Split subtitle at playhead" : "Split subtitle line");
        // A beep arm or manual PII override on the line transfers to the new
        // right half, so splitting a redacted line never un-redacts half of it.
        state.carryPiiMarksOnSegmentSplit(cur.id, parts.right.id);
        state.setTranscript((tr) => {
          const nextList = [...tr.segments];
          const at = nextList.findIndex((s) => s.id === cur.id);
          if (at < 0) return tr;
          nextList[at] = parts.left;
          nextList.splice(at + 1, 0, parts.right);
          return { ...tr, segments: nextList };
        });
        state.setSelectedSegmentId(cur.id);
        state.notify(
          "info",
          atPlayhead
            ? "Split subtitle at playhead (S) — Ctrl/⌘+Z to undo"
            : "Split subtitle segment (S) — Ctrl/⌘+Z to undo"
        );
      } else if (lower === "x") {
        // Merge the selected subtitle line with the one below it (MERGE, X).
        const segs = state.transcript().segments;
        const selId = state.selectedSegmentId();
        const idx = selId ? segs.findIndex((s) => s.id === selId) : -1;
        const cur = idx >= 0 ? segs[idx] : undefined;
        const nxt = idx >= 0 ? segs[idx + 1] : undefined;
        if (!cur || !nxt) {
          state.notify(
            "info",
            "Select a subtitle line (with one below) to merge (X)"
          );
          return;
        }
        state.pushUndo("Merge subtitle with next line");
        if (state.beepedSegments().has(nxt.id)) {
          const nextBeep = new Set(state.beepedSegments());
          nextBeep.delete(nxt.id);
          nextBeep.add(cur.id);
          state.setBeepedSegments(nextBeep);
        }
        state.setTranscript((tr) => {
          const nextList = [...tr.segments];
          const at = nextList.findIndex((s) => s.id === cur.id);
          const below = nextList[at + 1];
          if (at < 0 || !below || below.id !== nxt.id) return tr;
          nextList.splice(at, 2, mergeTranscriptSegments(cur, nxt));
          return { ...tr, segments: nextList };
        });
        state.notify("info", "Merged with next segment (X) — Ctrl/⌘+Z to undo");
      } else if (key === "[" || key === "]") {
        // NLE-style edge trim: `[` sets the cue in-point and `]` sets the
        // out-point at the playhead (Set In / Set Out for subtitle lines).
        const selId = state.selectedSegmentId();
        if (!selId) {
          state.notify("info", "Select a subtitle line first ([ / ] trims it at the playhead)");
          return;
        }
        const segs = state.transcript().segments;
        const idx = segs.findIndex((s) => s.id === selId);
        const cur = idx >= 0 ? segs[idx] : undefined;
        if (!cur) {
          state.notify("info", "Select a subtitle line first ([ / ] trims it at the playhead)");
          return;
        }
        evt.preventDefault();
        const edge = key === "[" ? "in" : "out";
        const dur = Math.max(1, state.project().media.duration_ms);
        const result = trimTranscriptSegmentEdge(
          cur,
          clampSeekMs(state.currentMs(), dur),
          edge
        );
        if (!result.changed) {
          state.notify(
            "info",
            edge === "in"
              ? `In-point is already at the playhead (min cue length keeps it pinned)`
              : `Out-point is already at the playhead (min cue length keeps it pinned)`
          );
          return;
        }
        state.pushUndo(`Set subtitle ${edge === "in" ? "in" : "out"}-point to playhead`);
        state.setTranscript((tr) => {
          const nextList = [...tr.segments];
          const at = nextList.findIndex((s) => s.id === cur.id);
          if (at < 0) return tr;
          nextList[at] = result.segment;
          return { ...tr, segments: nextList };
        });
        state.notify(
          "info",
          `Set subtitle ${edge === "in" ? "in" : "out"}-point to playhead (${key})${result.clamped ? " (clamped to min cue length)" : ""} — Ctrl/⌘+Z to undo`
        );
      } else if (evt.code === "Comma" || evt.code === "Period") {
        // Nudge the selected subtitle line's timing: ∓1 frame by default,
        // ∓1 second with Shift held (NLE-style retiming).
        const selId = state.selectedSegmentId();
        if (!selId) {
          state.notify("info", "Select a subtitle line first (, / . nudges it)");
          return;
        }
        evt.preventDefault();
        const dir = evt.code === "Period" ? 1 : -1;
        const fps = safeFrameRate(state.project().media.fps);
        const frameMs = 1000 / fps;
        const stepMs = evt.shiftKey ? 1_000 : Math.max(1, Math.round(frameMs));
        const delta = dir * stepMs;
        state.pushUndo(`Nudge subtitle ${dir > 0 ? "+" : "−"}${evt.shiftKey ? "1s" : "1 frame"}`);
        state.setTranscript((tr) => {
          const nextList = [...tr.segments];
          const at = nextList.findIndex((s) => s.id === selId);
          if (at < 0) return tr;
          nextList[at] = shiftTranscriptSegment(nextList[at], delta);
          return { ...tr, segments: nextList };
        });
        state.notify(
          "info",
          `Nudged subtitle ${dir > 0 ? "+" : "−"}${evt.shiftKey ? "1s" : "1 frame"} (, / .) — Ctrl/⌘+Z to undo`
        );
      } else if (key === "Delete" || key === "Backspace") {
        // Delete the selected subtitle line (selection falls to the next line,
        // so repeated Delete sweeps the timeline like an NLE).
        const selId = state.selectedSegmentId();
        if (!selId) {
          state.notify("info", "Select a subtitle line first (Delete removes it)");
          return;
        }
        evt.preventDefault();
        state.deleteSegmentById(selId);
      } else if (evt.altKey && (key === "ArrowUp" || key === "ArrowDown")) {
        // Move the selected subtitle line past its neighbour (Alt+↑ / Alt+↓).
        const selId = state.selectedSegmentId();
        if (!selId) {
          state.notify("info", "Select a subtitle line first (Alt+↑/↓ moves it)");
          return;
        }
        evt.preventDefault();
        state.moveSegmentById(selId, key === "ArrowUp" ? -1 : 1);
      } else if (key === "ArrowUp" || key === "ArrowDown") {
        const segs = state.transcript().segments;
        if (segs.length === 0) return;
        evt.preventDefault();
        const curId = state.selectedSegmentId();
        const curIdx = curId
          ? Math.max(
              0,
              segs.findIndex((s) => s.id === curId)
            )
          : 0;
        const nextIdx =
          key === "ArrowDown"
            ? Math.min(segs.length - 1, curIdx + 1)
            : Math.max(0, curIdx - 1);
        const seg = segs[nextIdx];
        if (seg) {
          state.setSelectedSegmentId(seg.id);
          state.seekMs(seg.start_ms);
        }
      } else if (key === "ArrowLeft" || key === "ArrowRight") {
        // NLE-style transport: ±1s, or a single frame with Shift held.
        evt.preventDefault();
        const dir = key === "ArrowRight" ? 1 : -1;
        const dur = Math.max(1, state.project().media.duration_ms);
        const fps = safeFrameRate(state.project().media.fps);
        const target = evt.shiftKey
          ? stepFrameSeek(state.currentMs(), dir, fps, dur)
          : clampSeekMs(state.currentMs() + dir * 1_000, dur);
        state.seekMs(target);
      } else if (key === "PageUp" || key === "PageDown") {
        // NLE page transport: jump ±5% of the timeline duration.
        evt.preventDefault();
        const dur = Math.max(1, state.project().media.duration_ms);
        state.seekMs(
          pageSeekMs(state.currentMs(), key === "PageDown" ? 1 : -1, dur)
        );
      } else if (key === "Home" || key === "End") {
        // Jump to the start / end of the timeline. The end target is shared with
        // the transport capsule's "Jump to end" button so click and key agree.
        evt.preventDefault();
        state.seekMs(
          key === "Home" ? 0 : resolveTimelineEndMs(state.project().media.duration_ms)
        );
      }
    };

    window.addEventListener("keydown", onKeyDown);
    onCleanup(() => {
      window.cancelAnimationFrame(rafId);
      window.removeEventListener("keydown", onKeyDown);
      unlistenProgress?.();
      unlistenDrop?.();
    });
  });

  return (
    <StudioContext.Provider value={state}>
      <div
        class={
          state.settings().showStatusBar
            ? "tc-studio"
            : "tc-studio tc-studio--no-status"
        }
      >
        <StudioBar />
        <NavRail />

        <Show
          when={state.mode() === "settings"}
          fallback={
            <>
              <Stage />

              <aside class="tc-inspector">
                <Switch>
                  <Match when={state.mode() === "subtitles"}>
                    <SubtitlesInspector />
                  </Match>
                  <Match when={state.mode() === "shield"}>
                    <ShieldInspector />
                  </Match>
                  <Match when={state.mode() === "glossary"}>
                    <GlossaryInspector />
                  </Match>
                  <Match when={state.mode() === "media"}>
                    <MediaInspector />
                  </Match>
                </Switch>
              </aside>

              <Timeline />
            </>
          }
        >
          <SettingsPage />
        </Show>

        <Show when={state.settings().showStatusBar}>
          <StatusBar />
        </Show>
        <ExportDrawer />
        <RetimeSheet />
        <HistorySheet />
        <ShortcutsModal />
        <CommandPalette />
        <ToastStack />
        <FileDropOverlay />
      </div>
    </StudioContext.Provider>
  );
};

export default StudioWorkspace;
