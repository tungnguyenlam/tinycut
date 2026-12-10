import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

// Static guards for CSS/JSX rendering artifacts that have no DOM test harness.
// Each test names one artifact class we have already shipped once and must not
// reintroduce.
const studioCss = readFileSync(
  new URL("../src/styles/studio.css", import.meta.url),
  "utf8",
);
const timelineSrc = readFileSync(
  new URL("../src/components/Timeline.tsx", import.meta.url),
  "utf8",
);
const stageSrc = readFileSync(
  new URL("../src/components/Stage.tsx", import.meta.url),
  "utf8",
);
const appSrc = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
const exportSrc = readFileSync(
  new URL("../src/components/ExportDrawer.tsx", import.meta.url),
  "utf8",
);

interface CssRule {
  selector: string;
  decls: Map<string, string>;
}

/** Flat CSS rule parser: good enough for the hand-written studio stylesheet. */
function parseRules(source: string): CssRule[] {
  const withoutComments = source.replace(/\/\*[\s\S]*?\*\//g, "");
  const rules: CssRule[] = [];
  const pattern = /([^{}]+)\{([^{}]*)\}/g;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(withoutComments)) !== null) {
    const selector = match[1].trim().replace(/\s+/g, " ");
    // Skip at-rule preludes such as `@media …` / `@supports …`.
    if (selector.startsWith("@")) continue;
    const decls = new Map<string, string>();
    for (const decl of match[2].split(";")) {
      const idx = decl.indexOf(":");
      if (idx < 0) continue;
      decls.set(decl.slice(0, idx).trim(), decl.slice(idx + 1).trim());
    }
    rules.push({ selector, decls });
  }
  return rules;
}

const rules = parseRules(studioCss);

test("no CSS rule hides text overflow inside a flex or grid container", () => {
  // `text-overflow: ellipsis` is ignored on flex/grid containers: the anonymous
  // flex item is sliced mid-word with no truncation cue at all. Truncation has
  // to live on a block-level child (see `.tc-tl-sub-clip__text`).
  const offenders = rules
    .filter((rule) => {
      const display = rule.decls.get("display") ?? "";
      const isFlexOrGrid =
        display === "flex" ||
        display === "inline-flex" ||
        display === "grid" ||
        display === "inline-grid";
      return isFlexOrGrid && rule.decls.get("text-overflow") === "ellipsis";
    })
    .map((rule) => rule.selector);

  assert.deepEqual(
    offenders,
    [],
    `text-overflow: ellipsis has no effect on flex/grid containers: ${offenders.join(", ")}`,
  );
});

test("timeline subtitle cue labels truncate with a visible ellipsis", () => {
  // Regression guard: narrow cues used to render "I was talk" instead of
  // "I was talk…" because the label text sat directly in a flex container.
  const label = rules.find((rule) => rule.selector === ".tc-tl-sub-clip__text");
  assert.ok(label, "missing .tc-tl-sub-clip__text truncation rule");
  assert.equal(label.decls.get("display") ?? "block", "block");
  assert.equal(label.decls.get("min-width"), "0");
  assert.equal(label.decls.get("overflow"), "hidden");
  assert.equal(label.decls.get("white-space"), "nowrap");
  assert.equal(label.decls.get("text-overflow"), "ellipsis");

  assert.match(
    timelineSrc,
    /<span class="tc-tl-sub-clip__text">\{seg\.text\}<\/span>/,
    "timeline cue text must be wrapped in the truncating span",
  );
});

