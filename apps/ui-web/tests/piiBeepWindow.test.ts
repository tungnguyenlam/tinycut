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
 *    cannot be trusted: no words, a token/word count mismatch, a touched
 *    token whose text no longer matches its word, non-finite timings, or
 *    spans that touch no word.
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

test("a written and a spoken email in one cue are both spanned as Email", () => {
  const text = "reach me at tung at example dot com no wait tung@example.com ok";
  const spans = detectSpokenPiiSpans(text);
  const emails = spans.filter((s) => s.kind === "Email");
  // Both the spoken run (which the label authority has always flagged) and
  // the written token get spans: narrowing beeps both, never just one.
  assert.equal(emails.length, 2);
  const slices = emails.map((s) => slice(text, s)).sort();
  assert.deepEqual(slices, ["tung at example dot com", "tung@example.com"]);
});

test("a spoken word-by-word email is spanned without any written form", () => {
  const text = "please reach me john dot doe at tinycut dot dev thanks";
  const spans = detectSpokenPiiSpans(text);
  const emails = spans.filter((s) => s.kind === "Email");
  assert.equal(emails.length, 1);
  assert.equal(
    slice(text, emails[0] as SpokenPiiSpan),
    "john dot doe at tinycut dot dev"
  );
  assert.equal(detectSpokenPii(text), "Email");
});

test("an underscore-joined spoken email is spanned at its source offsets", () => {
  // Some ASR engines emit the whole run joined by underscores; the label
  // authority splits `_at_` / `_dot_` runs with an offset-preserving
  // normalizer, and the span must land on the same characters.
  const text = "ping a_at_tinycut_dot_com now please";
  const spans = detectSpokenPiiSpans(text);
  const emails = spans.filter((s) => s.kind === "Email");
  assert.equal(emails.length, 1);
  const s = emails[0] as SpokenPiiSpan;
  assert.ok(slice(text, s).startsWith("a_at_tinycut_dot_com"));
});

test("a spoken email sharing a cue with a number keeps both spans", () => {
  // The leak this guards: the number alone is spannable, so a span map that
  // missed the spoken email would narrow the beep window to the number and
  // export the read-aloud address with audio intact.
  const text = "reach me john at tinycut dot dev or dial 0912 345 678";
  assert.equal(detectSpokenPii(text), "Email");
  const spans = detectSpokenPiiSpans(text);
  const emails = spans.filter((s) => s.kind === "Email");
  const phones = spans.filter((s) => s.kind === "Phone #");
  assert.equal(emails.length, 1, JSON.stringify(spans));
  assert.equal(phones.length, 1, JSON.stringify(spans));
  assert.equal(slice(text, emails[0] as SpokenPiiSpan), "john at tinycut dot dev");
  assert.equal(slice(text, phones[0] as SpokenPiiSpan), "0912 345 678");

  // End to end through the narrowing helper: the window must cover the
  // spoken email's first word through the number's last word.
  const tokens = text.split(/\s+/);
  const times: Array<[number, number]> = tokens.map((_, i) => [i * 400, i * 400 + 350]);
  const s = seg(text, times);
  const window = narrowBeepWindowToPiiWords(s, spans);
  assert.ok(window !== null);
  assert.equal(window.start_ms, tokens.indexOf("john") * 400);
  assert.equal(window.end_ms, (tokens.length - 1) * 400 + 350);
});

