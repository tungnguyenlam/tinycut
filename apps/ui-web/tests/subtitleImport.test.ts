import assert from "node:assert/strict";
import test from "node:test";
import {
  describeSubtitleImport,
  parseSubtitleImport,
  renderExportLocal,
} from "../src/domainExt.ts";

// ---------------------------------------------------------------------------
// SRT
// ---------------------------------------------------------------------------

test("parses a well-formed SRT file with comma milliseconds", () => {
  const raw = [
    "1",
    "00:00:01,000 --> 00:00:04,000",
    "Xin chào,",
    "chúng ta bắt đầu.",
    "",
    "2",
    "00:00:05,250 --> 00:00:07,000",
    "Hello world.",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.format, "srt");
  assert.equal(result.error, null);
  assert.equal(result.skipped, 0);
  assert.deepEqual(result.cues, [
    {
      start_ms: 1000,
      end_ms: 4000,
      text: "Xin chào,\nchúng ta bắt đầu.",
      speaker: null,
    },
    { start_ms: 5250, end_ms: 7000, text: "Hello world.", speaker: null },
  ]);
});

test("accepts dot milliseconds and single-digit hours in SRT", () => {
  const raw = "1\n1:02:03.500 --> 1:02:05.000\nDot millis fine.\n";
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.cues.length, 1);
  assert.equal(result.cues[0].start_ms, (3600 + 120 + 3) * 1000 + 500);
  assert.equal(result.cues[0].end_ms, (3600 + 120 + 5) * 1000);
});

test("sorts cues chronologically even when the file is out of order", () => {
  const raw = [
    "1",
    "00:00:10,000 --> 00:00:12,000",
    "Third",
    "",
    "2",
    "00:00:00,000 --> 00:00:02,000",
    "First",
    "",
    "3",
    "00:00:05,000 --> 00:00:07,000",
    "Second",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.deepEqual(
    result.cues.map((c) => c.text),
    ["First", "Second", "Third"]
  );
});

test("strips inline tags, keeps words and line breaks", () => {
  const raw = "1\n00:00:01,000 --> 00:00:03,000\n<i>Hi</i> <v Alex>there\nsecond line\n";
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.cues[0].text, "Hi there\nsecond line");
  // The `<v Alex>` voice span is recovered as the cue speaker.
  assert.equal(result.cues[0].speaker, "Alex");
});

test("recovers speaker from the first WebVTT voice span and trims it", () => {
  const raw = [
    "WEBVTT",
    "",
    "00:00:01.000 --> 00:00:03.000",
    "<v   Co-Host  >Sure, here we go.",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.cues[0].speaker, "Co-Host");
  assert.equal(result.cues[0].text, "Sure, here we go.");
});

test("an unsafe or nameless voice span carries no speaker but never breaks the cue", () => {
  const empty = parseSubtitleImport(
    "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n<v >No name here\n"
  );
  assert.equal(empty.ok, true);
  assert.equal(empty.cues[0].speaker, null);
  assert.equal(empty.cues[0].text, "No name here");

  const long = parseSubtitleImport(
    `WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n<v ${"x".repeat(65)}>Overlong name\n`
  );
  assert.equal(long.ok, true);
  assert.equal(long.cues[0].speaker, null);
  assert.equal(long.cues[0].text, "Overlong name");

  // A C1 control character (U+009B, CSI) in the voice-span name is unsafe just
  // like a C0 one: `safe_vtt_voice` drops it via `char::is_control()`, and the
  // shared `isSafeVoiceSpanName` rule (\p{Cc}) must agree on import too.
  const c1 = parseSubtitleImport(
    "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n<v esc\u009bsq>C1 name\n"
  );
  assert.equal(c1.ok, true);
  assert.equal(c1.cues[0].speaker, null);
  assert.equal(c1.cues[0].text, "C1 name");

  // Only the first voice span wins; later spans are just stripped tags.
  const second = parseSubtitleImport(
    "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n<v Alice>text <v Bob>more\n"
  );
  assert.equal(second.ok, true);
  assert.equal(second.cues[0].speaker, "Alice");
  assert.equal(second.cues[0].text, "text more");
});

