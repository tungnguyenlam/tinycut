import {
  For,
  Show,
  createEffect,
  createMemo,
  createSignal,
  on,
  type Component,
} from "solid-js";
import { commands, isTauriRuntime } from "../bridge";
import {
  clampSeekMs,
  HISTORY_PANEL_SHORTCUT,
  mergeTranscriptSegments,
  resolveHistoryAffordance,
  resolveTimelineEndMs,
  resolveZoomReset,
  safeFrameRate,
  shiftTranscriptSegment,
  splitTranscriptSegment,
  splitTranscriptSegmentAtMs,
} from "../domainExt";
import { useFocusTrap } from "../focus";
import {
  normalizeRecentCommandIds,
  orderPaletteEntries,
  previewVolumePercent,
} from "../settings";
import { newUuid, useStudio, type StudioState } from "../state";
import { IconClose } from "./Icons";

interface PaletteCommand {
  id: string;
  title: string;
  keywords: string;
  section: string;
  hint?: string;
  run: () => void;
}

type PaletteRow =
  | { kind: "section"; section: string }
  | { kind: "cmd"; cmd: PaletteCommand; index: number };

/** Opens a native file picker in Tauri, or a transient <input type=file> in the browser. */
function triggerOpenMedia(state: StudioState): void {
  if (isTauriRuntime()) {
    void (async () => {
      try {
        const picked = await commands.pickMediaFile();
        if (!picked) return;
        const useNda =
          state.project().is_nda_private || state.settings().defaultNdaPrivate;
        const ok = await state.openMediaPath(picked, useNda);
        if (ok) state.setMode("subtitles");
      } catch (e) {
        state.notify("error", `File picker failed: ${String(e)}`);
      }
    })();
    return;
  }
  const input = document.createElement("input");
  input.type = "file";
  input.accept = "video/*,audio/*";
  input.addEventListener("change", () => {
    const file = input.files?.[0];
    if (file) void state.openBrowserMediaFile(file);
  });
  input.click();
}

/** Nudges the selected subtitle line by `dir` frames (palette commands + `,` / `.` keys). */
function nudgeSelectedSegment(state: StudioState, dir: 1 | -1): void {
  const selId = state.selectedSegmentId();
  if (!selId) {
    state.notify("info", "Select a subtitle line first (, / . nudges it)");
    return;
  }
  const fps = safeFrameRate(state.project().media.fps);
  const frameMs = Math.max(1, Math.round(1000 / fps));
  state.closeOverlays();
  state.pushUndo(`Nudge subtitle ${dir > 0 ? "+" : "−"}1 frame`);
  state.setTranscript((tr) => {
    const nextList = [...tr.segments];
    const at = nextList.findIndex((s) => s.id === selId);
    if (at < 0) return tr;
    nextList[at] = shiftTranscriptSegment(nextList[at], dir * frameMs);
    return { ...tr, segments: nextList };
  });
  state.notify(
    "info",
    `Nudged subtitle ${dir > 0 ? "+" : "−"}1 frame — Ctrl/⌘+Z to undo`
  );
}

/**
 * Splits the selected subtitle at the playhead when it lands inside the cue, else at its
 * word midpoint (palette command + S key).
 */
function splitSelectedSegment(state: StudioState): void {
  const segs = state.transcript().segments;
  const selId = state.selectedSegmentId();
  const idx = selId ? segs.findIndex((s) => s.id === selId) : -1;
  const cur = idx >= 0 ? segs[idx] : undefined;
  if (!cur) {
    state.notify("info", "Select a subtitle line first (S splits it)");
    return;
  }
  const atPlayhead = splitTranscriptSegmentAtMs(cur, newUuid(), state.currentMs());
  const parts = atPlayhead ?? splitTranscriptSegment(cur, newUuid());
  if (!parts) {
    state.notify("info", "Need at least two words to split a subtitle");
    return;
  }
  state.pushUndo(atPlayhead ? "Split subtitle at playhead" : "Split subtitle line");
  // A beep arm or manual PII override on the line transfers to the new right
  // half, so splitting a redacted line never un-redacts half of it.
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
      ? "Split subtitle at playhead — Ctrl/⌘+Z to undo"
      : "Split subtitle segment — Ctrl/⌘+Z to undo"
  );
}