test("timeline reveals the playhead after a discrete seek", () => {
  // Regression guard: playback follow only runs while `state.playing()`, so a
  // paused seek (clicking a cue or subtitle row, arrow-key transport, a palette
  // jump) used to leave the playhead scrolled off-screen under the headers.
  // The reveal must be keyed off `seekNonce` — the signal `seekMs` bumps — and
  // must stay suppressed while the canvas is being drag-scrubbed.
  assert.match(
    timelineSrc,
    /computeSeekRevealScrollLeft\(\s*body\.scrollLeft,\s*body\.clientWidth,\s*contentX,?\s*\)/,
    "timeline must resolve the seek reveal against the scroll body",
  );
  assert.match(
    timelineSrc,
    /state\.seekNonce\(\)/,
    "timeline must react to seekNonce so paused seeks reveal the playhead",
  );
  assert.match(
    timelineSrc,
    /if \(dragging\) return;/,
    "seek reveal must not fight an in-progress drag scrub",
  );
});
test("redaction track bars drag-to-retime while plain clicks still select", () => {
  // The Privacy Shield lanes gained drag-to-retime parity with subtitle clips:
  // the press arms a drag that only activates past the click threshold, retimes
  // through the shared clamping helper, and suppresses the trailing click so a
  // drag never double-fires as a select+seek.
  assert.match(
    timelineSrc,
    /onPointerDown=\{\(e\) => beginRedClipDrag\(e, track\.track_id\)\}/,
    "track bars must arm the drag gesture on pointer down",
  );
  assert.match(
    timelineSrc,
    /onPointerMove=\{moveRedClipDrag\}/,
    "redaction lanes must route pointer moves into the drag handler",
  );
  assert.match(
    timelineSrc,
    /dragRedactionTrack\(drag\.origTrack/,
    "the drag must retime from the pre-drag track through dragRedactionTrack",
  );
  assert.match(
    timelineSrc,
    /Math\.abs\(dxPx\) < REDACTION_CLIP_DRAG_THRESHOLD_PX/,
    "tiny hand tremor must not retime a privacy track",
  );
  assert.match(
    timelineSrc,
    /if \(suppressTrackBarClick\) \{/,
    "a completed drag must not also fire the click-to-select handler",
  );

  const bar = rules.find((rule) => rule.selector === ".tc-tl-rbar");
  assert.ok(bar, "missing .tc-tl-rbar rule");
  assert.equal(bar.decls.get("cursor"), "grab", "draggable bars need a grab cursor");
  assert.equal(
    bar.decls.get("touch-action"),
    "none",
    "touch drags must not be swallowed by the timeline scroll",
  );
  assert.ok(
    rules.some((rule) => rule.selector === ".tc-tl-rbar--dragging"),
    "the live drag needs its own lifted/outline style hook",
  );
});

test("transport capsule brackets playback with both jump-to-edge buttons", () => {
  // Regression guard: the capsule shipped with "Jump to start" but no
  // counterpart, so a mouse-only user could reach t=0 but never the end of the
  // media — even though `Home`/`End` both worked and the shortcuts sheet
  // already advertised "Jump to Start / End". Both edges must be clickable, and
  // both must name their shortcut so the gesture is discoverable.
  assert.match(
    stageSrc,
    /aria-label="Jump to start \(Home\)"/,
    "jump-to-start must announce its Home shortcut",
  );
  assert.match(
    stageSrc,
    /aria-label="Jump to end \(End\)"/,
    "jump-to-end must announce its End shortcut",
  );
  assert.match(
    stageSrc,
    /<IconSkipForward \/>/,
    "jump-to-end needs its own skip-forward glyph, not a reused one",
  );

  // The button and the `End` key must resolve the same target through the same
  // helper, or a click and the shortcut can land on different frames.
  assert.match(
    stageSrc,
    /resolveTimelineEndMs\(state\.project\(\)\.media\.duration_ms\)/,
    "jump-to-end must resolve its target through resolveTimelineEndMs",
  );
  assert.match(
    stageSrc,
    /state\.seekMs\(timelineEndMs\(\)\)/,
    "jump-to-end must seek through the shared end target",
  );
  assert.match(
    appSrc,
    /resolveTimelineEndMs\(state\.project\(\)\.media\.duration_ms\)/,
    "the End key must resolve its target through the same helper",
  );
});

test("export preview windows long renders instead of mounting every line", () => {
  // Regression guard: the preview box is ~220 px tall, so rendering a whole
  // hour-long export put thousands of rows in the sheet and rebuilt them on
  // every format / style / cut toggle. The preview must go through the shared
  // windowing helper, and the collapsed tail must be labelled rather than
  // silently hidden.
  assert.match(
    exportSrc,
    /resolveExportPreviewWindow\(\s*previewText\(\)\s*\)/,
    "the export preview must be windowed through resolveExportPreviewWindow",
  );
  assert.match(
    exportSrc,
    /<For each=\{lines\(\)\}>/,
    "the preview must render the windowed lines, not the raw split",
  );
  assert.doesNotMatch(
    exportSrc,
    /previewText\(\)\.split\("\\n"\)/,
    "the preview must not split the whole render into the DOM",
  );

  // The footer only shows when a tail was actually collapsed, and it says the
  // file on disk / clipboard is still complete.
  assert.match(
    exportSrc,
    /<Show when=\{previewWindow\(\)\.truncated\}>/,
    "the truncation footer must be conditional on a collapsed tail",
  );
  assert.match(
    exportSrc,
    /class="tc-code-box__more tc-muted"/,
    "the truncation footer needs its own style hook",
  );
  assert.match(
    exportSrc,
    /Save and Copy still write\s+the full file\./,
    "the footer must reassure that the exported file is not truncated",
  );

  // The group subtitle reports "shown of total" once truncated, so the line
  // count in the header stops lying about what is on screen.
  assert.match(
    exportSrc,
    /\$\{previewWindow\(\)\.shownLines\} of \$\{previewWindow\(\)\.totalLines\} lines/,
    "the header count must fall back to shown-of-total when truncated",
  );

  const more = rules.find((rule) => rule.selector === ".tc-code-box__more");
  assert.ok(more, "missing .tc-code-box__more footer rule");
  assert.ok(
    more.decls.has("border-top"),
    "the footer must read as a separate block from the code rows",
  );
});

test("timeline subtitle lane offers a discoverable double-click insert affordance", () => {
  // Regression guard: dropping a new cue used to require scrubbing the playhead
  // first and then pressing `I`. The lane now takes a double-click at the
  // clicked position, but only on empty space — a double-click on a cue chip
  // must stay the chip's own select/retime gesture.
  const lane = rules.find((rule) => rule.selector === ".tc-tl-lane--sub");
  assert.ok(lane, "missing .tc-tl-lane--sub rule");
  assert.equal(
    lane.decls.get("cursor"),
    "copy",
    "empty subtitle-lane space must signal that a double-click adds a cue",
  );

  assert.match(
    timelineSrc,
    /onDblClick=\{onSubtitleLaneDblClick\}/,
    "subtitle lane must handle double-clicks",
  );
  assert.match(
    timelineSrc,
    /target\?\.closest\("\.tc-tl-sub-clip"\)/,
    "double-click insert must ignore cue chips",
  );
  assert.match(
    timelineSrc,
    /state\.insertSubtitleCueAtTime\(\s*clickMs,\s*"timeline"\s*\)/,
    "double-click insert must create the cue at the clicked time",
  );
  assert.match(
    timelineSrc,
    /title="Double-click an empty spot to add a subtitle line here/,
    "subtitle lane must document the double-click gesture",
  );
});

test("timeline subtitle clips expose draggable in / out point handles", () => {
  // Regression guard: the only way to set a cue's exact in / out point used to
  // be scrubbing the playhead and pressing `[` / `]`, which is unusable on a
  // dense transcript. Clips now carry edge handles that resize the cue the
  // pointer is already on, clamped by the shared pure helper.
  const handle = rules.find((rule) => rule.selector === ".tc-tl-sub-handle");
  assert.ok(handle, "missing .tc-tl-sub-handle rule");
  assert.equal(
    handle.decls.get("cursor"),
    "ew-resize",
    "edge handles must read as a horizontal resize",
  );
  assert.equal(
    handle.decls.get("position"),
    "absolute",
    "edge handles must not steal layout width from the cue label",
  );
  assert.equal(
    handle.decls.get("touch-action"),
    "none",
    "a touch drag on a handle must not scroll the timeline instead of resizing",
  );
  const handleWidth = Number.parseFloat(handle.decls.get("width") ?? "0");
  assert.ok(
    handleWidth >= 6,
    `edge handles need a real grab target, got ${handle.decls.get("width")}`,
  );

  // Both edges are wired, through the shared helper, not a local copy of the
  // clamping maths.
  assert.match(
    timelineSrc,
    /beginSubClipEdgeDrag\(e, seg\.id, "in"\)/,
    "subtitle clips must arm an in-point drag",
  );
  assert.match(
    timelineSrc,
    /beginSubClipEdgeDrag\(e, seg\.id, "out"\)/,
    "subtitle clips must arm an out-point drag",
  );
  assert.match(
    timelineSrc,
    /resizeSubtitleClipEdge\(\{[\s\S]*?segment: drag\.origSeg,[\s\S]*?prevEndMs,[\s\S]*?nextStartMs,/, 
    "clip-edge resize must go through the shared helper with both neighbour bounds",
  );
  assert.match(
    timelineSrc,
    /subtitleClipNeighbors\(/,
    "clip-edge resize must clamp against the adjacent cues",
  );

  // A resize is one undo step with a name, and the toast says where the edge
  // landed plus why it stopped when it could not follow the pointer.
  assert.match(
    timelineSrc,
    /state\.pushUndo\(\s*drag\.edge === "in" \? "Resize subtitle in-point" : "Resize subtitle out-point"\s*\)/,
    "a clip-edge resize must be one named undo step",
  );
  assert.match(
    timelineSrc,
    /Set subtitle \$\{edgeLabel\}-point to \$\{formatSegTime\(edgeMs\)\}/,
    "the clip-edge toast must report the new edge time",
  );
  for (const note of [
    "start of the timeline",
    "end of the media",
    "neighbouring line",
    "minimum cue length",
  ]) {
    assert.match(
      timelineSrc,
      new RegExp(note.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")),
      `the clip-edge toast must explain why the edge stopped: ${note}`,
    );
  }

  // The clip's own gesture hints and the lane tooltip have to teach the new
  // handles, otherwise they stay invisible on a 16px-wide cue.
  assert.match(
    timelineSrc,
    /drag the edges to trim/,
    "the clip tooltip and label must mention the edge handles",
  );
  assert.match(
    timelineSrc,
    /drag its edges to set the in \/ out point/,
    "the subtitle lane tooltip must mention the edge handles",
  );
});

const domainExtSrc = readFileSync(
  new URL("../src/domainExt.ts", import.meta.url),
  "utf8",
);
const mediaEngineSrc = readFileSync(
  new URL("../../../crates/media-engine/src/lib.rs", import.meta.url),
  "utf8",
);

test("the spoken-PII audio zero-leak pad matches the Rust censor window", () => {
  // ASR word timings hug the vowel of a digit, so a censor window that stops
  // exactly at the cue bounds leaks the leading consonant or trailing sibilant
  // of a spoken phone or card number. `media-engine` grows every window by a
  // fixed margin before building the FFmpeg filtergraph; the export sheet quotes
  // that margin back to the user, so drift between the two would be a lie.
  const rust = mediaEngineSrc.match(
    /pub const AUDIO_REDACT_ZERO_LEAK_PAD_MS:\s*u64\s*=\s*(\d+);/,
  );
  assert.ok(rust, "missing AUDIO_REDACT_ZERO_LEAK_PAD_MS in media-engine");
  const web = domainExtSrc.match(
    /export const AUDIO_REDACT_ZERO_LEAK_PAD_MS\s*=\s*(\d+);/,
  );
  assert.ok(web, "missing AUDIO_REDACT_ZERO_LEAK_PAD_MS in domainExt");
  assert.equal(
    web[1],
    rust[1],
    "the web-side pad must match the Rust censor window pad",
  );

  // The pad has to be applied at the single filtergraph choke point, not by
  // callers that remember to widen their own ranges.
  assert.match(
    mediaEngineSrc,
    /build_audio_redaction_filter_with_pad\(ranges, AUDIO_REDACT_ZERO_LEAK_PAD_MS\)/,
    "build_audio_redaction_filter must apply the zero-leak pad itself",
  );
  assert.match(
    exportSrc,
    /AUDIO_REDACT_ZERO_LEAK_PAD_MS/,
    "the redacted-video export summary must surface the audio zero-leak pad",
  );
});
