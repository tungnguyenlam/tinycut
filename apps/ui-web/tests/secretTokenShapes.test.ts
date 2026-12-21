/**
 * Provider token shapes beyond the classic prefixes.
 *
 * The classic `sk-`/`ghp_`/`pk_live_`/`AIza`/`AKIA`/`xoxb-` set missed the
 * shapes creators paste most in 2020s screen recordings and transcripts:
 * Stripe *secret* keys (`sk_live_`/`rk_live_` — the publishable half was
 * covered while the secret half was not), GitHub fine-grained PATs and app
 * tokens (`github_pat_`, `ghu_`/`ghs_`/`ghr_`), Slack non-bot tokens
 * (`xoxp-` family, `xapp-`), and Hugging Face tokens (`hf_`).
 *
 * The shape set is mirrored in the Rust scrubber (`scrub_pii`), the screen
 * classifier (`has_secret_token`), and the TypeScript scrubber
 * (`scrubPiiLocal`), so a secret is flagged and scrubbed identically in every
 * path. `hf_` alone is too common in ordinary identifiers (`hf_model_path`),
 * so it only counts with a real token-length floor.
 */
import test from "node:test";
import assert from "node:assert/strict";
import {
  detectSpokenPii,
  detectSpokenPiiSpans,
  scrubPiiLocal,
} from "../src/domainExt.ts";

const STRIPE_SECRET = "sk_live_FIXTURE-not-a-real-key";
const STRIPE_RESTRICTED = "rk_live_Mrk9xQ2bB7";
const GITHUB_FINE_GRAINED = "github_pat_11ABCDEFG0someLongFineGrainedToken";
const GITHUB_SERVER = "ghs_16C7e42F292c6912E7610c2f294c009a47aeb1c9";
const SLACK_USER = "xoxp-user-token-here";
const SLACK_APP = "xapp-1-A0SBHSD";
const HF_TOKEN = "hf_qwRTyuiOPasdfGHjklZXcvbnnm1234567890";

test("detectSpokenPii labels every modern provider token as an API Key", () => {
  for (const secret of [
    STRIPE_SECRET,
    STRIPE_RESTRICTED,
    GITHUB_FINE_GRAINED,
    GITHUB_SERVER,
    SLACK_USER,
    SLACK_APP,
    HF_TOKEN,
  ]) {
    assert.equal(
      detectSpokenPii(`leaked ${secret} in the paste`),
      "API Key",
      `must flag: ${secret}`
    );
  }
});

test("detectSpokenPiiSpans spans exactly the modern provider tokens", () => {
  const text = `stripe ${STRIPE_SECRET} and ${SLACK_APP} then ${HF_TOKEN}`;
  const spans = detectSpokenPiiSpans(text);
  const matched = spans
    .filter((s) => s.kind === "API Key")
    .map((s) => text.slice(s.charStart, s.charEnd));
  assert.deepEqual(matched, [STRIPE_SECRET, SLACK_APP, HF_TOKEN]);
});

test("scrubPiiLocal redacts every modern provider token shape", () => {
  const scrubbed = scrubPiiLocal(
    `stripe ${STRIPE_SECRET} ${STRIPE_RESTRICTED} ${GITHUB_FINE_GRAINED} ${GITHUB_SERVER} ${SLACK_USER} ${SLACK_APP} ${HF_TOKEN}`
  );
  for (const secret of [
    STRIPE_SECRET,
    STRIPE_RESTRICTED,
    GITHUB_FINE_GRAINED,
    GITHUB_SERVER,
    SLACK_USER,
    SLACK_APP,
    HF_TOKEN,
  ]) {
    assert.ok(!scrubbed.includes(secret), `must scrub: ${secret}`);
  }
  assert.equal(scrubbed.match(/\[REDACTED_KEY\]/g)?.length, 7);
});

test("ordinary provider words are never flagged or scrubbed", () => {
  const safe = [
    "set hf_model_path before training",
    "the xoxo emoji ships with every message",
    "github pages and github actions run ci",
    "short hf_ tokens are just identifiers",
  ];
  for (const text of safe) {
    assert.equal(detectSpokenPii(text), null, `must not flag: ${text}`);
    assert.deepEqual(detectSpokenPiiSpans(text), [], `must not span: ${text}`);
    assert.equal(scrubPiiLocal(text), text, `must not scrub: ${text}`);
  }
});