test("counts malformed blocks as skipped without failing the good ones", () => {
  const raw = [
    "1",
    "00:00:01,000 --> 00:00:03,000",
    "Good cue",
    "",
    "no timing here at all",
    "",
    "3",
    "not a timestamp --> 00:00:09,000",
    "Bad timing",
    "",
    "4",
    "00:00:20,000 --> 00:00:15,000",
    "End before start",
    "",
    "5",
    "00:00:30,000 --> 00:00:32,000",
    "00:00:32,000",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.cues.length, 2);
  // "no timing", "bad timing", and "end before start" are skipped; the first
  // and last blocks become valid cues (the last one's extra timestamp-looking
  // line is just more text).
  assert.equal(result.skipped, 3);
});

test("imports WebVTT cues whose timestamps omit the fractional part", () => {
  // WebVTT's own parsers (browsers, ffmpeg) treat `.mmm` as optional, so
  // real-world captions like these must import instead of every block being
  // skipped as "invalid timing". Both field shapes and a mixed file work.
  const raw = [
    "WEBVTT",
    "",
    "00:00:05 --> 00:00:07",
    "Integer three-field",
    "",
    "01:30 --> 02:00",
    "Integer two-field",
    "",
    "00:00:09.5 --> 00:00:11",
    "Mixed fraction",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.format, "vtt");
  assert.equal(result.skipped, 0);
  // Sorted by start_ms: 5s, 9.5s, 90s.
  assert.deepEqual(
    result.cues.map((c) => [c.start_ms, c.end_ms]),
    [
      [5000, 7000],
      [9500, 11000],
      [90000, 120000],
    ]
  );
});

test("tolerates an SRT timing line that omits the milliseconds fraction", () => {
  // The SRT/WebVTT timing grammar is shared on purpose, so SRT gains the same
  // leniency: an integer-second timestamp is unambiguous and imports rather
  // than failing the whole file as malformed.
  const result = parseSubtitleImport(
    "1\n00:00:01 --> 00:00:03\nInteger SRT cue\n"
  );
  assert.equal(result.ok, true);
  assert.equal(result.cues.length, 1);
  assert.equal(result.cues[0].start_ms, 1000);
  assert.equal(result.cues[0].end_ms, 3000);
  assert.equal(result.skipped, 0);
});

test("still rejects timestamps that only look fractionless-shaped", () => {
  const raw = [
    "WEBVTT",
    "",
    "00:00:01. --> 00:00:02",
    "Trailing dot with no digits",
    "",
    "01:23:45.1234 --> 01:23:47",
    "Four fraction digits",
    "",
    "not a timestamp --> 00:00:09",
    "No digits at all",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, false);
  assert.equal(result.skipped, 3);
  assert.match(result.error ?? "", /timing/);
});

test("drops empty-text cues silently", () => {
  const raw = "1\n00:00:01,000 --> 00:00:02,000\n\n2\n00:00:03,000 --> 00:00:04,000\nReal text\n";
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.cues.length, 1);
  assert.equal(result.cues[0].text, "Real text");
  assert.equal(result.skipped, 0);
});

test("rejects an SRT file whose every block is malformed", () => {
  const result = parseSubtitleImport("just some prose\n\nand more prose\n");
  assert.equal(result.ok, false);
  assert.equal(result.format, "srt");
  assert.equal(result.skipped, 2);
  assert.match(result.error ?? "", /timing/);
});

test("rejects an empty file", () => {
  const result = parseSubtitleImport("  \n\n \n");
  assert.equal(result.ok, false);
  assert.match(result.error ?? "", /empty/i);
});

test("strips a UTF-8 BOM before parsing", () => {
  const raw = "\uFEFF1\n00:00:01,000 --> 00:00:02,000\nBOM'd file\n";
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.cues[0].text, "BOM'd file");
});

test("normalizes CRLF line endings", () => {
  const raw =
    "1\r\n00:00:01,000 --> 00:00:03,000\r\nLine one\r\nLine two\r\n\r\n";
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.cues[0].text, "Line one\nLine two");
});

// ---------------------------------------------------------------------------
// WebVTT
// ---------------------------------------------------------------------------

