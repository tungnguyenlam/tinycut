import {
  For,
  Show,
  createEffect,
  createMemo,
  createSignal,
  on,
  onMount,
  type Component,
} from "solid-js";
import type { TranscriptSegment } from "../bindings";
import { commands, isTauriRuntime } from "../bridge";
import {
  SPOKEN_PII_CATEGORIES,
  collectUnarmedSpokenPii,
  collectArmedSpokenPii,
  computeSubtitleCps,
  computeThreeWayDiff,
  countConsecutiveDuplicateLines,
  countFillersInText,
  countCapitalizableLines,
  countLongSubtitleLines,
  countOverlappingSubtitles,
  countSplitLineMerges,
  countTooFastSubtitles,
  countSearchMatches,
  countTooShortSubtitles,
  describeSubtitleImport,
  findSearchMatches,
  foldForSearch,
  formatGlossaryAppliedToast,
  formatSegTime,
  glossaryHitsAcrossTranscript,
  mergeTranscriptSegments,
  parseSubtitleImport,
  resizeSegmentToReadingSpeed,
  RECOMMENDED_MAX_CPS,
  RECOMMENDED_MAX_LINE_CHARS,
  RECOMMENDED_MIN_CUE_DURATION_MS,
  resolveSpokenPii,
  sanitizeSpeakerLabel,
  splitTranscriptSegment,
  stepMatchCursor,
  stripFillersText,
} from "../domainExt";
import { newUuid, sampleTranscript, useStudio } from "../state";
import { spokenPiiOptionsFromSettings } from "../settings";
import {
  IconChevronDown,
  IconClipboard,
  IconClose,
  IconDuplicate,
  IconEdit,
  IconMerge,
  IconPlus,
  IconScissors,
  IconSearch,
  IconSparkle,
  IconSubtitles,
  IconUpload,
  IconVolumeOff,
} from "./Icons";
import { EmptyState } from "./EmptyState";
import { ManualEditBanner } from "./ManualEditBanner";

/**
 * Vietnamese-IME-safe textarea (Telex/VNI/IBus/macOS IME).
 * Never overwrites `el.value` while `isComposing` is active, and defers
 * reactive transcript updates until composition commits.
 */
const ImeSafeTextarea: Component<{
  value: string;
  onFocus: () => void;
  onBlur: (finalValue: string, changedSinceFocus: boolean) => void;
  onCommit: (nextValue: string) => void;
}> = (props) => {
  let el: HTMLTextAreaElement | undefined;
  let composing = false;
  let valueAtFocus = "";

  onMount(() => {
    if (el) {
      el.value = props.value;
    }
  });

  createEffect(() => {
    const v = props.value;
    if (el && !composing && el.value !== v) {
      el.value = v;
    }
  });

  return (
    <textarea
      ref={el}
      class="tc-textarea"
      rows={2}
      onClick={(e) => e.stopPropagation()}
      onFocus={(e) => {
        valueAtFocus = e.currentTarget.value;
        props.onFocus();
      }}
      onCompositionStart={() => {
        composing = true;
      }}
      onCompositionEnd={(e) => {
        composing = false;
        props.onCommit(e.currentTarget.value);
      }}
      onInput={(e) => {
        if (!composing && !e.isComposing) {
          props.onCommit(e.currentTarget.value);
        }
      }}
      onBlur={(e) => {
        composing = false;
        const finalVal = e.currentTarget.value;
        props.onBlur(finalVal, finalVal.trim() !== valueAtFocus.trim());
      }}
    />
  );
};

/**
 * Inline timing & speaker editor for the active subtitle segment.
 * Commits timing on blur or Enter with `end_ms > start_ms` validation.
 */
const SegmentTimingEditor: Component<{
  segment: TranscriptSegment;
  durationMs: number;
  /** Next cue's start (ms) so suggestions never spill into it; undefined = last cue. */
  nextStartMs?: number;
  onFocusField: () => void;
  onBlurField: () => void;
  onCommitTiming: (startMs: number, endMs: number) => void;
  onCommitSpeaker: (speaker: string | null) => void;
}> = (props) => {
  const [startDraft, setStartDraft] = createSignal(
    (props.segment.start_ms / 1000).toFixed(2)
  );
  const [endDraft, setEndDraft] = createSignal(
    (props.segment.end_ms / 1000).toFixed(2)
  );
  const [speakerDraft, setSpeakerDraft] = createSignal(
    props.segment.speaker ?? ""
  );
  // Reading-speed suggestion shown after the user retimes the cue by hand:
  // "fit to text" stretches (never shortens) the cue to read comfortably at
  // the ~17 cps guideline, capped at the next cue's start / media duration.
  const [suggestEndMs, setSuggestEndMs] = createSignal<number | null>(null);
  const suggestion = createMemo(() => {
    const target = suggestEndMs();
    if (target === null || target <= props.segment.end_ms) return null;
    return target;
  });
  let editingStart = false;
  let editingEnd = false;
  let editingSpeaker = false;

  // External cue changes (undo/redo, one-click fix, split) keep the drafts in
  // sync via the per-field effects above; a pending suggestion survives when it
  // still fits the new timings and clears once it no longer would extend.
  createEffect(
    on(
      () => `${props.segment.start_ms}:${props.segment.end_ms}:${props.segment.text}`,
      () => {
        const target = suggestEndMs();
        if (target !== null && target <= props.segment.end_ms) setSuggestEndMs(null);
      }
    )
  );

  createEffect(() => {
    const s = (props.segment.start_ms / 1000).toFixed(2);
    if (!editingStart) setStartDraft(s);
  });

  createEffect(() => {
    const e = (props.segment.end_ms / 1000).toFixed(2);
    if (!editingEnd) setEndDraft(e);
  });

  createEffect(() => {
    const sp = props.segment.speaker ?? "";
    if (!editingSpeaker) setSpeakerDraft(sp);
  });

  function commitTimes(): void {
    const sSec = Number.parseFloat(startDraft().trim());
    const eSec = Number.parseFloat(endDraft().trim());
    const maxDur = Math.max(100, props.durationMs);

    // Manual retime accepted (or attempted): evaluate the reading-speed fit
    // for the committed start so the user can stretch the cue with one click.
    if (Number.isFinite(sSec) && sSec >= 0) {
      const startMs = Math.max(0, Math.min(maxDur, Math.round(sSec * 1000)));
      const room = Math.min(
        maxDur,
        (props.nextStartMs ?? Number.POSITIVE_INFINITY) - 1
      );
      const fit = resizeSegmentToReadingSpeed(
        {
          ...props.segment,
          start_ms: startMs,
          end_ms: props.segment.end_ms,
        },
        room
      );
      setSuggestEndMs(fit ? fit.newEndMs : null);
    } else {
      setSuggestEndMs(null);
    }

    if (!Number.isFinite(sSec) || !Number.isFinite(eSec) || sSec < 0 || eSec <= 0) {
      setStartDraft((props.segment.start_ms / 1000).toFixed(2));
      setEndDraft((props.segment.end_ms / 1000).toFixed(2));
      return;
    }

    const nextStart = Math.max(0, Math.min(maxDur, Math.round(sSec * 1000)));
    const nextEnd = Math.max(0, Math.min(maxDur, Math.round(eSec * 1000)));

    if (nextEnd <= nextStart) {
      setStartDraft((props.segment.start_ms / 1000).toFixed(2));
      setEndDraft((props.segment.end_ms / 1000).toFixed(2));
      props.onCommitTiming(nextStart, nextEnd);
      return;
    }

    if (
      nextStart !== props.segment.start_ms ||
      nextEnd !== props.segment.end_ms
    ) {
      props.onCommitTiming(nextStart, nextEnd);
    }
    setStartDraft((nextStart / 1000).toFixed(2));
    setEndDraft((nextEnd / 1000).toFixed(2));
  }

  function commitSpeaker(): void {
    // Clamp the typed label into the voice-span contract every TinyCut
    // consumer enforces (`isSafeVoiceSpanName` / Rust `safe_vtt_voice`):
    // angle brackets and control characters stripped, trimmed, clipped to 64
    // code points. Without this the editor could store a label the WebVTT
    // `<v Name>` span silently drops and the TinyCut JSON round-trip nulls.
    const nextSpeaker = sanitizeSpeakerLabel(speakerDraft());
    if (nextSpeaker !== props.segment.speaker) {
      props.onCommitSpeaker(nextSpeaker);
    } else {
      // Nothing to persist (a cosmetic edit, e.g. extra spaces): snap the
      // field back to the stored label so the input never shows text that
      // differs from what every export will carry.
      setSpeakerDraft(nextSpeaker ?? "");
    }
  }

  return (
    <div class="tc-timing-row" onClick={(e) => e.stopPropagation()}>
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
            if (e.key === "Enter" && !e.isComposing) {
              e.currentTarget.blur();
            }
          }}
          onBlur={() => {
            editingStart = false;
            commitTimes();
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
            if (e.key === "Enter" && !e.isComposing) {
              e.currentTarget.blur();
            }
          }}
          onBlur={() => {
            editingEnd = false;
            commitTimes();
            props.onBlurField();
          }}
        />
      </label>

      <label class="tc-timing-field tc-timing-field--speaker">
        <span class="tc-timing-field__label">Speaker</span>
        <input
          type="text"
          class="tc-input tc-timing-input"
          placeholder="Host"
          value={speakerDraft()}
          onFocus={() => {
            editingSpeaker = true;
            props.onFocusField();
          }}
          onInput={(e) => setSpeakerDraft(e.currentTarget.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.isComposing) {
              e.currentTarget.blur();
            }
          }}
          onBlur={() => {
            editingSpeaker = false;
            commitSpeaker();
            props.onBlurField();
          }}
        />
      </label>
      <Show when={suggestion() !== null}>
        <button
          class="tc-btn tc-btn--ghost tc-btn--sm tc-cps-suggest"
          title="Stretch the cue to read comfortably at the recommended reading speed (never shorter, never past the next cue)."
          onClick={(e) => {
            e.stopPropagation();
            const target = suggestion();
            if (target === null) return;
            setSuggestEndMs(null);
            props.onCommitTiming(props.segment.start_ms, target);
          }}
        >
          ⚡ Fit end to text → {formatSegTime(suggestion() ?? 0)}
        </button>
      </Show>
    </div>
  );
};