test("the hf_ detector floor matches the scrubber and classifier at 20 characters", () => {
  // `hf_` is the one provider prefix the detector gates on a length floor, so the
  // floor itself is a parity surface: `scrub_pii`, `has_secret_token`, and
  // `scrubPiiLocal` all count an `hf_` token only at 20+ characters (17+ after the
  // prefix). The detector must agree exactly, or an identifier like
  // `hf_model_checkpoint` (19 total) is offered for beeping as an "API Key" while
  // every scrubber and the screen classifier treat it as an ordinary word.
  const hfBelowFloor = `hf_${"a".repeat(16)}`; // 19 total — one short of the floor
  const hfAtFloor = `hf_${"a".repeat(17)}`; //   20 total — exactly the floor
  assert.equal(hfBelowFloor.length, 19);
  assert.equal(hfAtFloor.length, 20);

  // Below the floor: flagged by nothing, scrubbed by nothing — and a realistic
  // 19-character identifier stays an identifier.
  for (const text of [`load ${hfBelowFloor} early`, "set hf_model_checkpoint first"]) {
    assert.equal(detectSpokenPii(text), null, `must not flag: ${text}`);
    assert.deepEqual(detectSpokenPiiSpans(text), [], `must not span: ${text}`);
    assert.equal(scrubPiiLocal(text), text, `must not scrub: ${text}`);
  }

  // At the floor: a real-length token, flagged and scrubbed identically.
  assert.equal(detectSpokenPii(`leaked ${hfAtFloor} here`), "API Key");
  assert.notEqual(
    scrubPiiLocal(`leaked ${hfAtFloor} here`),
    `leaked ${hfAtFloor} here`,
    "must scrub the at-floor token"
  );
});

test("the akia/aiza detector floor matches the scrubber and classifier at 16 characters", () => {
  // `aiza`/`akia` collide with ordinary words — the surname "Aizawa" above all —
  // so, like `hf_`, the detector, both scrubbers, and the screen classifier only
  // count them as keys at 16+ characters total (12+ past the prefix): a real AWS
  // access key id is 20 characters and a Google API key is 39. The floor is a
  // parity surface — if the detector or a scrubber drifts, an ordinary word like
  // "aizawa" is flagged/beeped or destroyed in one path while the others leave it
  // alone.
  const aizaBelowFloor = `aiza${"a".repeat(11)}`; // 15 total — one short
  const akiaAtFloor = `akia${"a".repeat(12)}`; //   16 total — exactly the floor
  assert.equal(aizaBelowFloor.length, 15);
  assert.equal(akiaAtFloor.length, 16);

  // Below the floor: an ordinary word stays an ordinary word — flagged by nothing,
  // spanned by nothing, scrubbed by nothing.
  for (const text of [
    `load ${aizaBelowFloor} early`,
    "aizawa",
    "director aizawa spoke",
    "the Akia brand",
  ]) {
    assert.equal(detectSpokenPii(text), null, `must not flag: ${text}`);
    assert.deepEqual(detectSpokenPiiSpans(text), [], `must not span: ${text}`);
    assert.equal(scrubPiiLocal(text), text, `must not scrub: ${text}`);
  }

  // At or past the floor: a real key shape is flagged and scrubbed identically.
  assert.equal(detectSpokenPii(`leaked ${akiaAtFloor} here`), "API Key");
  assert.notEqual(
    scrubPiiLocal(`leaked ${akiaAtFloor} here`),
    `leaked ${akiaAtFloor} here`,
    "must scrub the at-floor token"
  );
  assert.equal(detectSpokenPii("leaked AKIAIOSFODNN7EXAMPLE here"), "API Key");
  assert.notEqual(
    scrubPiiLocal("leaked AKIAIOSFODNN7EXAMPLE here"),
    "leaked AKIAIOSFODNN7EXAMPLE here",
    "must scrub a real AWS access key id"
  );
});