test("parses a WebVTT file with header, cue identifiers and NOTE blocks", () => {
  const raw = [
    "WEBVTT",
    "language:vi-VN",
    "",
    "NOTE annotation blocks are not cues",
    "",
    "intro",
    "00:00:01.000 --> 00:00:03.000 align:start position:10%",
    "<v Host>Intro line",
    "",
    "00:01:05.500 --> 00:01:08.000",
    "Full hour form cue.",
    "",
    "01:09.000 --> 01:11.000",
    "Hour-optional cue",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.format, "vtt");
  assert.equal(result.skipped, 0);
  assert.deepEqual(result.cues, [
    { start_ms: 1000, end_ms: 3000, text: "Intro line", speaker: "Host" },
    { start_ms: 65500, end_ms: 68000, text: "Full hour form cue.", speaker: null },
    { start_ms: 69000, end_ms: 71000, text: "Hour-optional cue", speaker: null },
  ]);
});

test("ignores STYLE and REGION blocks in WebVTT", () => {
  const raw = [
    "WEBVTT",
    "",
    "STYLE",
    "::cue { color: yellow }",
    "",
    "REGION id=top",
    "",
    "00:00:02.000 --> 00:00:04.000",
    "Only real cue",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.format, "vtt");
  assert.equal(result.cues.length, 1);
  assert.equal(result.skipped, 0);
});

test("rejects a VTT file with no usable cues", () => {
  const result = parseSubtitleImport("WEBVTT\n\nNOTE just a note\n");
  assert.equal(result.ok, false);
  assert.equal(result.format, "vtt");
  assert.match(result.error ?? "", /No subtitle cues/);
});

test("rejects nonsense timestamps in either side", () => {
  const bad = parseSubtitleImport("WEBVTT\n\n99:99:99.000 --> 00:00:02.000\nX\n");
  assert.equal(bad.ok, false);
  const badEnd = parseSubtitleImport("WEBVTT\n\n00:00:01.000 --> abc\nX\n");
  assert.equal(badEnd.ok, false);
});

// ---------------------------------------------------------------------------
// ASS / SSA
// ---------------------------------------------------------------------------

test("parses a well-formed ASS script with centisecond timestamps", () => {
  const raw = [
    "[Script Info]",
    "Title: TinyCut Subtitles",
    "ScriptType: v4.00+",
    "",
    "[V4+ Styles]",
    "Format: Name, Fontname, Fontsize",
    "Style: Default,Arial,20",
    "",
    "[Events]",
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
    "Dialogue: 0,0:00:01.00,0:00:04.00,Default,,0,0,0,,Hello world.",
    "Dialogue: 0,0:00:05.25,0:00:07.00,Default,,0,0,0,,Second cue.",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.format, "ass");
  assert.equal(result.skipped, 0);
  assert.equal(result.error, null);
  assert.deepEqual(result.cues, [
    {
      start_ms: 1000,
      end_ms: 4000,
      text: "Hello world.",
      speaker: null,
    },
    {
      start_ms: 5250,
      end_ms: 7000,
      text: "Second cue.",
      speaker: null,
    },
  ]);
});

test("ASS import strips override tags, keeps \\N breaks, and reads the Name speaker", () => {
  const raw = [
    "[Script Info]",
    "Title: tagged",
    "",
    "[Events]",
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
    "Dialogue: 0,0:00:01.00,0:00:03.00,Default,Host,0,0,0,,{\\an8\\pos(960,540)}Hello{\\i1} there,\\Nsecond line\\hdone.",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.format, "ass");
  assert.equal(result.cues.length, 1);
  assert.equal(result.cues[0].speaker, "Host");
  assert.equal(result.cues[0].text, "Hello there,\nsecond line done.");
});

test("ASS import restores the exporters' literal-brace escapes instead of eating them", () => {
  // Both ASS writers (Rust `export_ass_with_style` and the web previewer)
  // escape `{`/`}` as `\{`/`\}` so literal braces in technical transcripts
  // survive the file. The importer must undo exactly that escape: the old
  // stripper matched `{a: 1\}` inside `const x = \{a: 1\}` and left the
  // braces gone with a stray backslash behind.
  const raw = [
    "[Script Info]",
    "Title: braces",
    "",
    "[Events]",
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
    "Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,const x = \\{a: 1\\}; type Pair = \\{first: string\\};",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.format, "ass");
  assert.equal(result.cues.length, 1);
  assert.equal(
    result.cues[0].text,
    "const x = {a: 1}; type Pair = {first: string};"
  );
});

