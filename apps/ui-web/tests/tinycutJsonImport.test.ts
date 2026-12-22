import assert from "node:assert/strict";
import test from "node:test";
import {
  describeSubtitleImport,
  parseSubtitleImport,
  sanitizeSpeakerLabel,
} from "../src/domainExt.ts";

// ---------------------------------------------------------------------------
// TinyCut machine-readable transcript JSON import (the `.json` export round-trip)
// ---------------------------------------------------------------------------

const EXPORT_DOC = JSON.stringify(
  {
    version: 1,
    locale: "vi-VN",
    cues: [
      {
        index: 1,
        start_ms: 1000,
        end_ms: 4000,
        start_timecode: "00:00:01.000",
        end_timecode: "00:00:04.000",
        speaker: "Alice",
        text: "Xin chào,\nchúng ta bắt đầu.",
        words: [
          { word: "Xin", start_ms: 1000, end_ms: 1400, confidence: 0.98 },
          { word: "chào,", start_ms: 1400, end_ms: 1900, confidence: 0.97 },
        ],
      },
      {
        index: 2,
        start_ms: 5250,
        end_ms: 7000,
        start_timecode: "00:00:05.250",
        end_timecode: "00:00:07.000",
        speaker: "",
        text: "Hello world.",
        words: [],
      },
    ],
  },
  null,
  2
);

test("round-trips a TinyCut JSON export with speakers and word timings", () => {
  const result = parseSubtitleImport(EXPORT_DOC);
  assert.equal(result.ok, true);
  assert.equal(result.format, "tinycut-json");
  assert.equal(result.error, null);
  assert.equal(result.skipped, 0);
  assert.deepEqual(result.cues, [
    {
      start_ms: 1000,
      end_ms: 4000,
      text: "Xin chào,\nchúng ta bắt đầu.",
      speaker: "Alice",
      words: [
        { word: "Xin", start_ms: 1000, end_ms: 1400, confidence: 0.98 },
        { word: "chào,", start_ms: 1400, end_ms: 1900, confidence: 0.97 },
      ],
    },
    { start_ms: 5250, end_ms: 7000, text: "Hello world.", speaker: null },
  ]);
});

test("sorts cues chronologically even when the document is out of order", () => {
  const doc = JSON.stringify({
    version: 1,
    cues: [
      { start_ms: 5000, end_ms: 6000, text: "second", speaker: null, words: [] },
      { start_ms: 1000, end_ms: 2000, text: "first", speaker: null, words: [] },
    ],
  });
  const result = parseSubtitleImport(doc);
  assert.equal(result.ok, true);
  assert.deepEqual(
    result.cues.map((c) => c.text),
    ["first", "second"]
  );
});

test("skips malformed cues and counts them instead of failing the file", () => {
  const doc = JSON.stringify({
    version: 1,
    cues: [
      { start_ms: 0, end_ms: 1000, text: "good", speaker: null },
      { start_ms: 2000, end_ms: 2000, text: "zero-length", speaker: null },
      { start_ms: 3000, end_ms: 2000, text: "backwards", speaker: null },
      { start_ms: -5, end_ms: 1000, text: "negative", speaker: null },
      { start_ms: 1.5, end_ms: 2500, text: "fractional", speaker: null },
      { start_ms: 4000, end_ms: 5000, text: "   \n  ", speaker: null },
      { start_ms: 6000, end_ms: 7000, speaker: null },
      "not-an-object",
    ],
  });
  const result = parseSubtitleImport(doc);
  assert.equal(result.ok, true);
  assert.equal(result.skipped, 7);
  assert.deepEqual(
    result.cues.map((c) => c.text),
    ["good"]
  );
});

test("drops unsafe speakers and malformed word rows, keeps the cue", () => {
  const doc = JSON.stringify({
    version: 1,
    cues: [
      {
        start_ms: 0,
        end_ms: 1000,
        text: "line",
        speaker: "<script>alert(1)</script>",
        words: [
          { word: "ok", start_ms: 0, end_ms: 500, confidence: 0.9 },
          { word: "bad-confidence", start_ms: 0, end_ms: 500, confidence: "high" },
          { start_ms: 0, end_ms: 500, confidence: 0.5 },
          { word: "backwards", start_ms: 900, end_ms: 100, confidence: 0.5 },
        ],
      },
    ],
  });
  const result = parseSubtitleImport(doc);
  assert.equal(result.ok, true);
  assert.equal(result.cues[0]?.speaker, null);
  // Only the well-formed, forward-timed word row survives.
  assert.deepEqual(result.cues[0]?.words, [
    { word: "ok", start_ms: 0, end_ms: 500, confidence: 0.9 },
  ]);
});

test("collapses CRLF and trims blank text lines like the other formats", () => {
  const doc = JSON.stringify({
    version: 1,
    cues: [{ start_ms: 0, end_ms: 1000, text: "  one  \r\n\r\n  two\t", speaker: null }],
  });
  const result = parseSubtitleImport(doc);
  assert.equal(result.ok, true);
  assert.equal(result.cues[0]?.text, "one\ntwo");
});