test("the sk- detector floor matches the scrubber and classifier at 12 characters", () => {
  // `sk-` is the classic provider prefix, and a bare `sk-` in the detector would
  // offer any short hyphenated token for beeping. `has_secret_token`, `scrub_pii`,
  // and `scrubPiiLocal` all count an `sk-` token only at 12+ total characters (9+
  // after the prefix), so the floor is a parity surface — if the detector drifts,
  // a short `sk-` code is offered for beeping while every scrubber and the screen
  // classifier treat it as an ordinary word. A real OpenAI/Anthropic key is `sk-`
  // plus far more, so the floor never hides a real secret.
  const skBelowFloor = `sk-${"a".repeat(8)}`; // 11 total — one short of the floor
  const skAtFloor = `sk-${"a".repeat(9)}`; //   12 total — exactly the floor
  assert.equal(skBelowFloor.length, 11);
  assert.equal(skAtFloor.length, 12);

  // Below the floor: flagged by nothing, spanned by nothing, scrubbed by nothing —
  // short `sk-` codes and hyphenated words stay ordinary.
  for (const text of [
    `load ${skBelowFloor} early`,
    "the SK-123 batch shipped",
    "Sk-Array released a patch",
  ]) {
    assert.equal(detectSpokenPii(text), null, `must not flag: ${text}`);
    assert.deepEqual(detectSpokenPiiSpans(text), [], `must not span: ${text}`);
    assert.equal(scrubPiiLocal(text), text, `must not scrub: ${text}`);
  }

  // At the floor: a real key shape is flagged and scrubbed identically.
  assert.equal(detectSpokenPii(`leaked ${skAtFloor} here`), "API Key");
  assert.notEqual(
    scrubPiiLocal(`leaked ${skAtFloor} here`),
    `leaked ${skAtFloor} here`,
    "must scrub the at-floor token"
  );
  // A realistic project key (the `sk-proj-` shape) stays flagged well past the floor.
  assert.equal(detectSpokenPii("leaked sk-proj-abcdefghijklmnop here"), "API Key");
});

test("bearer credentials: the detector mirrors the on-screen classifier's occurrence scan", () => {
  // `has_secret_token` (crates/vision-shield/src/image_ops.rs) judges every
  // `bearer ` occurrence on its own: a non-alphanumeric boundary (or the start
  // of the line) before it, and at least 8 characters left on the line after
  // it. A bearer token the shield blurs on screen must also be labelled when
  // spoken or pasted, or the auto-beep path lets it ride through unflagged.
  assert.equal(detectSpokenPii("paste Bearer abcdefgh12345 into the log"), "API Key");
  assert.equal(detectSpokenPii("bearer abcdefgh12345"), "API Key"); // line start counts
  assert.equal(detectSpokenPii("BeArEr zX9#kQ2vT4pL"), "API Key"); // case-insensitive
  assert.equal(detectSpokenPii("auth: none - Bearer zX9#kQ2vT4pL"), "API Key");

  // The classifier's own negative cases: a mid-word `xbearer` fails the
  // boundary check, and a too-short rest of line fails the 8-character floor.
  assert.equal(detectSpokenPii("xbearer token"), null);
  assert.equal(detectSpokenPii("bearer short"), null);

  // A failed occurrence must not mask a real credential later on the same
  // line — every occurrence is judged on its own.
  assert.equal(detectSpokenPii("xbearer short1 bearer abcdefgh12345"), "API Key");
  assert.equal(detectSpokenPii("bearer short. Bearer abcdefgh12345"), "API Key");

  // The apiKey toggle governs bearer detection like every other secret shape.
  assert.equal(
    detectSpokenPii("paste Bearer abcdefgh12345 into the log", { apiKey: false }),
    null
  );
});