test("ASS import drops override blocks but keeps escaped braces in the same cue", () => {
  const raw = [
    "[Script Info]",
    "Title: mixed",
    "",
    "[Events]",
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
    "Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\i1}say \\{hi\\}{\\i0} then {\\an8}done",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.cues.length, 1);
  assert.equal(result.cues[0].text, "say {hi} then done");
});

test("ASS import drops a C1 control character in the Name speaker field", () => {
  // U+009B (CSI) is a C1 control char; `safeSpeakerLabel` shares the
  // `isSafeVoiceSpanName` (\p{Cc}) rule, so it must reject the label just like
  // the WebVTT importer does instead of surfacing a control char as a speaker.
  const raw = [
    "[Script Info]",
    "Title: c1",
    "",
    "[Events]",
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
    "Dialogue: 0,0:00:01.00,0:00:03.00,Default,esc\u009bsq,0,0,0,,C1 name speaker",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.cues.length, 1);
  assert.equal(result.cues[0].speaker, null);
  assert.equal(result.cues[0].text, "C1 name speaker");
});

test("ASS import skips Comment lines and counts malformed Dialogue timings", () => {
  const raw = [
    "[Script Info]",
    "Title: mixed",
    "",
    "[Events]",
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
    "Comment: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,a scripted note",
    "Dialogue: 0,bad,,Default,,0,0,0,,unparseable start",
    "Dialogue: 0,0:00:09.00,0:00:08.00,Default,,0,0,0,,end before start",
    "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,",
    "Dialogue: 0,0:00:02.00,0:00:04.00,Default,,0,0,0,,good one",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.format, "ass");
  assert.equal(result.skipped, 2);
  assert.equal(result.cues.length, 1);
  assert.equal(result.cues[0].text, "good one");
});

test("ASS import sorts out-of-order events and keeps commas in the text tail", () => {
  const raw = [
    "[Script Info]",
    "Title: order",
    "",
    "[Events]",
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
    "Dialogue: 0,0:00:05.00,0:00:06.00,Default,,0,0,0,,later, first field is fine",
    "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,earlier cue",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.deepEqual(
    result.cues.map((c) => c.text),
    ["earlier cue", "later, first field is fine"]
  );
});

test("rejects an ASS script with no usable Dialogue cues", () => {
  const result = parseSubtitleImport(
    "[Script Info]\nTitle: empty\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
  );
  assert.equal(result.ok, false);
  assert.equal(result.format, "ass");
  assert.match(result.error ?? "", /No subtitle cues/);
});

test("detects ASS case-insensitively even with a BOM and CRLF line endings", () => {
  const raw =
    "\uFEFF[script info]\r\nTitle: x\r\n\r\n[Events]\r\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,ok\r\n";
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.format, "ass");
  assert.equal(result.cues.length, 1);
});

// ---------------------------------------------------------------------------
// Toast summary
// ---------------------------------------------------------------------------

test("describeSubtitleImport counts cues and skipped blocks", () => {
  const result = parseSubtitleImport(
    "1\n00:00:01,000 --> 00:00:02,000\nOne\n\ngarbage\n"
  );
  assert.equal(
    describeSubtitleImport(result, "talk.srt"),
    "Imported 1 subtitle cue from talk.srt. 1 malformed block skipped."
  );
});

test("describeSubtitleImport pluralizes a single cue", () => {
  const result = parseSubtitleImport("1\n00:00:01,000 --> 00:00:02,000\nOne\n");
  assert.equal(
    describeSubtitleImport(result, "a.srt"),
    "Imported 1 subtitle cue from a.srt."
  );
});
// ---------------------------------------------------------------------------
// Literal angle-bracket text must survive (regression: the importer used to
// strip every `<…>` span, silently destroying legitimate caption content)
// ---------------------------------------------------------------------------

