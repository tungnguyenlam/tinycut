/**
 * Word-level beep window narrowing for the Spoken PII Auto-Beep pillar.
 *
 * An armed cue whose PII occupies only part of the line ("so anyway, my
 * number is 0912 345 678, give me a call") should beep/mute only the matched
 * words, not the whole sentence: `detectSpokenPiiSpans` locates every match
 * as a character span, and `narrowBeepWindowToPiiWords` maps those spans onto
 * the segment's ASR word timings. The risky parts are all pure:
 *
 *  - spans carry exact offsets and the same kind labels `detectSpokenPii`
 *    gives, honour the per-category disable options, and stay empty (never a
 *    wrong span) when nothing matches,
 *  - a spoken digit dictation span covers exactly the dictated tokens,
 *  - narrowing unions only the matched words' timings, clamps to the cue
 *    bounds, and returns null (whole-cue fallback) whenever the timing map
 *    cannot be trusted: no words, a token/word count mismatch, non-finite
 *    timings, or spans that touch no word.
 */
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
  detectSpokenPii,
  detectSpokenPiiSpans,
  narrowBeepWindowToPiiWords,
  type SpokenPiiSpan,
} from "../src/domainExt.ts";

const srcDir = fileURLToPath(new URL("../src/", import.meta.url));
const readSrc = (f: string): string => readFileSync(srcDir + f, "utf8");

const slice = (text: string, s: SpokenPiiSpan): string =>
  text.slice(s.charStart, s.charEnd);

test("a written phone number mid-sentence gets one exact Phone # span", () => {
  const text = "so anyway my number is 0912 345 678 give me a call";
  const spans = detectSpokenPiiSpans(text);
  const phone = spans.filter((s) => s.kind === "Phone #");
  assert.equal(phone.length, 1);
  assert.equal(slice(text, phone[0] as SpokenPiiSpan), "0912 345 678");
});

test("a Luhn-valid card number is spanned as Card #", () => {
  const text = "read the card 4111 1111 1111 1111 aloud";
  const spans = detectSpokenPiiSpans(text);
  const card = spans.filter((s) => s.kind === "Card #");
  assert.equal(card.length, 1);
  assert.equal(slice(text, card[0] as SpokenPiiSpan), "4111 1111 1111 1111");
});

test("a spoken digit dictation span covers exactly the dictated tokens", () => {
  const text =
    "call me zero nine one two triple four five six seven eight nine now";
  const spans = detectSpokenPiiSpans(text);
  assert.ok(spans.length >= 1);
  const matched = text.slice(
    spans[0]!.charStart,
    spans[0]!.charEnd
  );
  assert.equal(matched, "zero nine one two triple four five six seven eight nine");
});

test("two spoken dictations in one cue each get their own span", () => {
  // The censor-window pipeline beeps whatever spans come back: keeping only
  // the longest run (the label authority's job) would leak the shorter number
  // into the export unbeeped.
  const text =
    "call me zero nine one two triple four five six seven eight nine " +
    "or two two two three three three four four four five five five six six six";
  const spans = detectSpokenPiiSpans(text);
  const first = text.indexOf("zero nine one two");
  const second = text.indexOf("two two two three");
  assert.ok(spans.length >= 2);
  assert.ok(
    spans.some(
      (s) => s.charStart === first && slice(text, s).startsWith("zero nine one two")
    ),
    `first dictation span missing: ${JSON.stringify(spans)}`
  );
  assert.ok(
    spans.some(
      (s) =>
        s.charStart === second &&
        slice(text, s).startsWith("two two two three") &&
        slice(text, s).endsWith("six six six")
    ),
    `second dictation span missing: ${JSON.stringify(spans)}`
  );
});

test("a disabled category skips only its own spoken dictation run", () => {
  // First run is a phone shape (09…), second is a plain 15-digit ID run.
  // A non-digit word between the runs keeps them separate dictations.
  const text =
    "zero nine one two three four five six seven eight nine " +
    "or two two two three three three four four four five five five six six six";
  const phoneOnly = detectSpokenPiiSpans(text, { phone: false });
  assert.equal(phoneOnly.length, 1);
  assert.equal(slice(text, phoneOnly[0] as SpokenPiiSpan).slice(0, 3), "two");
  const idOnly = detectSpokenPiiSpans(text, { idNumber: false });
  assert.equal(idOnly.length, 1);
  assert.equal(slice(text, idOnly[0] as SpokenPiiSpan).slice(0, 4), "zero");
});

