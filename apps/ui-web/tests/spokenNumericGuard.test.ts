import assert from "node:assert/strict";
import test from "node:test";
import {
  detectSpokenPii,
  detectSpokenPiiSpans,
} from "../src/domainExt.ts";

// A written numeric span embedded in a longer alphanumeric token (SKU / order
// number / part number) is not a number a person spoke, so neither the label
// authority nor the span narrowing may offer it for beeping — while numbers
// surrounded by whitespace or punctuation keep flagging exactly as before.

test("detectSpokenPii refuses numeric spans embedded in alphanumeric tokens", () => {
  // 13 digits glued to letters: a SKU, not a card or ID.
  assert.equal(detectSpokenPii("SKU9876543210123 please restock"), null);
  // NANP-shaped run glued after letters: an order reference, not a phone.
  assert.equal(detectSpokenPii("REF4155550132"), null);
  // Digits glued to a trailing letter: a part number, not a phone.
  assert.equal(detectSpokenPii("code 4155550132x"), null);
  // A `+` dial-in glued to a letter is embedded too (the `+` is part of the
  // match, so the letter right before it disqualifies the span).
  assert.equal(detectSpokenPii("id x+14155550132"), null);
  // Embedded Luhn-valid card digits are refused as well.
  assert.equal(detectSpokenPii("card 4111111111111111x"), null);
});

test("detectSpokenPii keeps flagging standalone and punctuation-adjacent numbers", () => {
  assert.equal(detectSpokenPii("call 415 555 0132 now"), "Phone #");
  assert.equal(detectSpokenPii("call (415) 555-0132."), "Phone #");
  assert.equal(detectSpokenPii("dial +1-415-555-0132"), "Phone #");
  assert.equal(detectSpokenPii("nhắn qua số 0901 234 567 nha"), "Phone #");
  // Punctuation around a span (including a hyphen prefix and underscores the
  // ASR emits between tokens) is not an alphanumeric neighbour.
  assert.equal(detectSpokenPii("order ORD-4155550132"), "Phone #");
  assert.equal(detectSpokenPii("order_4155550132"), "Phone #");
  // Card still flags when it stands alone.
  assert.equal(detectSpokenPii("my card 4111 1111 1111 1111"), "Card #");
});

test("detectSpokenPii skips embedded tokens but still flags a real number in the same cue", () => {
  assert.equal(
    detectSpokenPii("SKU9876543210123 and my number is 0912345678"),
    "Phone #"
  );
});

test("detectSpokenPiiSpans narrows to standalone numbers only", () => {
  // Embedded runs contribute no spans at all.
  assert.deepEqual(detectSpokenPiiSpans("SKU9876543210123 REF4155550132"), []);
  // A real number in the same cue still narrows to exactly its own characters.
  const text = "call 415 555 0132 at REF4155550132";
  const spans = detectSpokenPiiSpans(text);
  assert.equal(spans.length, 1);
  const span = spans[0];
  assert.ok(span !== undefined);
  assert.equal(span.kind, "Phone #");
  assert.equal(text.slice(span.charStart, span.charEnd), "415 555 0132");
});