/**
 * Renders subtitle text with the active search query highlighted via <mark>,
 * so filtered rows show *why* they matched. Non-matching text is untouched.
 */
const HighlightedText: Component<{ text: string; query: string }> = (props) => {
  const parts = createMemo(() => {
    const text = props.text;
    const ranges = findSearchMatches(text, props.query);
    if (ranges.length === 0) return [text];
    const out: Array<string | { start: number; end: number }> = [];
    let cursor = 0;
    for (const r of ranges) {
      if (r.start > cursor) out.push(text.slice(cursor, r.start));
      out.push(r);
      cursor = r.end;
    }
    if (cursor < text.length) out.push(text.slice(cursor));
    return out;
  });
  return (
    <>
      <For each={parts()}>
        {(part) =>
          typeof part === "string" ? (
            part
          ) : (
            <mark class="tc-search-hit">{props.text.slice(part.start, part.end)}</mark>
          )
        }
      </For>
    </>
  );
};

export const SubtitlesInspector: Component = () => {
  const state = useStudio();

  let undoPushedForSegId: string | null = null;
  let searchInputEl: HTMLInputElement | undefined;
  let subtitleImportInput: HTMLInputElement | undefined;

  const segments = () => state.transcript().segments;
  const busy = () => state.busyJob() !== null;
  const filterQ = () => state.subFilter().trim().toLowerCase();

  const totalFillers = createMemo(() => {
    if (!state.settings().enableFillerDetection) return 0;
    return segments().reduce((acc, s) => acc + countFillersInText(s.text), 0);
  });
  // Consecutive identical lines (ASR stutter takes) the "Dups" button would clean.
  const dupCount = createMemo(() => countConsecutiveDuplicateLines(segments()));
  // Adjacent cues that are really one sentence split by the ASR pass.
  const splitCount = createMemo(() => countSplitLineMerges(segments()));
  const capCount = createMemo(() => countCapitalizableLines(segments()));
  // Cues whose time windows collide (a player would double-render or drop lines).
  const overlapCount = createMemo(() => countOverlappingSubtitles(segments()));
  // Cues that flash by faster than the recommended comfortable reading speed.
  const tooFastCount = createMemo(() => countTooFastSubtitles(segments()));
  // Cues that vanish in under the recommended minimum on-screen duration.
  const tooShortCount = createMemo(() =>
    countTooShortSubtitles(segments())
  );
  // Cues with lines longer than the recommended caption width (~42 chars).
  const longCount = createMemo(() => countLongSubtitleLines(segments()));
  const piiOpts = createMemo(() => spokenPiiOptionsFromSettings(state.settings()));
  const piiCount = createMemo(
    () =>
      segments().filter(
        (s) =>
          resolveSpokenPii(s.id, s.text, state.spokenPiiOverrides(), piiOpts())
            .kind !== null
      ).length
  );
  // Sensitive lines still speaking aloud — the "Beep all" one-click redaction.
  const unarmedPiiCount = createMemo(
    () =>
      collectUnarmedSpokenPii(
        segments(),
        state.spokenPiiOverrides(),
        Array.from(state.beepedSegments()),
        piiOpts()
      ).length
  );
  // Sensitive lines already armed — the "Disarm all" one-click reversal of Beep-all.
  const armedPiiCount = createMemo(
    () =>
      collectArmedSpokenPii(
        segments(),
        state.spokenPiiOverrides(),
        Array.from(state.beepedSegments()),
        piiOpts()
      ).length
  );
  const [newPiiCategory, setNewPiiCategory] = createSignal<string>(
    SPOKEN_PII_CATEGORIES[0]
  );

  const expandedId = createMemo(() => {
    const sel = state.selectedSegmentId();
    if (sel) return sel;
    const ms = state.currentMs();
    return (
      segments().find((s) => ms >= s.start_ms && ms <= s.end_ms)?.id ?? null
    );
  });

  // Keep the line being spoken visible while playback advances through the transcript.
  createEffect(
    on(expandedId, (id) => {
      if (!id || !state.playing() || !state.settings().autoFollowPlayhead) return;
      const row = document.querySelector<HTMLElement>(
        `.tc-row[data-seg-id="${CSS.escape(id)}"]`
      );
      row?.scrollIntoView({ block: "nearest", behavior: "smooth" });
    })
  );

  async function onTranscribe(): Promise<void> {
    const media = state.project().media;
    const cfg = state.settings();
    const opts = spokenPiiOptionsFromSettings(cfg);
    const computeAutoBeep = (segs: TranscriptSegment[]): Set<string> => {
      const armed = new Set<string>();
      if (!cfg.autoArmSpokenPii) return armed;
      for (const s of segs) {
        if (resolveSpokenPii(s.id, s.text, {}, opts).kind !== null) {
          armed.add(s.id);
        }
      }
      return armed;
    };
    state.setBusyJob("Transcribe + Clean");
    try {
      if (isTauriRuntime() && !state.isDemoMedia()) {
        const t = await commands.transcribeLocal(media, state.project().locale);
        state.pushUndo("Transcribe audio");
        state.setTranscript(t);
        state.setBeepedSegments(computeAutoBeep(t.segments));
        state.setSpokenPiiOverrides({});
        state.setSelectedSegmentId(t.segments[0]?.id ?? null);
        state.notify(
          "success",
          cfg.enableLlmCleanup
            ? "Local Whisper + Glossary cleanup complete"
            : "Local Whisper raw ASR complete (LLM polish disabled)"
        );
      } else {
        state.pushUndo("Transcribe audio");
        const t = sampleTranscript();
        state.setTranscript(t);
        state.setBeepedSegments(computeAutoBeep(t.segments));
        state.setSpokenPiiOverrides({});
        state.setSelectedSegmentId(t.segments[0]?.id ?? null);
        state.notify(
          "success",
          state.isDemoMedia()
            ? "Demo preview: loaded pre-computed Whisper + Glossary transcript"
            : "Preview: ran bilingual Whisper + Glossary cleanup"
        );
      }
    } catch (e) {
      state.notify("error", `Transcription failed: ${String(e)}`);
    } finally {
      state.clearBusyJob();
    }
  }

  async function onImportSubtitleFile(file: File): Promise<void> {
    let raw: string;
    try {
      raw = await file.text();
    } catch (e) {
      state.notify("error", `Could not read the subtitle file: ${String(e)}`);
      return;
    }
    const result = parseSubtitleImport(raw);
    if (!result.ok) {
      state.notify(
        "error",
        `Subtitle import failed: ${result.error ?? "no usable cues"}`
      );
      return;
    }
    const segs: TranscriptSegment[] = result.cues.map((c) => ({
      id: newUuid(),
      start_ms: c.start_ms,
      end_ms: c.end_ms,
      raw_asr: c.text,
      llm_draft: null,
      text: c.text,
      speaker: c.speaker,
      words: c.words ?? [],
    }));
    const cfg = state.settings();
    const opts = spokenPiiOptionsFromSettings(cfg);
    const armed = new Set<string>();
    if (cfg.autoArmSpokenPii) {
      for (const s of segs) {
        if (resolveSpokenPii(s.id, s.text, {}, opts).kind !== null) {
          armed.add(s.id);
        }
      }
    }
    state.pushUndo("Import subtitle file");
    state.setTranscript({
      locale: state.project().locale,
      asr_model_version:
        result.format === "tinycut-json" ? "tinycut-json-import" : "subtitle-import",
      llm_model_version: null,
      segments: segs,
    });
    state.setBeepedSegments(armed);
    state.setSpokenPiiOverrides({});
    state.setSelectedSegmentId(segs[0].id);
    state.seekMs(segs[0].start_ms);
    state.notify("success", describeSubtitleImport(result, file.name));
  }

  function onAddSegment(recordAsMissing = false): void {
    const dur = Math.max(500, state.project().media.duration_ms);
    const startMs = Math.max(
      0,
      Math.min(Math.round(state.currentMs()), Math.max(0, dur - 250))
    );
    const endMs = Math.min(dur, startMs + 2500);
    const newSeg: TranscriptSegment = {
      id: newUuid(),
      start_ms: startMs,
      end_ms: endMs,
      raw_asr: "",
      llm_draft: null,
      text: "New subtitle",
      speaker: null,
      words: [],
    };
    state.pushUndo("Add subtitle line");
    state.setTranscript((tr) => ({
      ...tr,
      segments: [...tr.segments, newSeg].sort((a, b) => a.start_ms - b.start_ms),
    }));
    state.setSelectedSegmentId(newSeg.id);
    state.seekMs(startMs);
    if (recordAsMissing || state.subtitlesManualEdit()) {
      state.recordLabelCorrection({
        feature: "subtitles",
        correction: "missing_label",
        machine_label: null,
        user_label: "subtitle_segment",
        user_text: newSeg.text,
        user_start_ms: startMs,
        user_end_ms: endMs,
        model_version: state.transcript().asr_model_version,
      });
    }
    state.notify("info", `Added subtitle at ${formatSegTime(startMs)}`);
  }

  async function onFixSubtitles(): Promise<void> {
    if (!state.settings().enableLlmCleanup) {
      state.notify("info", "Local LLM subtitle cleanup is disabled in Settings");
      return;
    }
    const current = state.transcript();
    if (current.segments.length === 0) return;
    const glossaryEnabled = state.settings().enableGlossaryInjection;
    state.setBusyJob("Fix Subtitles (LLM)");
    try {
      if (isTauriRuntime()) {
        const fixed = await commands.fixSubtitlesLocal(current);
        state.pushUndo("Fix subtitles with local LLM");
        state.setTranscript(fixed);
        let toast = "Local Qwen + Glossary subtitle fix complete";
        if (glossaryEnabled) {
          try {
            // Report computed on the pre-fix text: the fixed transcript no longer
            // holds the spoken variants, and the command applies the same
            // store entries and setting the fixer just ran with.
            const hits = await commands.glossaryApplyReportCmd(current);
            toast = formatGlossaryAppliedToast(toast, hits);
          } catch {
            // A missing report must never fail the fix that already succeeded.
          }
        }
        state.notify("success", toast);
      } else {
        state.pushUndo("Fix subtitles with local LLM");
        const gloss = glossaryEnabled ? state.glossary() : [];
        const stripFillers = state.settings().enableFillerDetection;
        const hits = glossaryHitsAcrossTranscript(current, gloss);
        state.setTranscript((tr) => ({
          ...tr,
          segments: tr.segments.map((seg) => {
            let nextText = stripFillers ? stripFillersText(seg.text) : seg.text;
            for (const g of gloss) {
              const re = new RegExp(
                g.spoken_variant.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"),
                "gi"
              );
              nextText = nextText.replace(re, g.preferred_term);
            }
            return { ...seg, llm_draft: nextText, text: nextText };
          }),
        }));
        state.notify(
          "success",
          gloss.length > 0
            ? formatGlossaryAppliedToast(
                "Preview: applied Glossary + Filler cleanup",
                hits
              )
            : "Preview: applied Glossary + Filler cleanup"
        );
      }
    } catch (e) {
      state.notify("error", `Subtitle fix failed: ${String(e)}`);
    } finally {
      state.clearBusyJob();
    }
  }

  function onCleanAllFillers(): void {
    state.stripFillerWords();
  }

  function onDedupeConsecutive(): void {
    state.dedupeSubtitleSegments();
  }

  function onMergeSplits(): void {
    state.mergeSplitSubtitleLines();
  }

  // Key <For> strictly by primitive segment IDs so reactive text edits NEVER unmount
  // <textarea> or timing inputs (preserving cursor focus, IME composition, and Tab order).
  const segmentLookup = createMemo(() => {
    const map = new Map<string, { seg: TranscriptSegment; idx: number }>();
    const list = segments();
    for (let i = 0; i < list.length; i++) {
      const s = list[i];
      if (s) map.set(s.id, { seg: s, idx: i });
    }
    return map;
  });

  // Search match navigation state (Enter / Shift+Enter or the stepper buttons).
  const [matchIdx, setMatchIdx] = createSignal(-1);
  createEffect(on(filterQ, () => setMatchIdx(-1)));

  // Find & replace row (⌘⌥F or the toolbar toggle). The replacement text is
  // kept while the row is open so a multi-line sweep does not retype it.
  const [replaceText, setReplaceText] = createSignal("");
  let replaceInputEl: HTMLInputElement | undefined;
  createEffect(
    on(filterQ, (q) => {
      if (!q) state.setShowSubtitleReplace(false);
    })
  );

  /** Occurrences of the query across the currently visible (filtered) lines. */
  const replaceAllCount = createMemo(() => {
    const q = filterQ();
    if (!q) return 0;
    let total = 0;
    for (const id of visibleSegmentIds()) {
      const seg = segmentLookup().get(id)?.seg;
      if (seg) total += countSearchMatches(seg.text, q);
    }
    return total;
  });

  function closeSubtitleReplace(): void {
    state.setShowSubtitleReplace(false);
    requestAnimationFrame(() => searchInputEl?.focus());
  }

  /** Replaces the first occurrence in the focused match's line (Enter). */
  function onReplaceOne(): void {
    const ids = visibleSegmentIds();
    if (ids.length === 0) return;
    const target =
      (matchIdx() >= 0 ? ids[matchIdx()] : undefined) ?? ids[0] ?? null;
    state.replaceFirstSubtitleSearch(replaceText(), target);
    setMatchIdx(-1);
  }

  /** Replaces every occurrence on the visible lines in one undo step. */
  function onReplaceAll(): void {
    if (visibleSegmentIds().length === 0) return;
    state.replaceAllSubtitleSearch(replaceText(), visibleSegmentIds());
    setMatchIdx(-1);
  }

  /** Browser-style search affordance: clear the query and keep focus in the box. */
  function clearSubtitleSearch(): void {
    state.setSubFilter("");
    requestAnimationFrame(() => searchInputEl?.focus());
  }

  /** Selects + seeks to the next/previous filtered line containing the query. */
  function jumpToMatch(direction: 1 | -1): void {
    if (!filterQ()) return;
    const ids = visibleSegmentIds();
    const next = stepMatchCursor(matchIdx(), ids.length, direction);
    if (next < 0) return;
    setMatchIdx(next);
    const id = ids[next];
    if (!id) return;
    const entry = segmentLookup().get(id);
    if (!entry) return;
    state.setSelectedSegmentId(id);
    state.seekMs(entry.seg.start_ms);
    requestAnimationFrame(() => {
      const row = document.querySelector<HTMLElement>(
        `.tc-row[data-seg-id="${CSS.escape(id)}"]`
      );
      row?.scrollIntoView({ block: "nearest", behavior: "smooth" });
    });
  }

  const visibleSegmentIds = createMemo(() => {
    const q = filterQ();
    const onlyPii = state.subOnlyPii();
    const overrides = state.spokenPiiOverrides();
    const opts = piiOpts();
    return segments()
      .filter((seg) => {
        // Fold through the length-safe search fold so the filter can never
        // show a row whose `<mark>` highlights (computed by `findSearchMatches`)
        // disagree with it over a length-changing case fold (`İ`).
        if (q && !foldForSearch(seg.text).hay.includes(q)) return false;
        if (
          onlyPii &&
          resolveSpokenPii(seg.id, seg.text, overrides, opts).kind === null
        )
          return false;
        return true;
      })
      .map((seg) => seg.id);
  });

  return (
    <>
      <div class="tc-insp-header">
        <div class="tc-insp-header__title">
          <span>Subtitles</span>
          <span class="tc-insp-header__count tc-mono">{segments().length}</span>
        </div>
        <div class="tc-flex-row tc-gap-1 tc-insp-header__actions">
          <button aria-label="Toggle Manual Edit Mode to add missing subtitles/PII or dismiss false machine labels"
            class={
              state.subtitlesManualEdit()
                ? "tc-btn tc-btn--sm tc-btn--active"
                : "tc-btn tc-btn--ghost tc-btn--sm"
            }
            aria-pressed={state.subtitlesManualEdit()}
            title="Toggle Manual Edit Mode to add missing subtitles/PII or dismiss false machine labels"
            onClick={() =>
              state.setSubtitlesManualEdit(!state.subtitlesManualEdit())
            }
          >
            <IconEdit />
            Manual
          </button>
          <button aria-label="Insert new subtitle segment at current playhead"
            class="tc-btn tc-btn--ghost tc-btn--sm"
            disabled={busy()}
            title="Insert new subtitle segment at current playhead"
            onClick={() => onAddSegment(false)}
          >
            <IconPlus />
            Add
          </button>
          <button aria-label="Import an existing SRT, WebVTT, ASS, or TinyCut JSON subtitle file as the transcript"
            class="tc-btn tc-btn--ghost tc-btn--sm"
            disabled={busy()}
            title="Import an existing SRT, WebVTT, ASS, or TinyCut JSON subtitle file as the transcript"
            onClick={() => subtitleImportInput?.click()}
          >
            <IconUpload />
            Import
          </button>
          <input
            ref={subtitleImportInput}
            type="file"
            accept=".srt,.vtt,.ass,.json,text/plain"
            style="display:none"
            aria-label="Import an existing SRT, WebVTT, ASS, or TinyCut JSON subtitle file"
            onChange={(e) => {
              const file = e.currentTarget.files?.[0];
              e.currentTarget.value = "";
              if (file) void onImportSubtitleFile(file);
            }}
          />
          <button aria-label="Run local Qwen2.5 + Glossary subtitle polish"
            class="tc-btn tc-btn--ghost tc-btn--sm"
            disabled={busy() || segments().length === 0}
            title="Run local Qwen2.5 + Glossary subtitle polish"
            onClick={() => void onFixSubtitles()}
          >
            <IconSparkle />
            Fix
          </button>
          <button
            class="tc-btn tc-btn--sm"
            disabled={busy()}
            onClick={() => void onTranscribe()}
          >
            {busy() ? "Running…" : "Transcribe"}
          </button>
        </div>
      </div>

      <Show when={state.subtitlesManualEdit()}>
        <ManualEditBanner
          hint="Add missed lines, dismiss false machine subtitles, or flag/clear Spoken PII labels."
          actions={
            <button
              class="tc-btn tc-btn--sm"
              disabled={busy()}
              onClick={() => onAddSegment(true)}
            >
              <IconPlus />
              Add Missing Line at Playhead
            </button>
          }
        />
      </Show>

      <div class="tc-insp-toolbar">
        <div class="tc-search-wrap">
          <span class="tc-search-wrap__icon">
            <IconSearch />
          </span>
          <input
            id="subtitle-filter-input"
            class="tc-search-input"
            placeholder="Filter subtitles…"
            aria-label="Filter subtitles"
            value={state.subFilter()}
            onFocus={() => state.setEditingText(true)}
            onBlur={() => state.setEditingText(false)}
            ref={(el) => (searchInputEl = el)}
            onInput={(e) => state.setSubFilter(e.currentTarget.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                // While the query is non-empty, Esc clears the search (and does
                // not close sheets). On an empty query the global Esc handler
                // closes overlays as usual.
                if (state.subFilter().length > 0) {
                  e.preventDefault();
                  e.stopPropagation();
                  clearSubtitleSearch();
                }
                return;
              }
              if (e.key !== "Enter" || e.isComposing) return;
              e.preventDefault();
              jumpToMatch(e.shiftKey ? -1 : 1);
            }}
          />
          <Show when={filterQ().length > 0}>
            <span class="tc-search-count tc-mono" aria-live="polite">
              {matchIdx() >= 0 ? matchIdx() + 1 : "–"} / {visibleSegmentIds().length}
            </span>
            <button
              class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
              aria-label="Jump to previous search match (Shift+Enter)"
              title="Previous match (Shift+Enter)"
              disabled={visibleSegmentIds().length === 0}
              onClick={() => jumpToMatch(-1)}
            >
              <span class="tc-search-nav tc-search-nav--up">
                <IconChevronDown />
              </span>
            </button>
            <button
              class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
              aria-label="Jump to next search match (Enter)"
              title="Next match (Enter)"
              disabled={visibleSegmentIds().length === 0}
              onClick={() => jumpToMatch(1)}
            >
              <IconChevronDown />
            </button>
          </Show>
          <Show when={filterQ().length > 0}>
            <button
              class={
                state.showSubtitleReplace()
                  ? "tc-filter-btn tc-filter-btn--active"
                  : "tc-filter-btn"
              }
              aria-pressed={state.showSubtitleReplace()}
              aria-label="Toggle find and replace row (⌘⌥F)"
              title="Replace (⌘⌥F)"
              onClick={() => {
                const next = !state.showSubtitleReplace();
                state.setShowSubtitleReplace(next);
                requestAnimationFrame(() =>
                  (next ? replaceInputEl : searchInputEl)?.focus()
                );
              }}
            >
              Replace
            </button>
          </Show>
          <Show when={state.subFilter().length > 0}>
            <button
              class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
              aria-label="Clear subtitle search (Esc)"
              title="Clear search (Esc)"
              onClick={clearSubtitleSearch}
            >
              <IconClose />
            </button>
          </Show>
        </div>

        <Show when={state.showSubtitleReplace() && filterQ().length > 0}>
          <div class="tc-replace-row" role="group" aria-label="Find and replace in subtitles">
            <input
              id="subtitle-replace-input"
              class="tc-search-input tc-replace-row__input"
              placeholder={`Replace “${filterQ()}” with…`}
              aria-label="Replacement text"
              value={replaceText()}
              ref={(el) => (replaceInputEl = el)}
              onInput={(e) => setReplaceText(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key === "Escape") {
                  // Close the replace row and hand focus back to the search
                  // box; never reach the global Esc handler's deselect step.
                  e.preventDefault();
                  e.stopPropagation();
                  closeSubtitleReplace();
                  return;
                }
                if (e.key !== "Enter" || e.isComposing) return;
                e.preventDefault();
                if (e.shiftKey) onReplaceAll();
                else onReplaceOne();
              }}
            />
            <span class="tc-search-count tc-mono" aria-live="polite">
              {replaceAllCount()} match{replaceAllCount() === 1 ? "" : "es"}
            </span>
            <button
              class="tc-btn tc-btn--sm"
              disabled={replaceAllCount() === 0}
              aria-label="Replace this match (Enter)"
              title="Replace this match (Enter)"
              onClick={onReplaceOne}
            >
              Replace
            </button>
            <button
              class="tc-btn tc-btn--sm tc-btn--primary"
              disabled={replaceAllCount() === 0}
              aria-label="Replace all visible matches (Shift+Enter)"
              title="Replace all visible matches (Shift+Enter) — one Ctrl/⌘+Z to undo"
              onClick={onReplaceAll}
            >
              All ({replaceAllCount()})
            </button>
            <button
              class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
              aria-label="Close replace row (Esc)"
              title="Close replace row (Esc)"
              onClick={closeSubtitleReplace}
            >
              <IconClose />
            </button>
          </div>
        </Show>

        <button aria-label="Insert a new subtitle line at the playhead (I)"
          class="tc-btn tc-btn--sm tc-btn--icon"
          title="Insert a new subtitle line at the playhead (I) — for phrases the ASR missed"
          onClick={() => state.insertSubtitleCueAtPlayhead()}
        >
          <IconPlus />
        </button>

        <button aria-label="Toggle inline 3-way ASR → LLM → User changes (D)"
          class={
            state.showDiffs()
              ? "tc-filter-btn tc-filter-btn--active"
              : "tc-filter-btn"
          }
          title="Toggle inline 3-way ASR → LLM → User changes (D)"
          aria-pressed={state.showDiffs()}
          onClick={() => state.setShowDiffs(!state.showDiffs())}
        >
          Changes
        </button>

        <Show when={totalFillers() > 0}>
          <button aria-label="Strip speech fillers in one undoable step"
            class="tc-filter-btn"
            title="Strip speech fillers in one undoable step"
            onClick={onCleanAllFillers}
          >
            Fillers ({totalFillers()})
          </button>
        </Show>

        <Show when={dupCount() > 0}>
          <button aria-label="Remove consecutive duplicate subtitle lines in one undoable step"
            class="tc-filter-btn"
            title="Remove consecutive duplicate subtitle lines (ASR stutter takes) in one undoable step"
            onClick={onDedupeConsecutive}
          >
            Dups ({dupCount()})
          </button>
        </Show>

        <Show when={splitCount() > 0}>
          <button aria-label="Merge subtitle lines the ASR split mid-sentence in one undoable step"
            class="tc-filter-btn"
            title="Some cues are one sentence the ASR pass cut in half — fold each pair back together (same breath, same speaker, no full stop yet) in one undoable step"
            onClick={onMergeSplits}
          >
            Splits ({splitCount()})
          </button>
        </Show>

        <Show when={capCount() > 0}>
          <button aria-label="Capitalize the first letter of subtitle lines in one undoable step"
            class="tc-filter-btn"
            title="Some lines start with a lowercase letter (common after ASR) — capitalize the first letter of each line in one undoable step"
            onClick={() => state.capitalizeSubtitleLines()}
          >
            Capitalize ({capCount()})
          </button>
        </Show>

        <Show when={overlapCount() > 0}>
          <button aria-label="Trim overlapping subtitle timings in one undoable step"
            class="tc-filter-btn tc-filter-btn--warn"
            title="Some subtitle cues overlap in time — trim the earlier cue back to the next cue's start in one undoable step"
            onClick={() => state.resolveSubtitleOverlaps()}
          >
            Overlaps ({overlapCount()})
          </button>
        </Show>

        <Show when={tooShortCount() > 0}>
          <button aria-label="Extend flash-short subtitle lines to the minimum on-screen duration in one undoable step"
            class="tc-filter-btn tc-filter-btn--warn"
            title={`Some subtitle cues flash off-screen in under ${RECOMMENDED_MIN_CUE_DURATION_MS} ms — hold each one on screen for the full minimum window (never into the next cue) in one undoable step`}
            onClick={() => state.fixTooShortSubtitleDurations()}
          >
            Short ({tooShortCount()})
          </button>
        </Show>

        <Show when={tooFastCount() > 0}>
          <button aria-label="Extend too-fast subtitle lines to a comfortable reading speed in one undoable step"
            class="tc-filter-btn tc-filter-btn--warn"
            title={`Some subtitle lines flash by faster than ${RECOMMENDED_MAX_CPS} characters per second — extend each line's duration to the shortest comfortable reading window (never into the next cue) in one undoable step`}
            onClick={() => state.fixTooFastSubtitleDurations()}
          >
            Fast ({tooFastCount()})
          </button>
        </Show>

        <Show when={longCount() > 0}>
          <button aria-label="Re-wrap over-long subtitle lines at word boundaries in one undoable step"
            class="tc-filter-btn tc-filter-btn--warn"
            title={`Some subtitle lines are longer than ${RECOMMENDED_MAX_LINE_CHARS} characters per line — re-wrap each over-long line at word boundaries so it never runs off-screen in one undoable step`}
            onClick={() => state.fixLongSubtitleLines()}
          >
            Long ({longCount()})
          </button>
        </Show>

        <Show when={piiCount() > 0}>
          <button aria-label="Filter to segments with spoken PII"
            class={
              state.subOnlyPii()
                ? "tc-filter-btn tc-filter-btn--active"
                : "tc-filter-btn tc-filter-btn--warn"
            }
            title="Filter to segments with spoken PII"
            aria-pressed={state.subOnlyPii()}
            onClick={() => state.setSubOnlyPii(!state.subOnlyPii())}
          >
            PII ({piiCount()})
          </button>
        </Show>

        <Show when={piiCount() > 0 || state.beepedSegments().size > 0}>
          <button aria-label="Toggle Spoken PII audio redaction mode for export: 1 kHz censor beep vs silent mute"
            class={
              state.audioRedactMode() === "mute"
                ? "tc-filter-btn tc-filter-btn--active"
                : "tc-filter-btn"
            }
            title="Toggle Spoken PII audio redaction mode for export: 1 kHz censor beep vs silent mute"
            onClick={() => {
              const next = state.audioRedactMode() === "beep" ? "mute" : "beep";
              state.setAudioRedactMode(next);
              state.notify(
                "info",
                next === "beep"
                  ? "Spoken PII audio mode: 1 kHz Beep"
                  : "Spoken PII audio mode: Silent Mute"
              );
            }}
          >
            {state.audioRedactMode() === "beep" ? "Beep 1kHz" : "Mute"}
          </button>
        </Show>

        <Show when={unarmedPiiCount() > 0}>
          <button aria-label="Arm audio redaction on every subtitle line that still speaks PII in one undoable step"
            class="tc-filter-btn tc-filter-btn--warn"
            title={`Some spoken PII lines still play the real audio — arm the ${
              state.audioRedactMode() === "beep" ? "1 kHz beep" : "silent mute"
            } censorship on all of them at once in one undoable step`}
            onClick={() => state.armAllSpokenPii()}
          >
            {state.audioRedactMode() === "beep" ? "Beep all" : "Mute all"} ({unarmedPiiCount()})
          </button>
        </Show>

        <Show when={armedPiiCount() > 0}>
          <button aria-label="Disarm audio redaction on every armed spoken PII line in one undoable step"
            class="tc-filter-btn"
            title={`Remove the ${
              state.audioRedactMode() === "beep" ? "1 kHz beep" : "silent mute"
            } censorship from every spoken PII line still armed, in one undoable step`}
            onClick={() => state.disarmAllSpokenPii()}
          >
            Disarm all ({armedPiiCount()})
          </button>
        </Show>
      </div>

      <div class="tc-insp-body tc-insp-body--list">
        <Show
          when={visibleSegmentIds().length > 0}
          fallback={
            <EmptyState
              icon={<IconSubtitles />}
              title={
                segments().length === 0
                  ? "No transcript yet"
                  : "No subtitles match the current filters"
              }
              hint={
                segments().length === 0
                  ? "Transcribe the open media locally to generate clean, glossary-aware subtitles."
                  : "Try clearing the search box or the PII-only filter to see all lines again."
              }
              action={
                segments().length === 0 ? (
                  <div class="tc-flex-row tc-gap-1">
                    <button
                      class="tc-btn tc-btn--primary"
                      disabled={busy()}
                      onClick={() => void onTranscribe()}
                    >
                      <IconSparkle />
                      Transcribe & Clean
                    </button>
                    <button
                      class="tc-btn"
                      disabled={busy()}
                      title="Import an existing SRT, WebVTT, ASS, or TinyCut JSON subtitle file as the transcript"
                      onClick={() => subtitleImportInput?.click()}
                    >
                      <IconUpload />
                      Import SRT / VTT / ASS / JSON…
                    </button>
                  </div>
                ) : (
                  <button
                    class="tc-btn"
                    onClick={() => {
                      state.setSubFilter("");
                      state.setSubOnlyPii(false);
                    }}
                  >
                    Clear filters
                  </button>
                )
              }
            />
          }
        >
        <For each={visibleSegmentIds()}>
          {(segId) => {
            const entry = createMemo(() => segmentLookup().get(segId));
            const fallbackSeg: TranscriptSegment = {
              id: segId,
              start_ms: 0,
              end_ms: 1,
              raw_asr: "",
              llm_draft: null,
              text: "",
              speaker: null,
              words: [],
            };
            const seg = () => entry()?.seg ?? fallbackSeg;
            const idx = () => entry()?.idx ?? 0;
            const isExpanded = () => expandedId() === segId;
            const piiInfo = () =>
              resolveSpokenPii(
                segId,
                seg().text,
                state.spokenPiiOverrides(),
                piiOpts()
              );
            const piiKind = () => piiInfo().kind;
            const isBeeped = () => state.beepedSegments().has(segId);
            const isManualSeg = () => seg().raw_asr.trim().length === 0;
            const hasLlmChange = () =>
              seg().raw_asr.trim() !== seg().text.trim();
            const canMerge = () => idx() + 1 < segments().length;

            // Reading-speed badge: flag lines faster than the ~17 cps guideline.
            const cps = createMemo(() =>
              computeSubtitleCps(seg().text, seg().start_ms, seg().end_ms)
            );
            const tooFast = createMemo(() => cps() > RECOMMENDED_MAX_CPS);

            const diffResult = createMemo(() => {
              if (!isExpanded()) return { tokens: [], candidates: [] };
              return computeThreeWayDiff(
                seg().raw_asr,
                seg().llm_draft,
                seg().text
              );
            });

            return (
              <div
                class={isExpanded() ? "tc-row tc-row--active" : "tc-row"}
                data-seg-id={segId}
                onClick={() => {
                  state.setSelectedSegmentId(seg().id);
                  state.seekMs(seg().start_ms);
                }}
              >
                <Show
                  when={isExpanded()}
                  fallback={
                    <div class="tc-row__summary">
                      <span class="tc-row__time tc-mono">
                        {formatSegTime(seg().start_ms)}
                      </span>
                      <span class="tc-row__text">
                        <HighlightedText text={seg().text} query={filterQ()} />
                      </span>
                      <div class="tc-row__dots">
                        <Show when={tooFast()}>
                          <span
                            class="tc-cps-badge tc-mono"
                            title={`Reading speed ${Math.round(cps())} cps — above the recommended ${RECOMMENDED_MAX_CPS} cps. Consider retiming or rewording this line.`}
                          >
                            {Math.round(cps())} cps
                          </span>
                        </Show>
                        <Show
                          when={isBeeped()}
                          fallback={
                            <Show when={piiKind() !== null}>
                              <span
                                class="tc-dot-ind tc-dot-ind--pii"
                                title={`Spoken PII detected: ${piiKind()}`}
                              />
                            </Show>
                          }
                        >
                          <span
                            class="tc-dot-ind tc-dot-ind--beep"
                            title="Spoken PII Auto-Beep armed"
                          />
                        </Show>
                        <Show when={hasLlmChange()}>
                          <span
                            class="tc-dot-ind tc-dot-ind--llm"
                            title="Modified from raw ASR"
                          />
                        </Show>
                      </div>
                    </div>
                  }
                >
                  <div class="tc-row__editor">
                    <div class="tc-row__head">
                      <div class="tc-flex-row">
                        <span class="tc-mono">
                          {formatSegTime(seg().start_ms)} –{" "}
                          {formatSegTime(seg().end_ms)}
                        </span>
                        <Show when={seg().speaker}>
                          {(sp) => <span class="tc-muted">· {sp()}</span>}
                        </Show>
                        <Show when={tooFast()}>
                          <span
                            class="tc-cps-badge tc-mono"
                            title={`Reading speed ${Math.round(cps())} cps — above the recommended ${RECOMMENDED_MAX_CPS} cps. Nudge timing with , / . or reword to fix.`}
                          >
                            {Math.round(cps())} cps
                          </span>
                        </Show>
                      </div>

                      <div class="tc-row__actions">
                        <button
                          class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                          aria-label="Copy subtitle text to clipboard (C)"
                          title="Copy subtitle text to clipboard (C)"
                          onClick={(e) => {
                            e.stopPropagation();
                            state.setSelectedSegmentId(seg().id);
                            void state.copySelectedSegmentText();
                          }}
                        >
                          <IconClipboard />
                        </button>

                        <button
                          class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                          title="Duplicate segment (Ctrl/⌘+D)"
                          onClick={(e) => {
                            e.stopPropagation();
                            state.duplicateSegmentById(seg().id);
                          }}
                        >
                          <IconDuplicate />
                        </button>

                        <button
                          class={
                            isBeeped()
                              ? "tc-btn tc-btn--sm tc-btn--active"
                              : piiKind() !== null
                                ? "tc-btn tc-btn--sm"
                                : "tc-btn tc-btn--ghost tc-btn--sm"
                          }
                          title={
                            piiKind()
                              ? `Toggle Spoken PII Auto-Beep (${piiKind()})`
                              : "Toggle audio Beep / Mute censorship for this segment"
                          }
                          onClick={(e) => {
                            e.stopPropagation();
                            state.pushUndo("Toggle audio censorship marker");
                            const id = seg().id;
                            const next = new Set(state.beepedSegments());
                            const wasPresent = next.has(id);
                            const kind = piiKind();
                            if (wasPresent) {
                              next.delete(id);
                              state.notify(
                                "info",
                                "Removed audio censorship marker"
                              );
                            } else {
                              next.add(id);
                              state.notify(
                                "success",
                                kind
                                  ? `Armed Spoken PII Auto-Beep (${kind})`
                                  : `Armed audio ${state.audioRedactMode()} for segment`
                              );
                            }
                            state.setBeepedSegments(next);
                          }}
                        >
                          <IconVolumeOff />
                          {isBeeped()
                            ? state.audioRedactMode() === "mute"
                              ? "Muted"
                              : "Beeped"
                            : state.audioRedactMode() === "mute"
                              ? "Mute"
                              : "Beep"}
                        </button>

                        <button
                          class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                          title="Split segment"
                          onClick={(e) => {
                            e.stopPropagation();
                            const cur = seg();
                            const parts = splitTranscriptSegment(cur, newUuid());
                            if (!parts) return;
                            state.pushUndo("Split subtitle line");
                            // A beep arm or manual PII override on the line
                            // transfers to the new right half.
                            state.carryPiiMarksOnSegmentSplit(cur.id, parts.right.id);
                            const targetIdx = idx();
                            state.setTranscript((tr) => {
                              const nextList = [...tr.segments];
                              nextList[targetIdx] = parts.left;
                              nextList.splice(targetIdx + 1, 0, parts.right);
                              return { ...tr, segments: nextList };
                            });
                            state.notify("info", "Split subtitle segment");
                          }}
                        >
                          <IconScissors />
                        </button>

                        <Show when={canMerge()}>
                          <button
                            class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                            title="Merge with next segment"
                            onClick={(e) => {
                              e.stopPropagation();
                              const targetIdx = idx();
                              if (targetIdx + 1 >= segments().length) return;
                              state.pushUndo("Merge subtitle with next line");
                              const nxtSeg = segments()[targetIdx + 1];
                              if (nxtSeg && state.beepedSegments().has(nxtSeg.id)) {
                                const nextBeep = new Set(state.beepedSegments());
                                nextBeep.delete(nxtSeg.id);
                                nextBeep.add(seg().id);
                                state.setBeepedSegments(nextBeep);
                              }
                              state.setTranscript((tr) => {
                                const nextList = [...tr.segments];
                                const cur = nextList[targetIdx];
                                const nxt = nextList[targetIdx + 1];
                                if (!cur || !nxt) return tr;
                                nextList.splice(
                                  targetIdx,
                                  2,
                                  mergeTranscriptSegments(cur, nxt)
                                );
                                return { ...tr, segments: nextList };
                              });
                              state.notify("info", "Merged with next segment");
                            }}
                          >
                            <IconMerge />
                          </button>
                        </Show>

                        <button
                          class={
                            state.subtitlesManualEdit() && !isManualSeg()
                              ? "tc-btn tc-btn--danger tc-btn--sm"
                              : "tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                          }
                          title={
                            state.subtitlesManualEdit() && !isManualSeg()
                              ? "Mark false machine subtitle & remove"
                              : "Delete segment"
                          }
                          onClick={(e) => {
                            e.stopPropagation();
                            state.deleteSegmentById(seg().id);
                          }}
                        >
                          <IconClose />
                          <Show when={state.subtitlesManualEdit() && !isManualSeg()}>
                            <span>False</span>
                          </Show>
                        </button>
                      </div>
                    </div>

                    <SegmentTimingEditor
                      segment={seg()}
                      durationMs={state.project().media.duration_ms}
                      nextStartMs={
                        state.transcript().segments
                          .filter((s) => s.start_ms > seg().start_ms)
                          .sort((a, b) => a.start_ms - b.start_ms)[0]?.start_ms
                      }
                      onFocusField={() => {
                        state.setEditingText(true);
                        state.setSelectedSegmentId(seg().id);
                      }}
                      onBlurField={() => state.setEditingText(false)}
                      onCommitTiming={(nextStart, nextEnd) => {
                        if (nextEnd <= nextStart) {
                          state.notify(
                            "warning",
                            "End time must be greater than start time"
                          );
                          return;
                        }
                        const cur = seg();
                        const targetId = cur.id;
                        state.pushUndo("Retime subtitle cue");
                        state.setTranscript((tr) => ({
                          ...tr,
                          segments: tr.segments
                            .map((s) =>
                              s.id === targetId
                                ? { ...s, start_ms: nextStart, end_ms: nextEnd }
                                : s
                            )
                            .sort((a, b) => a.start_ms - b.start_ms),
                        }));
                        state.recordLabelCorrection({
                          feature: "subtitles",
                          correction: "adjusted_bounds",
                          machine_label: "asr_segment",
                          user_label: "subtitle_segment",
                          machine_start_ms: cur.start_ms,
                          machine_end_ms: cur.end_ms,
                          user_start_ms: nextStart,
                          user_end_ms: nextEnd,
                          model_version: state.transcript().asr_model_version,
                        });
                      }}
                      onCommitSpeaker={(nextSpeaker) => {
                        const cur = seg();
                        const targetId = cur.id;
                        state.pushUndo("Set speaker label");
                        state.setTranscript((tr) => ({
                          ...tr,
                          segments: tr.segments.map((s) =>
                            s.id === targetId
                              ? { ...s, speaker: nextSpeaker }
                              : s
                          ),
                        }));
                        state.recordLabelCorrection({
                          feature: "subtitles",
                          correction: "text_fix",
                          machine_label: cur.speaker,
                          user_label: nextSpeaker,
                          machine_start_ms: cur.start_ms,
                          machine_end_ms: cur.end_ms,
                          model_version: state.transcript().asr_model_version,
                        });
                      }}
                    />

                    {/* Spoken PII Manual Label Correction Controls */}
                    <Show
                      when={
                        state.subtitlesManualEdit() || piiInfo().source !== "none"
                      }
                    >
                      <div
                        class="tc-pii-editor"
                        onClick={(e) => e.stopPropagation()}
                      >
                        <div class="tc-flex-between">
                          <span class="tc-pii-editor__status">
                            <Show
                              when={piiInfo().source === "machine"}
                              fallback={
                                <Show
                                  when={piiInfo().source === "manual_added"}
                                  fallback={
                                    <Show
                                      when={
                                        piiInfo().source === "manual_dismissed"
                                      }
                                      fallback={
                                        <span>Spoken PII: None detected</span>
                                      }
                                    >
                                      <span>
                                        Dismissed false PII (AI:{" "}
                                        {piiInfo().machineKind})
                                      </span>
                                    </Show>
                                  }
                                >
                                  <span>
                                    Manual PII: <strong>{piiInfo().kind}</strong>
                                  </span>
                                </Show>
                              }
                            >
                              <span>
                                AI Spoken PII:{" "}
                                <strong>{piiInfo().machineKind}</strong>
                              </span>
                            </Show>
                          </span>

                          <div class="tc-flex-row tc-gap-1 tc-insp-header__actions">
                            <Show when={piiInfo().source === "machine"}>
                              <button
                                class="tc-btn tc-btn--danger tc-btn--sm"
                                title="Dismiss false machine Spoken PII detection"
                                onClick={() => {
                                  const cur = seg();
                                  const machineKind = piiInfo().machineKind;
                                  state.pushUndo("Dismiss Spoken PII detection");
                                  state.setSpokenPiiOverrides((prev) => ({
                                    ...prev,
                                    [cur.id]: null,
                                  }));
                                  state.recordLabelCorrection({
                                    feature: "spoken_pii",
                                    correction: "false_label",
                                    machine_label: machineKind,
                                    user_label: null,
                                    machine_text: cur.text,
                                    machine_start_ms: cur.start_ms,
                                    machine_end_ms: cur.end_ms,
                                    model_version: "spoken-pii-detector-v1",
                                  });
                                  state.notify(
                                    "info",
                                    `Marked Spoken PII (${machineKind}) as false positive`
                                  );
                                }}
                              >
                                Not PII (False)
                              </button>
                            </Show>

                            <Show
                              when={
                                piiInfo().source === "manual_dismissed" ||
                                piiInfo().source === "manual_added"
                              }
                            >
                              <button
                                class="tc-btn tc-btn--ghost tc-btn--sm"
                                title="Clear manual Spoken PII override"
                                onClick={() => {
                                  const cur = seg();
                                  state.pushUndo("Clear Spoken PII override");
                                  state.setSpokenPiiOverrides((prev) => {
                                    const next = { ...prev };
                                    delete next[cur.id];
                                    return next;
                                  });
                                  state.notify(
                                    "info",
                                    "Restored automatic Spoken PII label"
                                  );
                                }}
                              >
                                {piiInfo().source === "manual_dismissed"
                                  ? "Restore"
                                  : "Clear"}
                              </button>
                            </Show>
                          </div>
                        </div>

                        <Show when={state.subtitlesManualEdit()}>
                          <div class="tc-flex-row tc-gap-1 tc-pii-editor__form">
                            <select
                              class="tc-select tc-grow"
                              aria-label="Spoken PII Category"
                              value={newPiiCategory()}
                              onFocus={() => state.setEditingText(true)}
                              onBlur={() => state.setEditingText(false)}
                              onChange={(e) =>
                                setNewPiiCategory(e.currentTarget.value)
                              }
                            >
                              <For each={SPOKEN_PII_CATEGORIES}>
                                {(cat) => <option value={cat}>{cat}</option>}
                              </For>
                            </select>
                            <button
                              class="tc-btn tc-btn--sm"
                              title="Flag missed Spoken PII or correct its category"
                              onClick={() => {
                                const cur = seg();
                                const cat = newPiiCategory();
                                const prevKind = piiInfo().kind;
                                const machineKind = piiInfo().machineKind;
                                state.pushUndo("Flag Spoken PII category");
                                state.setSpokenPiiOverrides((prev) => ({
                                  ...prev,
                                  [cur.id]: cat,
                                }));
                                state.recordLabelCorrection({
                                  feature: "spoken_pii",
                                  correction:
                                    machineKind !== null
                                      ? "reclassified_label"
                                      : "missing_label",
                                  machine_label: machineKind ?? prevKind,
                                  user_label: cat,
                                  machine_text: cur.text,
                                  machine_start_ms: cur.start_ms,
                                  machine_end_ms: cur.end_ms,
                                  user_start_ms: cur.start_ms,
                                  user_end_ms: cur.end_ms,
                                  model_version: "spoken-pii-detector-v1",
                                });
                                state.notify(
                                  "success",
                                  machineKind !== null
                                    ? `Relabeled Spoken PII to ${cat}`
                                    : `Flagged missed Spoken PII (${cat})`
                                );
                              }}
                            >
                              {piiInfo().kind !== null
                                ? "Relabel PII"
                                : "Flag Missed PII"}
                            </button>
                          </div>
                        </Show>
                      </div>
                    </Show>

                    <ImeSafeTextarea
                      value={seg().text}
                      onFocus={() => {
                        undoPushedForSegId = null;
                        state.setEditingText(true);
                        state.setSelectedSegmentId(seg().id);
                      }}
                      onCommit={(nextVal) => {
                        const targetId = seg().id;
                        if (nextVal !== seg().text && undoPushedForSegId !== targetId) {
                          state.pushUndo("Edit subtitle text");
                          undoPushedForSegId = targetId;
                        }
                        state.setTranscript((tr) => ({
                          ...tr,
                          segments: tr.segments.map((s) =>
                            s.id === targetId ? { ...s, text: nextVal } : s
                          ),
                        }));
                        state.setDirty(true);
                      }}
                      onBlur={(finalVal, changedSinceFocus) => {
                        undoPushedForSegId = null;
                        state.setEditingText(false);
                        const cur = seg();
                        if (
                          changedSinceFocus &&
                          finalVal.trim() !== cur.raw_asr.trim()
                        ) {
                          state.recordLabelCorrection({
                            feature: "subtitles",
                            correction:
                              cur.raw_asr.trim().length === 0
                                ? "missing_label"
                                : "text_fix",
                            machine_label:
                              cur.raw_asr.trim().length > 0
                                ? "asr_segment"
                                : null,
                            user_label: "subtitle_segment",
                            machine_text: cur.llm_draft ?? cur.raw_asr,
                            user_text: finalVal,
                            machine_start_ms: cur.start_ms,
                            machine_end_ms: cur.end_ms,
                            user_start_ms: cur.start_ms,
                            user_end_ms: cur.end_ms,
                            model_version:
                              state.transcript().llm_model_version ??
                              state.transcript().asr_model_version,
                          });
                        }
                      }}
                    />

                    {/* Clean Inline 3-Way Diff */}
                    <Show
                      when={
                        state.showDiffs() && diffResult().tokens.length > 0
                      }
                    >
                      <div
                        class="tc-row__diff"
                        title="Red strikethrough: raw ASR removed · Green underline: LLM fix · Blue underline: your edit"
                      >
                        <For each={diffResult().tokens}>
                          {(tok) => {
                            let cls = "";
                            if (tok.origin === "deleted_asr") cls = "tc-diff-del";
                            else if (tok.origin === "inserted_llm")
                              cls = "tc-diff-llm";
                            else if (tok.origin === "inserted_user")
                              cls = "tc-diff-user";
                            if (
                              state.settings().enableFillerDetection &&
                              tok.is_filler &&
                              tok.origin !== "deleted_asr"
                            ) {
                              cls = cls ? `${cls} tc-diff-filler` : "tc-diff-filler";
                            }
                            return <span class={cls}>{tok.text}</span>;
                          }}
                        </For>
                      </div>
                    </Show>

                    {/* 1-Click Glossary Suggestion Pills */}
                    <Show
                      when={
                        state.settings().enableGlossarySuggestions &&
                        diffResult().candidates.length > 0
                      }
                    >
                      <div class="tc-row__chips">
                        <For each={diffResult().candidates}>
                          {(cand) => {
                            const alreadySaved = () =>
                              state
                                .glossary()
                                .some(
                                  (g) =>
                                    g.spoken_variant.toLowerCase() ===
                                      cand.spoken_variant.toLowerCase() &&
                                    g.preferred_term.toLowerCase() ===
                                      cand.preferred_term.toLowerCase()
                                );

                            return (
                              <button
                                class={
                                  alreadySaved()
                                    ? "tc-gloss-link tc-gloss-link--saved"
                                    : "tc-gloss-link"
                                }
                                onClick={(e) => {
                                  e.stopPropagation();
                                  const s = cand.spoken_variant;
                                  const p = cand.preferred_term;
                                  if (isTauriRuntime()) {
                                    void commands
                                      .upsertGlossaryTerm(s, p)
                                      .then((entries) => {
                                        state.setGlossary(entries);
                                        state.notify(
                                          "success",
                                          `Saved to Glossary: ${s} → ${p}`
                                        );
                                      })
                                      .catch((err) =>
                                        state.notify(
                                          "error",
                                          `Glossary error: ${String(err)}`
                                        )
                                      );
                                  } else {
                                    state.setGlossary((prev) => {
                                      const existing = prev.find(
                                        (g) =>
                                          g.spoken_variant.toLowerCase() ===
                                          s.toLowerCase()
                                      );
                                      if (existing) {
                                        return prev.map((g) =>
                                          g.spoken_variant.toLowerCase() ===
                                          s.toLowerCase()
                                            ? {
                                                ...g,
                                                preferred_term: p,
                                                hit_count: g.hit_count + 1,
                                              }
                                            : g
                                        );
                                      }
                                      return [
                                        ...prev,
                                        {
                                          spoken_variant: s,
                                          preferred_term: p,
                                          hit_count: 1,
                                        },
                                      ];
                                    });
                                    state.notify(
                                      "success",
                                      `Added to Glossary: ${s} → ${p}`
                                    );
                                  }
                                }}
                              >
                                {alreadySaved()
                                  ? `✓ In glossary: ${cand.preferred_term}`
                                  : `+ Add '${cand.preferred_term}' to glossary`}
                              </button>
                            );
                          }}
                        </For>
                      </div>
                    </Show>
                  </div>
                </Show>
              </div>
            );
          }}
        </For>
        </Show>
      </div>
    </>
  );
};