test("bearer credentials: spans cover the credential word plus its value, every passing occurrence", () => {
  // Word-level narrowing beeps the union of the words a span touches, so a
  // bearer span must cover the value token — and every passing occurrence —
  // or the beep window could narrow away from the real credential.
  const text = "log: bearer short. Bearer abcdefgh12345";
  const covered = detectSpokenPiiSpans(text)
    .filter((s) => s.kind === "API Key")
    .map((s) => text.slice(s.charStart, s.charEnd));
  // The real credential: the span runs from the credential word through the
  // value token that follows it.
  assert.ok(covered.includes("Bearer abcdefgh12345"), covered.join(" | "));
  // The earlier occurrence passes the rest-of-line floor too and is spanned
  // as well — over-beep is the safe direction, narrowing away is the leak.
  assert.ok(covered.some((c) => c.startsWith("bearer short")), covered.join(" | "));

  // A mid-word `xbearer` occurrence is never spanned; the real one after it is.
  const glued = "xbearer short1 bearer abcdefgh12345";
  const gluedCovered = detectSpokenPiiSpans(glued)
    .filter((s) => s.kind === "API Key")
    .map((s) => glued.slice(s.charStart, s.charEnd));
  assert.deepEqual(gluedCovered, ["bearer abcdefgh12345"]);
});

const GLUED_JWT =
  "eyJhbGciOiJIUzI1NiJ9.eyJhIjoxfQ.SflKxwRJSMeKKF2QT4fwpM";

test("scrubPiiLocal scrubs glued-colon secret values under any key", () => {
  // Mirrors the Rust `scrub_pii` fallback: the glued single-token form
  // (`session:eyJ…` — the shape a log line or config paste carries) must scrub
  // identically to the spaced form under a NON-credential key, never leak.
  assert.equal(
    scrubPiiLocal(`login session: ${GLUED_JWT} expired`),
    "login session: [REDACTED_TOKEN] expired"
  );
  assert.equal(
    scrubPiiLocal(`login session:${GLUED_JWT} expired`),
    "login session=[REDACTED_TOKEN] expired"
  );
  assert.equal(scrubPiiLocal("note:sk-proj-abcdefghijklmnop"), "note=[REDACTED_KEY]");
  assert.equal(scrubPiiLocal("profile:john.doe@example.com"), "profile=[REDACTED_EMAIL]");
  assert.equal(scrubPiiLocal("ref:123456789012"), "ref=[REDACTED_NUMBER]");

  // Ordinary colon prose, clock times, short numerics, and URLs stay untouched.
  assert.equal(
    scrubPiiLocal("note:the meeting starts at noon"),
    "note:the meeting starts at noon"
  );
  assert.equal(scrubPiiLocal("meeting 10:30:45 sharp"), "meeting 10:30:45 sharp");
  assert.equal(scrubPiiLocal("ratio:5.5"), "ratio:5.5");
  assert.equal(scrubPiiLocal("db:host:5432"), "db:host:5432");
  assert.equal(
    scrubPiiLocal("link:https://site.io/docs"),
    "link:https://site.io/docs"
  );
});

test("scrubPiiLocal scrubs leading-`=` secret tokens like the Rust scrubber", () => {
  // Rust's `scrub_token` splits on the first `=` with `split_once('=')`, which
  // matches even at index 0 and scrubs a secret-shaped right-hand side under
  // *any* (including empty) label. `=` is not a trimmed delimiter, so a paste
  // like `=sk-…` reaches the token loop intact — and the on-screen classifier
  // (`has_secret_token` splits on `=`) and the beep detector (`\b` matches
  // between `=` and the token) already flag it, so the scrubber must too.
  assert.equal(
    scrubPiiLocal("=sk_live_FIXTURE-not-a-real-key"),
    "=[REDACTED_KEY]"
  );
  assert.equal(scrubPiiLocal(`=${GLUED_JWT}`), "=[REDACTED_TOKEN]");
  assert.equal(scrubPiiLocal("=john.doe@example.com"), "=[REDACTED_EMAIL]");
  assert.equal(scrubPiiLocal("=12345678901"), "=[REDACTED_NUMBER]");
  // Two-token form: the value token begins with `=`.
  assert.equal(
    scrubPiiLocal("key =sk_live_FIXTURE-not-a-real-key"),
    "key =[REDACTED_KEY]"
  );
  // Benign leading-`=` tokens (no secret shape on the right) stay untouched,
  // matching the Rust scrubber's fall-through.
  assert.equal(scrubPiiLocal("= the answer"), "= the answer");
  assert.equal(scrubPiiLocal("=hunter2"), "=hunter2");
});