test("SRT import keeps literal angle-bracket text such as math expressions", () => {
  const raw = [
    "1",
    "00:00:01,000 --> 00:00:03,000",
    "if a < b and c > d",
    "",
    "2",
    "00:00:04,000 --> 00:00:06,000",
    "score 3<5>2 and user<3",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.deepEqual(
    result.cues.map((c) => c.text),
    ["if a < b and c > d", "score 3<5>2 and user<3"]
  );
});

test("WebVTT import keeps literal angle brackets but still strips spec tags", () => {
  const raw =
    "WEBVTT\n\n" +
    "00:00:01.000 --> 00:00:03.000\n" +
    "<b>bold</b> <i>ital</i> <u>under</u> <c.yellow>class</c> <v Alex>voice\n" +
    "<ruby>漢<rt>kan</rt></ruby> <00:02.500>tick\n" +
    "\n" +
    "00:00:04.000 --> 00:00:06.000\n" +
    "compare 10 < 20 with a -> arrow\n";
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.cues[0].text, "bold ital under class voice\n漢kan tick");
  assert.equal(result.cues[1].text, "compare 10 < 20 with a -> arrow");
});

test("ASS import keeps literal angle-bracket text while dropping overrides", () => {
  const raw = [
    "[Script Info]",
    "Title: brackets",
    "",
    "[Events]",
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
    "Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\an8}if a < b then c > d",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.format, "ass");
  assert.equal(result.cues.length, 1);
  assert.equal(result.cues[0].text, "if a < b then c > d");
});

// ---------------------------------------------------------------------------
// U+FEFF round-trip parity — the importer must mirror the exporters' Rust trim
// ---------------------------------------------------------------------------
// U+FEFF (zero-width no-break space / BOM) is *not* Unicode White_Space, so
// Rust `str::trim` — and every export writer, the Rust writers and the
// `rustTrim`-based web previewer alike — keeps it inside cue text and speaker
// labels. JS-native `.trim()` strips it (ECMAScript WhiteSpace explicitly
// includes U+FEFF), so before this fix re-importing a TinyCut export silently
// dropped those characters from the stored text and speaker labels. U+FEFF is
// ubiquitous in text copied from Word/Teams/PDF, and the importer is the exact
// inverse of the exporters: it must put back what they wrote.

test("SRT import keeps U+FEFF at cue-text edges", () => {
  const raw = [
    "1",
    "00:00:01,000 --> 00:00:04,000",
    "\u{FEFF}Hello there,",
    "second line\u{FEFF}",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.deepEqual(result.cues.map((c) => c.text), [
    "\u{FEFF}Hello there,\nsecond line\u{FEFF}",
  ]);
});

test("WebVTT import keeps a U+FEFF-prefixed <v> voice-span speaker", () => {
  const raw = [
    "WEBVTT",
    "",
    "00:00:01.000 --> 00:00:04.000",
    "<v \u{FEFF}Host>hello",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.cues[0].speaker, "\u{FEFF}Host");
  assert.equal(result.cues[0].text, "hello");
});

test("ASS import keeps U+FEFF in the Dialogue Name and text", () => {
  const raw = [
    "[Script Info]",
    "Title: feff",
    "",
    "[Events]",
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
    "Dialogue: 0,0:00:01.00,0:00:03.00,Default,\u{FEFF}Host,0,0,0,,\u{FEFF}Hello",
    "",
  ].join("\n");
  const result = parseSubtitleImport(raw);
  assert.equal(result.ok, true);
  assert.equal(result.format, "ass");
  assert.equal(result.cues[0].speaker, "\u{FEFF}Host");
  assert.equal(result.cues[0].text, "\u{FEFF}Hello");
});

test("VTT export re-imports U+FEFF text and speakers byte-identically", () => {
  const transcript = {
    locale: "en-US",
    segments: [
      {
        id: "s1",
        start_ms: 0,
        end_ms: 1500,
        raw_asr: "",
        llm_draft: null,
        text: "\u{FEFF}Hello there.",
        speaker: "\u{FEFF}Host",
        words: [],
      },
    ],
  };
  const media = {
    id: "m1",
    path: "/tmp/demo.mp4",
    duration_ms: 1500,
    width: 1920,
    height: 1080,
    fps: 30,
  };
  const vtt = renderExportLocal(transcript as never, media as never, "vtt");
  const parsed = parseSubtitleImport(vtt);
  assert.equal(parsed.ok, true);
  assert.equal(parsed.cues.length, 1);
  assert.equal(parsed.cues[0].text, "\u{FEFF}Hello there.");
  assert.equal(parsed.cues[0].speaker, "\u{FEFF}Host");
});