test("a written email address is spanned as Email", () => {
  const text = "reach me at tung at example dot com no wait tung@example.com ok";
  const spans = detectSpokenPiiSpans(text);
  const emails = spans.filter((s) => s.kind === "Email");
  assert.equal(emails.length, 1);
  assert.equal(slice(text, emails[0] as SpokenPiiSpan), "tung@example.com");
});

test("an API key token is spanned whole", () => {
  const text = "the key sk-abc123XYZ999 leaked in the demo";
  const spans = detectSpokenPiiSpans(text);
  const keys = spans.filter((s) => s.kind === "API Key");
  assert.equal(keys.length, 1);
  assert.equal(slice(text, keys[0] as SpokenPiiSpan), "sk-abc123XYZ999");
});

test("a plaintext credential assignment spans key through value", () => {
  const text = "oops password=hunter2 and keep going";
  const spans = detectSpokenPiiSpans(text);
  const secrets = spans.filter((s) => s.kind === "Sensitive");
  assert.equal(secrets.length, 1);
  assert.equal(slice(text, secrets[0] as SpokenPiiSpan), "password=hunter2");
});

test("a glued-colon credential pair spans the whole token", () => {
  const text = "oops password:hunter2 and keep going";
  const spans = detectSpokenPiiSpans(text);
  const secrets = spans.filter((s) => s.kind === "Sensitive");
  assert.equal(secrets.length, 1);
  assert.equal(slice(text, secrets[0] as SpokenPiiSpan), "password:hunter2");
});

test("a spaced credential pair spans the key token and the secret token", () => {
  const text = "set password: hunter2 done";
  const spans = detectSpokenPiiSpans(text);
  const secrets = spans.filter((s) => s.kind === "Sensitive");
  assert.equal(secrets.length, 1);
  assert.equal(slice(text, secrets[0] as SpokenPiiSpan), "password: hunter2");
});

test("clean text produces no spans and no false positives", () => {
  const text = "we shipped release two point zero with three bug fixes today";
  assert.deepEqual(detectSpokenPiiSpans(text), []);
  assert.equal(detectSpokenPii(text), null);
});

test("every labelled line still yields at least one span (spannable kinds)", () => {
  const texts = [
    "my number is 0912 345 678 call me",
    "ping me at tung@example.com please",
    "the card 4111 1111 1111 1111 failed",
    "the key sk-live-abc123456 was pasted",
    "oops password=hunter2 leaked",
    "call zero nine one two triple four five six seven eight nine now",
  ];
  for (const text of texts) {
    assert.notEqual(detectSpokenPii(text), null, `label missing for: ${text}`);
    assert.ok(
      detectSpokenPiiSpans(text).length > 0,
      `span missing for: ${text}`
    );
  }
});

test("disabled categories produce no spans for their own matches", () => {
  const text = "my number is 0912 345 678 call me";
  assert.deepEqual(detectSpokenPiiSpans(text, { phone: false }), []);
  assert.deepEqual(detectSpokenPiiSpans(text, { enabled: false }), []);
});

test("every span stays inside the text and carries a known shape", () => {
  const text =
    "email tung@example.com or dial 0912 345 678 with key sk-abc123XYZ999";
  const spans = detectSpokenPiiSpans(text);
  assert.ok(spans.length >= 3);
  for (const s of spans) {
    assert.ok(s.charStart >= 0);
    assert.ok(s.charEnd > s.charStart);
    assert.ok(s.charEnd <= text.length);
    assert.ok(s.kind.length > 0);
  }
});

// ---------------------------------------------------------------------------
// narrowBeepWindowToPiiWords
// ---------------------------------------------------------------------------

function seg(
  text: string,
  wordTimes?: Array<[number, number]>,
  bounds: [number, number] = [0, 60_000]
) {
  return {
    start_ms: bounds[0],
    end_ms: bounds[1],
    text,
    words: wordTimes
      ? text
          .split(/\s+/)
          .map((w, i) => ({
            word: w,
            start_ms: wordTimes[i]?.[0] ?? 0,
            end_ms: wordTimes[i]?.[1] ?? 0,
          }))
      : [],
  };
}

test("narrowing unions only the matched words' timings", () => {
  const text = "so call me zero nine one two three four five six seven eight now";
  // 12 tokens, timings 500 ms apart starting at 10 000.
  const times: Array<[number, number]> = text
    .split(/\s+/)
    .map((_, i) => [10_000 + i * 500, 10_000 + i * 500 + 400]);
  const s = seg(text, times);
  const spans = detectSpokenPiiSpans(text);
  assert.ok(spans.length >= 1);
  const window = narrowBeepWindowToPiiWords(s, spans);
  assert.ok(window !== null);
  // The dictation starts at token index 3 ("zero") and ends at index 12 ("eight").
  assert.equal(window.start_ms, 10_000 + 3 * 500);
  assert.equal(window.end_ms, 10_000 + 12 * 500 + 400);
});