/** Merges the selected subtitle line with the one below it (palette command + X key). */
function mergeSelectedSegment(state: StudioState): void {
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
  state.notify("info", "Merged with next segment — Ctrl/⌘+Z to undo");
}

function buildCommands(state: StudioState): PaletteCommand[] {
  const gotoMode = (mode: Parameters<typeof state.setMode>[0]): (() => void) =>
    () => {
      state.closeOverlays();
      state.setMode(mode);
    };

  // Undo / Redo name the step they act on, exactly like the toolbar buttons and
  // the toast they raise, so the palette never lags behind the edit just made.
  const undoStep = () =>
    resolveHistoryAffordance({
      direction: "undo",
      label: state.undoStack().at(-1)?.label,
      depth: state.undoStack().length,
    }).name;
  const redoStep = () =>
    resolveHistoryAffordance({
      direction: "redo",
      label: state.redoStack().at(-1)?.label,
      depth: state.redoStack().length,
    }).name;

  return [
    // Go to
    {
      id: "open-media",
      title: "Open media file…",
      keywords: "import video audio browse pick file open",
      section: "Go to",
      hint: "⌘O",
      run: () => {
        state.closeOverlays();
        triggerOpenMedia(state);
      },
    },
    {
      id: "load-demo",
      title: "Load demo project",
      keywords: "sample example sandbox composite preview",
      section: "Go to",
      run: () => {
        state.closeOverlays();
        state.loadDemo();
      },
    },
    {
      id: "go-subtitles",
      title: "Go to Subtitles editor",
      keywords: "transcript captions srt text diff",
      section: "Go to",
      hint: "1",
      run: gotoMode("subtitles"),
    },
    {
      id: "go-shield",
      title: "Go to Privacy Shield",
      keywords: "blur redact plates faces pii privacy vision",
      section: "Go to",
      hint: "2",
      run: gotoMode("shield"),
    },
    {
      id: "go-glossary",
      title: "Go to Personal Glossary",
      keywords: "terms corrections vocabulary hotwords",
      section: "Go to",
      hint: "3",
      run: gotoMode("glossary"),
    },
    {
      id: "go-media",
      title: "Go to Media library",
      keywords: "recent projects library media inspector",
      section: "Go to",
      hint: "4",
      run: gotoMode("media"),
    },
    {
      id: "go-settings",
      title: "Open Settings",
      keywords: "preferences options theme locale models telemetry",
      section: "Go to",
      hint: "⌘,",
      run: gotoMode("settings"),
    },

    // Edit
    {
      id: "save-workspace",
      title: "Save workspace to SQLite",
      keywords: "persist save project store",
      section: "Edit",
      hint: "⌘S",
      run: () => {
        state.closeOverlays();
        void state.persistWorkspaceNow(false);
      },
    },
    {
      id: "export",
      title: "Export…",
      keywords: "srt ass fcpxml edl xml mp4 burn in subtitle redaction",
      section: "Edit",
      hint: "⌘E",
      run: () => {
        const cur = state.showExportDrawer();
        state.closeOverlays();
        state.setShowExportDrawer(!cur);
      },
    },
    {
      id: "copy-subtitle-text",
      title: "Copy selected subtitle text",
      keywords: "clipboard copy caption line text subtitle",
      section: "Edit",
      hint: "C / ⌘C",
      run: () => {
        state.closeOverlays();
        void state.copySelectedSegmentText();
      },
    },
    {
      id: "replace-in-subtitles",
      title: "Find & replace in subtitles…",
      keywords: "replace find swap swap text search filter subtitle typo rename one click undo",
      section: "Edit",
      hint: "⌘⌥F",
      run: () => {
        state.closeOverlays();
        state.openSubtitleReplace();
      },
    },
    {
      id: "toggle-subtitle-beep",
      title: "Toggle audio beep/mute on selected subtitle",
      keywords: "beep censor mute redact pii spoken audio bleep bleeped segment privacy",
      section: "Edit",
      hint: "B",
      run: () => {
        state.closeOverlays();
        state.toggleBeepForSelectedSegment();
      },
    },
    {
      id: "arm-all-spoken-pii",
      title: "Arm audio redaction on all spoken PII lines",
      keywords: "beep all mute all censor redact pii spoken audio bleep every line privacy arm one click",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.armAllSpokenPii();
      },
    },
    {
      id: "disarm-all-spoken-pii",
      title: "Disarm audio redaction on all armed spoken PII lines",
      keywords: "disarm all clear remove unarm beep mute censor redact pii spoken audio bleep every line privacy one click undo beep-all",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.disarmAllSpokenPii();
      },
    },
    {
      id: "jump-next-spoken-pii",
      title: "Jump to next spoken-PII line",
      keywords: "jump next spoken pii flag flagged sensitive line seek playhead review beep cue forward p",
      section: "Edit",
      hint: "P",
      run: () => {
        state.closeOverlays();
        state.jumpToAdjacentSpokenPii(1);
      },
    },
    {
      id: "jump-prev-spoken-pii",
      title: "Jump to previous spoken-PII line",
      keywords: "jump previous back spoken pii flag flagged sensitive line seek playhead review beep cue backward shift p",
      section: "Edit",
      hint: "⇧P",
      run: () => {
        state.closeOverlays();
        state.jumpToAdjacentSpokenPii(-1);
      },
    },
    {
      id: "jump-next-shield-track",
      title: "Jump to next privacy track",
      keywords: "jump next privacy shield track flag redaction face plate qr screen pii seek playhead review forward g",
      section: "Edit",
      hint: "G",
      run: () => {
        state.closeOverlays();
        state.jumpToAdjacentShieldTrack(1);
      },
    },
    {
      id: "jump-prev-shield-track",
      title: "Jump to previous privacy track",
      keywords: "jump previous back privacy shield track flag redaction face plate qr screen pii seek playhead review backward shift g",
      section: "Edit",
      hint: "⇧G",
      run: () => {
        state.closeOverlays();
        state.jumpToAdjacentShieldTrack(-1);
      },
    },
    {
      id: "blur-all-shield-tracks",
      title: "Blur all privacy tracks that are not blurred yet",
      keywords: "blur all redact shield privacy track face plate pii qr unblurred one click undo vision",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.blurAllShieldTracks();
      },
    },
    {
      id: "disarm-all-shield-tracks",
      title: "Stop blurring all privacy tracks at once",
      keywords: "disarm all unblur stop blur shield privacy track face plate pii qr one click undo vision",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.disarmAllShieldTracks();
      },
    },
    {
      id: "nudge-subtitle-earlier",
      title: "Nudge selected subtitle earlier (1 frame)",
      keywords: "nudge retime shift earlier left timing sync subtitle",
      section: "Edit",
      hint: ",",
      run: () => nudgeSelectedSegment(state, -1),
    },
    {
      id: "nudge-subtitle-later",
      title: "Nudge selected subtitle later (1 frame)",
      keywords: "nudge retime shift later right timing sync subtitle",
      section: "Edit",
      hint: ".",
      run: () => nudgeSelectedSegment(state, 1),
    },
    {
      id: "move-subtitle-up",
      title: "Move selected subtitle up",
      keywords: "move reorder swap up earlier line subtitle timeline",
      section: "Edit",
      hint: "Alt+↑",
      run: () => {
        state.closeOverlays();
        const selId = state.selectedSegmentId();
        if (selId) state.moveSegmentById(selId, -1);
        else state.notify("info", "Select a subtitle line first");
      },
    },
    {
      id: "move-subtitle-down",
      title: "Move selected subtitle down",
      keywords: "move reorder swap down later line subtitle timeline",
      section: "Edit",
      hint: "Alt+↓",
      run: () => {
        state.closeOverlays();
        const selId = state.selectedSegmentId();
        if (selId) state.moveSegmentById(selId, 1);
        else state.notify("info", "Select a subtitle line first");
      },
    },
    {
      id: "split-subtitle",
      title: "Split selected subtitle",
      keywords: "split divide cut line caption subtitle word midpoint",
      section: "Edit",
      hint: "S",
      run: () => {
        state.closeOverlays();
        splitSelectedSegment(state);
      },
    },
    {
      id: "merge-subtitle",
      title: "Merge selected subtitle with next",
      keywords: "merge join combine line caption subtitle next",
      section: "Edit",
      hint: "X",
      run: () => {
        state.closeOverlays();
        mergeSelectedSegment(state);
      },
    },
    {
      id: "duplicate-subtitle",
      title: "Duplicate selected subtitle",
      keywords: "duplicate copy clone repeat selected line caption subtitle below",
      section: "Edit",
      hint: "⌘D",
      run: () => {
        const selId = state.selectedSegmentId();
        if (!selId) {
          state.notify("info", "Select a subtitle line first (Ctrl/⌘+D duplicates it)");
          return;
        }
        state.closeOverlays();
        state.duplicateSegmentById(selId);
      },
    },
    {
      id: "insert-subtitle-line",
      title: "Insert new subtitle line at playhead",
      keywords: "insert add new create blank empty cue line subtitle missed asr transcribe type words",
      section: "Edit",
      hint: "I",
      run: () => {
        state.closeOverlays();
        state.insertSubtitleCueAtPlayhead();
      },
    },
    {
      id: "retime-all-subtitles",
      title: "Shift all subtitle timing…",
      keywords: "retime shift sync offset drift av sync all subtitles timing adjust ms",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.setShowRetimeSheet(true);
      },
    },
    {
      id: "dedupe-consecutive-subtitles",
      title: "Remove consecutive duplicate subtitle lines",
      keywords: "dedupe duplicate repeat stutter clean remove consecutive subtitle dups",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.dedupeSubtitleSegments();
      },
    },
    {
      id: "merge-split-subtitles",
      title: "Merge subtitle lines split mid-sentence",
      keywords: "merge split combine join sentence asr seam fragment breath cleanup subtitle lines",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.mergeSplitSubtitleLines();
      },
    },
    {
      id: "fix-subtitle-overlaps",
      title: "Fix overlapping subtitle timings",
      keywords: "overlap overlapping collision conflict trim clamp retime subtitle cues timings fix",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.resolveSubtitleOverlaps();
      },
    },
    {
      id: "fix-subtitle-minimum-duration",
      title: "Hold flash-short subtitle lines on screen (minimum duration)",
      keywords: "short short cue flash min minimum duration on screen quick blink retime extend subtitle fix",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.fixTooShortSubtitleDurations();
      },
    },
    {
      id: "fix-subtitle-reading-speed",
      title: "Extend too-fast subtitle lines (reading speed)",
      keywords: "fast reading speed cps too fast quick flash retime extend duration subtitle fix",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.fixTooFastSubtitleDurations();
      },
    },
    {
      id: "wrap-long-subtitle-lines",
      title: "Re-wrap over-long subtitle lines",
      keywords: "long line wrap rewrap width chars characters 42 overflow caption fix subtitle",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.fixLongSubtitleLines();
      },
    },
    {
      id: "capitalize-subtitle-lines",
      title: "Capitalize first letter of subtitle lines",
      keywords: "capitalize capitalisation uppercase lower case letter asr clean fix sentence start",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.capitalizeSubtitleLines();
      },
    },
    {
      id: "strip-subtitle-fillers",
      title: "Strip speech filler words (uh, um, er)",
      keywords: "filler filler word uh um er hm strip remove clean spoken pause transcript subtitle fix",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.stripFillerWords();
      },
    },
    {
      id: "tidy-auto-cut-spans",
      title: "Merge overlapping Smart Auto-Cut spans",
      keywords: "auto cut tidy merge overlap overlapping spans silence bad take manual cut clean dedupe regions one chip seconds cut",
      section: "Edit",
      run: () => {
        state.closeOverlays();
        state.tidyAutoCutSpans();
      },
    },
    {
      id: "undo",
      title: undoStep(),
      keywords: "revert rollback history",
      section: "Edit",
      hint: "⌘Z",
      run: () => {
        state.closeOverlays();
        state.undo();
      },
    },
    {
      id: "redo",
      title: redoStep(),
      keywords: "restore history",
      section: "Edit",
      hint: "⌘⇧Z",
      run: () => {
        state.closeOverlays();
        state.redo();
      },
    },
    {
      id: "edit-history",
      title: "Show edit history…",
      keywords: "undo redo steps jump revert history panel timeline",
      section: "Edit",
      hint: HISTORY_PANEL_SHORTCUT,
      run: () => {
        state.closeOverlays();
        state.setShowHistorySheet(true);
      },
    },

    // Playback
    {
      id: "play-pause",
      title: "Play / Pause",
      keywords: "space playback timeline",
      section: "Playback",
      hint: "Space",
      run: () => {
        state.closeOverlays();
        state.togglePlay();
      },
    },
    {
      id: "preview-selected-subtitle",
      title: "Preview selected subtitle",
      keywords: "play segment line enter preview caption playback check sync",
      section: "Playback",
      hint: "Enter",
      run: () => {
        state.closeOverlays();
        state.playSelectedSegment();
      },
    },
    {
      id: "toggle-loop-playback",
      title: "Toggle loop playback",
      keywords: "loop repeat wrap seamless r playback timeline",
      section: "Playback",
      hint: "R",
      run: () => {
        state.closeOverlays();
        const next = !state.loopPlayback();
        state.setLoopPlayback(next);
        state.notify(
          "info",
          next ? "Loop playback on" : "Loop playback off"
        );
      },
    },
    {
      id: "set-loop-point-a",
      title: "Set A/B loop point A at playhead",
      keywords: "loop ab region passage repeat review beep pii check set in mark a",
      section: "Playback",
      hint: "{",
      run: () => {
        state.closeOverlays();
        state.setABLoopPointAtPlayhead("a");
      },
    },
    {
      id: "set-loop-point-b",
      title: "Set A/B loop point B at playhead",
      keywords: "loop ab region passage repeat review beep pii check set out mark b",
      section: "Playback",
      hint: "}",
      run: () => {
        state.closeOverlays();
        state.setABLoopPointAtPlayhead("b");
      },
    },
    {
      id: "clear-ab-loop",
      title: "Clear A/B loop",
      keywords: "loop ab region clear remove cancel reset stop repeating passage",
      section: "Playback",
      run: () => {
        state.closeOverlays();
        state.clearABLoop();
      },
    },
    {
      id: "toggle-preview-mute",
      title: "Mute / unmute preview audio",
      keywords: "mute unmute volume audio sound silent v playback preview",
      section: "Playback",
      hint: "V",
      run: () => {
        state.closeOverlays();
        const next = !state.previewMuted();
        if (!next && state.settings().previewVolume <= 0) {
          // Unmuting into a zeroed slider would stay silent; restore full level.
          state.setPreviewVolume(1);
        }
        state.setPreviewMuted(next);
        state.notify(
          "info",
          next
            ? "Preview audio muted"
            : `Preview audio on at ${previewVolumePercent(state.settings().previewVolume)}%`
        );
      },
    },
    {
      id: "rewind-1s",
      title: "Jump back 1 second",
      keywords: "j rewind back earlier",
      section: "Playback",
      hint: "J",
      run: () => {
        state.closeOverlays();
        state.seekMs(Math.max(0, state.currentMs() - 1_000));
      },
    },
    {
      id: "forward-1s",
      title: "Jump forward 1 second",
      keywords: "l arrow right forward later skip ahead playback transport",
      section: "Playback",
      hint: "→",
      run: () => {
        state.closeOverlays();
        const dur = Math.max(1, state.project().media.duration_ms);
        state.seekMs(clampSeekMs(state.currentMs() + 1_000, dur));
      },
    },
    {
      id: "jump-to-start",
      title: "Jump to start of timeline",
      keywords: "home beginning start rewind first frame playback transport",
      section: "Playback",
      hint: "Home",
      run: () => {
        state.closeOverlays();
        state.seekMs(0);
      },
    },
    {
      id: "jump-to-end",
      title: "Jump to end of timeline",
      keywords: "end last final tail finish playback transport",
      section: "Playback",
      hint: "End",
      run: () => {
        state.closeOverlays();
        // Same end-of-timeline target as the End key and the transport
        // capsule's "Jump to end" button, so click and palette never disagree.
        state.seekMs(
          resolveTimelineEndMs(state.project().media.duration_ms)
        );
      },
    },

    // View
    {
      id: "toggle-theme",
      title: "Switch light / dark theme",
      keywords: "appearance dark light mode contrast",
      section: "View",
      hint: "⌘⇧L",
      run: () => {
        state.closeOverlays();
        state.toggleTheme();
      },
    },
    {
      id: "toggle-diffs",
      title: "Toggle inline diff view",
      keywords: "diff asr llm draft comparison",
      section: "View",
      hint: "D",
      run: () => {
        state.closeOverlays();
        state.setShowDiffs(!state.showDiffs());
      },
    },
    {
      id: "toggle-masks",
      title: "Toggle blur masks on stage",
      keywords: "masks overlay redaction preview visibility",
      section: "View",
      hint: "M",
      run: () => {
        state.closeOverlays();
        state.setShowMasks(!state.showMasks());
      },
    },
    {
      id: "toggle-subtitles-overlay",
      title: "Toggle subtitles overlay",
      keywords: "captions burn preview visibility",
      section: "View",
      run: () => {
        state.closeOverlays();
        state.setShowSubtitlesOverlay(!state.showSubtitlesOverlay());
      },
    },
    {
      id: "toggle-zero-leak",
      title: "Toggle zero-leak safety margin",
      keywords: "padding margin boxes tracks shield",
      section: "View",
      run: () => {
        state.closeOverlays();
        state.setShowZeroLeakMargin(!state.showZeroLeakMargin());
      },
    },
    {
      id: "zoom-in",
      title: "Timeline zoom in",
      keywords: "magnify scale bigger",
      section: "View",
      hint: "⌘+",
      run: () => {
        state.closeOverlays();
        state.setTimelineZoom(Math.min(240, state.timelineZoom() + 20));
      },
    },
    {
      id: "zoom-out",
      title: "Timeline zoom out",
      keywords: "shrink scale smaller",
      section: "View",
      hint: "⌘−",
      run: () => {
        state.closeOverlays();
        state.setTimelineZoom(Math.max(32, state.timelineZoom() - 20));
      },
    },
    {
      id: "zoom-reset",
      title: "Reset timeline zoom to default",
      keywords: "zoom reset default 100 restore",
      section: "View",
      hint: "⌘0",
      run: () => {
        state.closeOverlays();
        state.setTimelineZoom(
          resolveZoomReset(state.settings().defaultTimelineZoom)
        );
      },
    },
    {
      id: "zoom-fit",
      title: "Fit timeline to view",
      keywords: "zoom fit whole entire timeline viewport screen",
      section: "View",
      hint: "0",
      run: () => {
        state.closeOverlays();
        state.fitTimelineToView();
      },
    },

    // Help
    {
      id: "shortcuts",
      title: "Show keyboard shortcuts",
      keywords: "help keys hotkeys cheatsheet",
      section: "Help",
      hint: "?",
      run: () => {
        state.closeOverlays();
        state.setShowShortcutsModal(true);
      },
    },
  ];
}