test("a spoken email narrows to its own words instead of the whole cue", () => {
  const text = "okay so contact john at tinycut dot dev okay great";
  const tokens = text.split(/\s+/);
  const times: Array<[number, number]> = tokens.map((_, i) => [i * 500, i * 500 + 400]);
  const s = seg(text, times);
  const spans = detectSpokenPiiSpans(text);
  assert.ok(spans.length >= 1);
  const window = narrowBeepWindowToPiiWords(s, spans);
  assert.ok(window !== null);
  assert.equal(window.start_ms, 3 * 500); // "john"
  assert.equal(window.end_ms, 7 * 500 + 400); // "com"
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

test("a pasted JWT does not hide a trailing credential leak", () => {
  // `detectSecretLeak` labels on the first shape it finds, but the span map
  // feeds the beep-window union: every secret shape in the cue needs a span,
  // or the later one exports unbeeped next to the spanned JWT.
  const jwt =
    "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0"
      .concat(".SflKxwRJSMeKKF2QT4fwpMkJ5tGqQr8vL9nM3xEyZBu0A");
  const text = `token ${jwt} and also password=hunter2 oops`;
  const spans = detectSpokenPiiSpans(text);
  const keys = spans.filter((s) => s.kind === "API Key");
  const secrets = spans.filter((s) => s.kind === "Sensitive");
  assert.equal(keys.length, 1, JSON.stringify(spans));
  assert.equal(secrets.length, 1, JSON.stringify(spans));
  assert.equal(slice(text, keys[0] as SpokenPiiSpan), jwt);
  assert.equal(slice(text, secrets[0] as SpokenPiiSpan), "password=hunter2");
});

test("a PEM block does not hide a later connection-string leak", () => {
  const text =
    "-----BEGIN PRIVATE KEY----- MIIBVADANBgkqhkiG9w0BAQEFAAOCAQ8 " +
    "-----END PRIVATE KEY----- then postgres://admin:hunter2@db.internal/app";
  const spans = detectSpokenPiiSpans(text);
  const secrets = spans.filter((s) => s.kind === "Sensitive");
  assert.ok(
    secrets.length >= 2,
    `PEM and connection string both need spans: ${JSON.stringify(spans)}`
  );
  assert.ok(
    secrets.some((s) => slice(text, s).includes("postgres://admin:hunter2@"))
  );
});

test("a private key block after a certificate block still gets a span", () => {
  // The label authority (`hasPrivateArmorBlock`) sweeps EVERY `-----BEGIN`
  // marker, so the span map must too: a private key trailing a certificate
  // or public-key block used to yield no span at all, and a cue carrying any
  // other spannable PII would narrow its beep window away from the key.
  const text =
    "-----BEGIN CERTIFICATE----- MIIB-----END CERTIFICATE----- " +
    "-----BEGIN PRIVATE KEY----- MIIBVADANBgkqhkiG9w0BAQEFAAOCAQ8 " +
    "-----END PRIVATE KEY-----";
  assert.equal(detectSpokenPii(text), "Sensitive");
  const spans = detectSpokenPiiSpans(text);
  const secrets = spans.filter((s) => s.kind === "Sensitive");
  assert.equal(secrets.length, 1, JSON.stringify(spans));
  assert.equal(
    slice(text, secrets[0] as SpokenPiiSpan),
    "-----BEGIN PRIVATE KEY-----"
  );
});

test("every private key block in one cue gets its own span", () => {
  const text =
    "-----BEGIN PRIVATE KEY----- AAAA -----END PRIVATE KEY----- and " +
    "-----BEGIN PRIVATE KEY----- BBBB -----END PRIVATE KEY----- done";
  const secrets = detectSpokenPiiSpans(text).filter(
    (s) => s.kind === "Sensitive"
  );
  assert.equal(secrets.length, 2, JSON.stringify(secrets));
  assert.ok(secrets.every((s) => slice(text, s).includes("BEGIN PRIVATE")));
});

test("narrowing beeps a private key that trails a certificate block", () => {
  // End-to-end guard for the leak: with a phone number in the same cue, the
  // narrowed window must start at the private key's first token, not skip
  // ahead to the phone.
  const text =
    "my cert -----BEGIN CERTIFICATE----- done then " +
    "-----BEGIN PRIVATE KEY----- MIIBOA and my number is 0912 345 678 thanks";
  const times: Array<[number, number]> = text
    .split(/\s+/)
    .map((_, i) => [10_000 + i * 500, 10_000 + i * 500 + 400]);
  const s = seg(text, times);
  const spans = detectSpokenPiiSpans(text);
  assert.ok(spans.some((sp) => sp.kind === "Sensitive"));
  const window = narrowBeepWindowToPiiWords(s, spans);
  assert.ok(window !== null);
  // Token 6 is the private key's `-----BEGIN`; token 16 is the phone's `678`.
  assert.equal(window.start_ms, 10_000 + 6 * 500);
  assert.equal(window.end_ms, 10_000 + 16 * 500 + 400);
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

test("an untrusted PII word mid-span voids narrowing instead of narrowing around it", () => {
  const text = "my number is 0912 345 678 thanks";
  // The written number spans tokens 3-5 ("0912 345 678"). Token 3's timing
  // is non-finite (a restored/edited workspace JSON, or a degenerate ASR
  // word): skipping just that word would beep "345 678" while exporting
  // "0912" un-beeped, so the untrusted word must void the whole map and
  // fall back to the whole cue.
  const times: Array<[number, number]> = text
    .split(/\s+/)
    .map((_, i) => [i * 400, i * 400 + 300]);
  times[3] = [Number.NaN, Number.NaN];
  const s = seg(text, times);
  const spans = detectSpokenPiiSpans(text);
  assert.ok(spans.length >= 1);
  assert.equal(narrowBeepWindowToPiiWords(s, spans), null);
});

test("a zero-length PII word timing voids narrowing (spoken dictation)", () => {
  const text = "call me zero nine one two three four five six seven now";
  // Same leak in the spoken-dictation shape: "zero" (the first PII word) has
  // end_ms == start_ms, so a window built around the remaining dictation
  // words would start after "zero"'s actual audio and never beep it.
  const times: Array<[number, number]> = text
    .split(/\s+/)
    .map((_, i) => [1_000 + i * 500, 1_000 + i * 500 + 400]);
  times[2] = [2_000, 2_000]; // "zero": end_ms == start_ms
  const s = seg(text, times);
  const spans = detectSpokenPiiSpans(text);
  assert.ok(spans.length >= 1);
  assert.equal(narrowBeepWindowToPiiWords(s, spans), null);
});

test("untrusted timings on non-PII words still narrow safely", () => {
  const text = "my number is 0912 345 678 thanks";
  // Token 1 ("number") sits OUTSIDE every span, so its untrusted timing
  // cannot leak PII audio: narrowing to the number's own words is still
  // exact and must be kept.
  const times: Array<[number, number]> = text
    .split(/\s+/)
    .map((_, i) => [i * 400, i * 400 + 300]);
  times[1] = [400, 400];
  const s = seg(text, times);
  const spans = detectSpokenPiiSpans(text);
  const window = narrowBeepWindowToPiiWords(s, spans);
  assert.ok(window !== null);
  assert.equal(window.start_ms, 3 * 400); // "0912"
  assert.equal(window.end_ms, 5 * 400 + 300); // "678"
});

test("an edit that restores the token count but shifts the pairing voids narrowing", () => {
  // The leak this guards: "uh call 0912 345 678 now" cleaned of its filler
  // ("call 0912 345 678 now", 5 tokens) and then a find & replace turning
  // "now" into "right now" restores 6 tokens — equal to the 6 stale ASR word
  // timings — while shifting every token after the deletion one slot left.
  // The phone span would pair with "call"/"0912"/"345"'s timings and beep
  // the wrong speech, exporting "678" un-beeped. The count gate alone
  // cannot see this: the touched-token content check must reject the
  // shifted map so the whole cue is beeped instead.
  const text = "call 0912 345 678 right now";
  const s = {
    start_ms: 0,
    end_ms: 10_000,
    text,
    words: [
      { word: "uh", start_ms: 0, end_ms: 300 },
      { word: "call", start_ms: 300, end_ms: 600 },
      { word: "0912", start_ms: 600, end_ms: 900 },
      { word: "345", start_ms: 900, end_ms: 1200 },
      { word: "678", start_ms: 1200, end_ms: 1500 },
      { word: "now", start_ms: 1500, end_ms: 1800 },
    ],
  };
  const spans = detectSpokenPiiSpans(text);
  assert.ok(
    spans.some((sp) => sp.kind === "Phone #"),
    `phone span missing: ${JSON.stringify(spans)}`
  );
  assert.equal(narrowBeepWindowToPiiWords(s, spans), null);
});

test("a capitalized PII word still narrows (case-insensitive content gate)", () => {
  // The "Capitalize" cleanup rewrites text in place and keeps the ASR word
  // record, so a capitalized email token must still pair with its own word
  // timing: the content gate compares case-insensitively.
  const text = "Reach Tung@Example.com now";
  const s = {
    start_ms: 0,
    end_ms: 10_000,
    text,
    words: ["reach", "tung@example.com", "now"].map((w, i) => ({
      word: w,
      start_ms: i * 500,
      end_ms: i * 500 + 400,
    })),
  };
  const spans = detectSpokenPiiSpans(text);
  assert.ok(
    spans.some((sp) => sp.kind === "Email"),
    `email span missing: ${JSON.stringify(spans)}`
  );
  const window = narrowBeepWindowToPiiWords(s, spans);
  assert.ok(window !== null);
  assert.equal(window.start_ms, 500); // "Tung@Example.com"
  assert.equal(window.end_ms, 1 * 500 + 400);
});

test("replacing a non-PII word in place keeps the PII pairing trusted", () => {
  // A find & replace that swaps one word for another keeps one token per
  // word, so the phone tokens still sit on their own ASR words and
  // narrowing stays exact — the content gate must not over-reject here.
  const text = "ring 0912 345 678 now";
  const s = {
    start_ms: 0,
    end_ms: 10_000,
    text,
    words: ["call", "0912", "345", "678", "now"].map((w, i) => ({
      word: w,
      start_ms: i * 500,
      end_ms: i * 500 + 400,
    })),
  };
  const spans = detectSpokenPiiSpans(text);
  const window = narrowBeepWindowToPiiWords(s, spans);
  assert.ok(window !== null);
  assert.equal(window.start_ms, 1 * 500); // "0912"
  assert.equal(window.end_ms, 3 * 500 + 400); // "678"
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

test("state.ts builds censor windows through the pure redaction-range builder", () => {
  const src = readSrc("state.ts");
  const body = src.slice(
    src.indexOf("function getAudioRedactionRanges"),
    src.indexOf("function tidyAutoCutSpans")
  );
  // The builder is the single seam: it applies the machine-span narrowing
  // AND the manual-override whole-cue fallback (see
  // audioRedactRanges.test.ts), so state.ts must route through it and hand
  // it the live spoken-PII overrides.
  assert.ok(body.includes("buildAudioRedactionRanges"));
  assert.ok(body.includes("spokenPiiOverrides()"));
  assert.ok(!body.includes("narrowBeepWindowToPiiWords"));
});