test("a mid-sentence phone number narrows away the surrounding words", () => {
  const text = "anyway my number is 0912 345 678 please call tomorrow morning";
  const times: Array<[number, number]> = text
    .split(/\s+/)
    .map((_, i) => [2_000 + i * 300, 2_000 + i * 300 + 250]);
  const s = seg(text, times);
  const spans = detectSpokenPiiSpans(text);
  const window = narrowBeepWindowToPiiWords(s, spans);
  assert.ok(window !== null);
  assert.equal(window.start_ms, 2_000 + 4 * 300); // "0912"
  assert.equal(window.end_ms, 2_000 + 6 * 300 + 250); // "678"
});

test("multiple spans union into one window", () => {
  const text = "dial 0912 345 678 or 0887 654 321 thanks";
  const times: Array<[number, number]> = text
    .split(/\s+/)
    .map((_, i) => [i * 1_000, i * 1_000 + 800]);
  const s = seg(text, times);
  const spans = detectSpokenPiiSpans(text);
  assert.ok(spans.length >= 2);
  const window = narrowBeepWindowToPiiWords(s, spans);
  assert.ok(window !== null);
  assert.equal(window.start_ms, 1_000); // "0912"
  assert.equal(window.end_ms, 7_000 + 800); // "321"
});

test("two spoken dictations narrow to a window covering both numbers", () => {
  const text =
    "call zero nine one two three four five six seven eight nine " +
    "then two two two three three three four four four five five five six six six bye";
  const times: Array<[number, number]> = text
    .split(/\s+/)
    .map((_, i) => [i * 500, i * 500 + 400]);
  const s = seg(text, times);
  const spans = detectSpokenPiiSpans(text);
  assert.ok(spans.length >= 2, JSON.stringify(spans));
  const window = narrowBeepWindowToPiiWords(s, spans);
  assert.ok(window !== null);
  // Token 1 ("zero") through token 27 (the final "six"); "call" and "bye"
  // stay outside, so the shorter dictation is beeped too.
  assert.equal(window.start_ms, 500);
  assert.equal(window.end_ms, 27 * 500 + 400);
});

test("no word timings falls back to the whole cue (null)", () => {
  const s = seg("my number is 0912 345 678 call me");
  const spans = detectSpokenPiiSpans(s.text);
  assert.equal(narrowBeepWindowToPiiWords(s, spans), null);
});

test("a token/word count mismatch falls back to the whole cue (null)", () => {
  const text = "my number is 0912 345 678";
  // Fewer word timings than tokens: the mapping cannot be trusted.
  const s = seg(text, [[0, 100]]);
  const spans = detectSpokenPiiSpans(text);
  assert.equal(narrowBeepWindowToPiiWords(s, spans), null);
});

test("empty spans never narrow", () => {
  const s = seg("plain text here", [[0, 100], [200, 300], [400, 500]]);
  assert.equal(narrowBeepWindowToPiiWords(s, []), null);
});

test("non-finite or inverted word timings never narrow", () => {
  const text = "number 0912 345 678 end";
  const s = {
    start_ms: 0,
    end_ms: 10_000,
    text,
    words: text.split(/\s+/).map(() => ({
      word: "x",
      start_ms: Number.NaN,
      end_ms: Number.NaN,
    })),
  };
  const spans = detectSpokenPiiSpans(text);
  assert.equal(narrowBeepWindowToPiiWords(s, spans), null);
});

test("the narrowed window never escapes the cue bounds", () => {
  const text = "0912 345 678";
  // Timings that spill past the (artificially narrow) cue end.
  const s = {
    start_ms: 0,
    end_ms: 900,
    text,
    words: text.split(/\s+/).map((w, i) => ({
      word: w,
      start_ms: i * 1_000,
      end_ms: i * 1_000 + 500,
    })),
  };
  const spans = detectSpokenPiiSpans(text);
  const window = narrowBeepWindowToPiiWords(s, spans);
  assert.ok(window !== null);
  assert.ok(window.start_ms >= 0);
  assert.ok(window.end_ms <= 900);
});

test("state.ts builds censor windows through the narrowing helper", () => {
  const src = readSrc("state.ts");
  const body = src.slice(
    src.indexOf("function getAudioRedactionRanges"),
    src.indexOf("function tidyAutoCutSpans")
  );
  assert.ok(body.includes("detectSpokenPiiSpans"));
  assert.ok(body.includes("narrowBeepWindowToPiiWords"));
});