export const CommandPalette: Component = () => {
  const state = useStudio();
  const trapFocus = useFocusTrap();
  const [query, setQuery] = createSignal("");
  const [activeIndex, setActiveIndex] = createSignal(0);

  // Flat render rows (section headers + commands with stable indices) built from
  // the ranked match list, so keyboard navigation matches the visible order.
  const rows = createMemo<PaletteRow[]>(() => {
    const q = query().trim().toLowerCase();
    const recentIds = normalizeRecentCommandIds(state.settings().recentCommandIds);
    const ordered = orderPaletteEntries(buildCommands(state), q, recentIds);

    const out: PaletteRow[] = [];
    let lastSection: string | null = null;
    for (const [index, row] of ordered.entries()) {
      // `row.section` is only set for the Recent-section override; otherwise the
      // command's own section header is used.
      const section = row.section ?? row.entry.section;
      if (section !== lastSection) {
        out.push({ kind: "section", section });
        lastSection = section;
      }
      out.push({ kind: "cmd", cmd: row.entry, index });
    }
    return out;
  });

  const matchCount = createMemo(
    () => rows().filter((r) => r.kind === "cmd").length
  );

  // Reset the highlight on a new query and keep it inside bounds.
  createEffect(
    on(query, () => {
      setActiveIndex(0);
    })
  );
  createEffect(
    on(matchCount, (count) => {
      setActiveIndex((prev) => (count === 0 ? 0 : Math.min(prev, count - 1)));
    })
  );

  // Keep the highlighted row visible while arrowing through long lists.
  createEffect(
    on(activeIndex, (idx) => {
      const el = document.querySelector<HTMLElement>(
        `[data-palette-index="${idx}"]`
      );
      el?.scrollIntoView({ block: "nearest" });
    })
  );

  function runCommand(cmd: PaletteCommand): void {
    setQuery("");
    state.recordCommandUsage(cmd.id);
    cmd.run();
  }

  function move(delta: number): void {
    const count = matchCount();
    if (count === 0) return;
    setActiveIndex((prev) => (prev + delta + count) % count);
  }

  const onInputKeyDown = (evt: KeyboardEvent) => {
    if (evt.key === "ArrowDown") {
      evt.preventDefault();
      move(1);
    } else if (evt.key === "ArrowUp") {
      evt.preventDefault();
      move(-1);
    } else if (evt.key === "Enter") {
      evt.preventDefault();
      const cmd = rows().find(
        (r) => r.kind === "cmd" && r.index === activeIndex()
      );
      if (cmd && cmd.kind === "cmd") runCommand(cmd.cmd);
    }
  };

  return (
    <Show when={state.showCommandPalette()}>
      <div
        class="tc-backdrop"
        onClick={() => state.setShowCommandPalette(false)}
      />
      <div
        class="tc-palette tc-glass-thick"
        role="dialog"
        aria-modal="true"
        aria-label="Command Palette"
        ref={trapFocus}
      >
        <div class="tc-palette__search">
          <input
            class="tc-palette__input"
            type="text"
            placeholder="Type a command… (e.g. export, blur, glossary)"
            value={query()}
            data-autofocus
            onInput={(e) => setQuery(e.currentTarget.value)}
            onKeyDown={onInputKeyDown}
            aria-label="Search commands"
          />
          <button
            class="tc-btn tc-btn--ghost tc-btn--icon"
            onClick={() => state.setShowCommandPalette(false)}
            aria-label="Close command palette"
          >
            <IconClose />
          </button>
        </div>

        <div class="tc-palette__list">
          <Show
            when={matchCount() > 0}
            fallback={
              <div class="tc-palette__empty">
                No commands match “{query()}”.
              </div>
            }
          >
            <For each={rows()}>
              {(row) =>
                row.kind === "section" ? (
                  <div class="tc-palette__section">{row.section}</div>
                ) : (
                  <button
                    class="tc-palette__item"
                    classList={{
                      "tc-palette__item--active": row.index === activeIndex(),
                    }}
                    data-palette-index={row.index}
                    onMouseEnter={() => setActiveIndex(row.index)}
                    onClick={() => runCommand(row.cmd)}
                  >
                    <span class="tc-palette__item-title">{row.cmd.title}</span>
                    <Show when={row.cmd.hint}>
                      <span class="tc-kbd">{row.cmd.hint}</span>
                    </Show>
                  </button>
                )
              }
            </For>
          </Show>
        </div>

        <div class="tc-palette__foot">
          <span>
            <span class="tc-kbd">↑↓</span> navigate
          </span>
          <span>
            <span class="tc-kbd">↵</span> run
          </span>
          <span>
            <span class="tc-kbd">esc</span> close
          </span>
        </div>
      </div>
    </Show>
  );
};