test("refuses broken JSON, foreign objects, and unsupported versions", () => {
  const notJson = parseSubtitleImport('{ "version": 1, "cues": [ broken }');
  assert.equal(notJson.ok, false);
  assert.equal(notJson.format, "tinycut-json");
  assert.match(notJson.error ?? "", /could not be parsed as JSON/);

  const array = parseSubtitleImport("[1, 2, 3]");
  assert.equal(array.ok, false);
  assert.match(array.error ?? "", /not a JSON object/);

  const noVersion = parseSubtitleImport(JSON.stringify({ cues: [] }));
  assert.equal(noVersion.ok, false);
  assert.match(noVersion.error ?? "", /missing its `version` field/);

  const v2 = parseSubtitleImport(JSON.stringify({ version: 2, cues: [] }));
  assert.equal(v2.ok, false);
  assert.match(v2.error ?? "", /Unsupported transcript JSON version: 2/);

  const noCues = parseSubtitleImport(JSON.stringify({ version: 1, cues: "nope" }));
  assert.equal(noCues.ok, false);
  assert.match(noCues.error ?? "", /no `cues` array/);
});

test("reports an empty or fully-malformed document distinctly", () => {
  const empty = parseSubtitleImport(JSON.stringify({ version: 1, cues: [] }));
  assert.equal(empty.ok, false);
  assert.match(empty.error ?? "", /carries no cues/);

  const allBad = parseSubtitleImport(
    JSON.stringify({ version: 1, cues: [{ start_ms: 0, end_ms: 0, text: "x" }] })
  );
  assert.equal(allBad.ok, false);
  assert.match(allBad.error ?? "", /invalid timing or text/);
  assert.equal(allBad.skipped, 1);
});

test("SRT and VTT still parse exactly as before (no words key)", () => {
  const srt = parseSubtitleImport(
    "1\n00:00:01,000 --> 00:00:02,000\nHello\n"
  );
  assert.equal(srt.format, "srt");
  assert.deepEqual(srt.cues, [
    { start_ms: 1000, end_ms: 2000, text: "Hello", speaker: null },
  ]);
});

test("the import toast names the restored word-level timings", () => {
  const result = parseSubtitleImport(EXPORT_DOC);
  const msg = describeSubtitleImport(result, "transcript.json");
  assert.match(msg, /Imported 2 subtitle cues from transcript\.json\./);
  assert.match(msg, /1 cue restored word-level timings\./);
});

test("a speaker the editor repairs survives the app's own JSON round-trip", () => {
  // The Subtitles inspector's speaker editor clamps typed labels through
  // `sanitizeSpeakerLabel` to the voice-span contract (64 code points, no
  // `<`/`>` or control characters). Every label it can produce must come back
  // intact through TinyCut's own JSON export -> import path (BASELINE: the
  // `.json` export round-trips completely — "speakers … come back"). Before
  // the clamp, the exporter wrote a 65+ char or angle-bracket label verbatim
  // and the importer's `safeSpeakerLabel` then nulled it — the speaker the
  // UI had just displayed silently vanished.
  const nasty = [
    "A".repeat(70),
    "Dr. <María> Fernández",
    "Ho\u0085st",
    "\u{1F469}".repeat(70),
    "  Bob  ",
    "\tAlice\n",
  ];
  for (const raw of nasty) {
    const repaired = sanitizeSpeakerLabel(raw);
    if (repaired === null) {
      throw new Error(
        `sanitizeSpeakerLabel returned null for ${JSON.stringify(raw.slice(0, 12))}…`
      );
    }
    const doc = JSON.stringify({
      version: 1,
      locale: "en-US",
      cues: [
        {
          index: 1,
          start_ms: 0,
          end_ms: 1000,
          start_timecode: "00:00:00.000",
          end_timecode: "00:00:01.000",
          speaker: repaired,
          text: "Hello.",
          words: [],
        },
      ],
    });
    const result = parseSubtitleImport(doc);
    assert.equal(result.ok, true);
    assert.equal(result.cues.length, 1);
    assert.equal(result.cues[0].speaker, repaired);
  }
});

// ---------------------------------------------------------------------------
// U+FEFF round-trip parity — mirrors the SRT/VTT/ASS importer contract: Rust
// `str::trim` (and therefore every export writer) keeps U+FEFF in cue text and
// speaker labels, so the importer must too (JS-native `.trim()` silently
// drops it — see subtitleImport.test.ts for the full rationale).
// ---------------------------------------------------------------------------

test("JSON import keeps U+FEFF in cue text and speaker labels", () => {
  const doc = JSON.stringify({
    version: 1,
    locale: "en-US",
    cues: [
      {
        index: 1,
        start_ms: 0,
        end_ms: 1000,
        start_timecode: "00:00:00.000",
        end_timecode: "00:00:01.000",
        speaker: "\u{FEFF}Host",
        text: "\u{FEFF}Hello there.",
        words: [],
      },
    ],
  });
  const result = parseSubtitleImport(doc);
  assert.equal(result.ok, true);
  assert.equal(result.cues.length, 1);
  assert.equal(result.cues[0].text, "\u{FEFF}Hello there.");
  assert.equal(result.cues[0].speaker, "\u{FEFF}Host");
});