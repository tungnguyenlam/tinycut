//! Canonical golden wire bodies for the `/v1` contract — the single source of truth that both the
//! open client and `tinycut-cloud` test against.
//!
//! Every constant here is the exact byte string a compatible backend exchanges for one response
//! shape, transcribed from a passing assertion in `tinycut-cloud/control-plane/tests/`. They live
//! in the published contract crate — not in either repo's private test module — so there is exactly
//! one copy:
//!
//! * the client's own tests decode and re-encode these bodies (see the test module below), proving
//!   each golden body is precisely what the matching DTO produces and consumes;
//! * `tinycut-cloud`'s wire-parity suite asserts the live server output equals these same
//!   constants, so a server that starts rendering a different shape fails its own suite;
//! * a self-hosted backend implementer can point their conformance tests at the published bytes
//!   instead of guessing the shape from the DTO definitions alone.
//!
//! Before this module existed, those bytes were re-typed once per repo, and the only thing keeping
//! the copies identical was a human transcribing carefully plus a byte-for-byte assertion that only
//! existed where someone remembered to write one. Publishing them here turns "both sides must agree
//! on these bytes" from a convention into a compile-time-and-test-time guarantee: change a shape in
//! [`crate::protocol`], and the re-encode test below fails here *and* the cloud's parity assertion
//! fails against the stale constant, instead of two silently-diverging literals agreeing with
//! each other while drifting from the contract.
//!
//! # Scope
//!
//! Only **static** bodies live here — responses whose bytes do not vary between two well-formed
//! answers, so a backend can be checked against them byte-for-byte. Payloads that legitimately
//! differ per response because they carry a fresh identifier or URL — the Cloud Boost create
//! response (`job_id`, `upload_url`, `stream_path`), the job-status snapshot, the job-result
//! envelope, the vision hard-negative upload slot (`upload_id`, `upload_url`), and the SSE
//! progress frame — are instead pinned by *typed* round-trip tests in [`crate::protocol`], which
//! assert the key set and the decode-into-the-published-DTO rather than one frozen example.
//! Freezing one of those as a literal would only ever test against a `job_id` or `upload_id` no
//! real server would emit.

/// `GET /v1/version` — the body every compatible backend answers the version probe with.
///
/// Decodes into [`crate::ServerVersionInfo`]; the same value rides in the
/// `x-tinycut-protocol-version` response header.
pub const VERSION_PROBE: &str = r#"{"protocol_version":"v1"}"#;

/// `POST /v1/telemetry/text-diffs` and `POST /v1/telemetry/label-corrections` — the `202 Accepted`
/// body both correction endpoints answer with.
///
/// Decodes into [`crate::TelemetryIngestReceipt`]. `accepted` reports how many rows the server
/// stored, which may be fewer than the batch carried; a backend that stored nothing but still
/// answers success sends `{"accepted":0}`.
pub const TELEMETRY_INGEST_RECEIPT: &str = r#"{"accepted":2}"#;

/// `DELETE /v1/telemetry/me` — the `200 OK` receipt for an erasure that removed something.
///
/// Decodes into [`crate::TelemetryErasureResponse`]. `objects_purged` counts ephemeral media
/// deleted with the rows; it is present here because the published DTO always serializes it.
pub const TELEMETRY_ERASURE_RECEIPT: &str =
    r#"{"erased":true,"records_deleted":2,"objects_purged":0}"#;

/// `DELETE /v1/telemetry/me` — the `200 OK` receipt for an idempotent repeat that removed nothing.
///
/// A second erasure for the same identity succeeds with this shape rather than `404`, so a client
/// retrying an erasure it never saw confirmed cannot wedge. Decodes into
/// [`crate::TelemetryErasureResponse`].
pub const TELEMETRY_ERASURE_RECEIPT_NOTHING: &str =
    r#"{"erased":false,"records_deleted":0,"objects_purged":0}"#;

/// The full [`crate::CloudBoostJobParameters`] envelope: every parameter a caller can set.
///
/// This is the envelope a control plane hands the GPU worker that holds a lease on the job, and it
/// is published as bytes because the two halves of the seam are a long way apart: a field renamed
/// between `POST /v1/jobs/cloud-boost` and the worker claim would otherwise show up only as a
/// transcript in the wrong language, with no test anywhere able to see it. Decodes into
/// [`crate::CloudBoostJobParameters`].
pub const CLOUD_BOOST_JOB_PARAMETERS: &str = r#"{"locale":"vi-VN","glossary_terms":["TinyCut"],"shield_config":{"detect_plates":true,"detect_faces":true,"detect_screen_pii":false,"detect_qr":true,"blur_style":"pixelate","spatial_padding_ratio":0.15,"temporal_padding_frames":5}}"#;

/// [`crate::CloudBoostJobParameters`] for a job that configured nothing beyond the locale.
///
/// The two optional keys are absent rather than present-and-empty, which is the shape a job created
/// by an older client has and the shape a `transcribe` job with no glossary and no shield renders.
/// A backend must read both spellings of "no glossary" alike; only `locale` is always present.
pub const CLOUD_BOOST_JOB_PARAMETERS_MINIMAL: &str = r#"{"locale":"en-US"}"#;

/// `POST /v1/jobs/cloud-boost` — the exact request body a `transcribe` job sends.
///
/// This is the one Cloud Boost body that carries **no** freshly-minted identifier or presigned URL,
/// so — unlike the create *response*, the job-status snapshot, the job-result envelope, and the SSE
/// progress frame, which all mint a `job_id` per request and are therefore pinned by typed
/// round-trip tests rather than a frozen body — it is wholly the client's to send and can be published
/// as bytes a backend is checked against byte-for-byte. `tinycut-sync-client` renders exactly these
/// bytes for a transcribe job, and `tinycut-cloud`'s wire-parity suite POSTs this string verbatim and
/// asserts the job comes back with these parameters, so a field renamed, added, or dropped between
/// the open client and the control plane fails a suite instead of silently changing what the server
/// is asked to do. Decodes into [`crate::CreateCloudBoostJobRequest`]; the two `#[serde(default)]`
/// keys (`glossary_terms`, `shield_config`) are written explicitly here so the published body is the
/// canonical encoding, and a backend that omits either still reads it.
pub const CLOUD_BOOST_CREATE_REQUEST: &str =
    r#"{"task":"transcribe","locale":"vi-VN","media_duration_ms":600000,"proxy_content_type":"audio/ogg","proxy_size_bytes":3600000,"glossary_terms":["TinyCut"],"shield_config":null}"#;

/// A `validation_failed` refusal that carries no structured `details`.
///
/// The failure envelope omits `details` entirely when the server has none to offer (never an
/// explicit `null`), which is what this body pins. Decodes into [`crate::ApiErrorEnvelope`]; the
/// code is [`crate::ERROR_CODE_VALIDATION_FAILED`], which is **not** retryable.
pub const ERROR_VALIDATION_NO_DETAILS: &str =
    r#"{"error":{"code":"validation_failed","message":"locale must be non-empty"}}"#;

/// A `validation_failed` refusal for an over-limit telemetry batch — the cross-repo drift guard.
///
/// The most load-bearing error body in the contract: a batch over `MAX_CORRECTIONS_PER_BATCH` is
/// refused whole with `details.reason = "batch_too_large"` and the offending `count` beside the
/// `limit`, and both repos assert this exact body byte-for-byte. Decodes into
/// [`crate::ApiErrorEnvelope`]; the code is [`crate::ERROR_CODE_VALIDATION_FAILED`].
pub const ERROR_BATCH_TOO_LARGE: &str = r#"{"error":{"code":"validation_failed","message":"batch holds 501 corrections, limit is 500","details":{"count":501,"limit":500,"reason":"batch_too_large"}}}"#;

/// A `service_unavailable` refusal — the one retryable code in the contract.
///
/// An [`crate::ApiErrorEnvelope`] whose code is [`crate::ERROR_CODE_SERVICE_UNAVAILABLE`], the only
/// code [`crate::ApiErrorBody::is_retryable`] reports as `true`: the server recorded nothing, so
/// repeating the byte-identical request may succeed. Carries no `details`.
pub const ERROR_SERVICE_UNAVAILABLE: &str = r#"{"error":{"code":"service_unavailable","message":"cloud boost is at capacity; try again shortly"}}"#;

/// A `payload_too_large` refusal naming the published request-body ceiling.
///
/// The body a compatible backend answers a request over [`crate::MAX_REQUEST_BODY_BYTES`] with,
/// `details.limit_bytes` carrying the bound itself. Unlike [`ERROR_BATCH_TOO_LARGE`], whose refusal
/// tells a client to send fewer *rows*, this one says the *bytes* it already serialized cannot be
/// sent at all — and it is **not** retryable, so a client that guesses the ceiling wrong wedges its
/// offline queue on a payload it believes is legal instead of degrading gracefully.
///
/// The `33554432` below is [`crate::MAX_REQUEST_BODY_BYTES`] written out, because a `const` cannot
/// interpolate. `the_published_body_ceiling_matches_its_golden_body` fails the moment the two
/// disagree, which is the whole point: before this module published the ceiling, both repos
/// transcribed a `26214400` (25 MiB) figure the official control plane never emitted, so the two
/// suites agreed with each other while matching no server.
pub const ERROR_REQUEST_BODY_TOO_LARGE: &str = r#"{"error":{"code":"payload_too_large","message":"request body exceeds the 33554432 byte limit","details":{"limit_bytes":33554432}}}"#;

/// A `validation_failed` refusal naming the one correction row and field that broke a batch.
///
/// The refusal behind [`crate::MAX_TELEMETRY_TEXT_CHARS`], and the shape a queue drain reads to
/// work out **which** row to hold back: `details.index` is the offset into `corrections`, and
/// `details.field` names the offending text field, so a client told its batch was refused can
/// quarantine exactly that row and let the rest of the group drain instead of resubmitting the same
/// poisoned batch forever. `details.limit` carries the bound itself.
///
/// The `4000` below is [`crate::MAX_TELEMETRY_TEXT_CHARS`] written out, because a `const` cannot
/// interpolate; `the_published_text_bound_matches_its_golden_body` fails the moment the two drift.
/// The `field` / `index` / `limit` key names are published for the same reason
/// [`TELEMETRY_DETAIL_BATCH_TOO_LARGE`] is: a client that has to string-match a server's `details`
/// keys to recover from a refusal is guessing at the contract either way.
pub const ERROR_FIELD_TOO_LONG: &str = r#"{"error":{"code":"validation_failed","message":"user_final exceeds 4000 characters","details":{"field":"user_final","index":0,"limit":4000}}}"#;

/// A `validation_failed` refusal for a telemetry batch whose **metadata** overran its bound.
///
/// [`ERROR_FIELD_TOO_LONG`] bounds what a correction says; this bounds what the batch says about
/// itself. [`crate::MAX_TELEMETRY_METADATA_CHARS`] is written out as the `128` below, because a
/// `const` cannot interpolate, and
/// `the_published_metadata_bounds_match_their_golden_bodies` fails the moment the two drift.
///
/// Two details are pinned here that the text refusal does not pin, and both matter to a client
/// reading a refusal it cannot retry its way out of. First, the `field` is one of the published
/// [`crate::TELEMETRY_FIELD_APP_VERSION`] and friends, never free prose: the bound covers eight
/// fields, so a client told only "your batch was rejected" cannot tell which of its own build
/// strings to fix. Second, there is **no `index`**: the batch's own metadata is one value for the
/// whole batch, and a client that read a missing `index` as row `0` would quarantine a perfectly
/// good correction and resubmit the same refusal forever.
///
/// `app_version` is quoted rather than a text field because it is the one an ordinary accident
/// overruns — a CI build that writes its full commit description into it — and the details carry no
/// `index` key at all rather than a null one, exactly as everywhere else in this contract.
pub const ERROR_TELEMETRY_METADATA_TOO_LONG: &str = r#"{"error":{"code":"validation_failed","message":"app_version exceeds 128 characters","details":{"field":"app_version","limit":128}}}"#;

/// A `validation_failed` refusal for a text-diff row whose `user_final` is empty.
///
/// `user_final` — the corrected text the creator settled on — is the one [`EditDiff`](crate::EditDiff)
/// field the contract requires to be non-empty: a correction with no final text is unusable
/// training signal (the label-correction contract refuses a `text_fix` with no text at all for the
/// same reason), so a compatible backend refuses the **whole batch** with this body, naming the
/// offending row under `details.index` / `details.field` exactly as [`ERROR_FIELD_TOO_LONG`] does.
///
/// The rule is reachable from a real gesture, not a hypothetical: a creator who deletes every word
/// of a subtitle cue produces an edit whose final text is empty, and an offline queue built from
/// those edits would otherwise ask for this refusal on every sync cycle — costing the whole flush
/// group to one row it can never send. That is why [`text_diff_unsendable_rows`](crate::text_diff_unsendable_rows)
/// holds such rows back before a drain sends them: the refusal below is the byte the server uses,
/// and the pre-check is the client declining to earn it.
pub const ERROR_USER_FINAL_EMPTY: &str = r#"{"error":{"code":"validation_failed","message":"user_final must be non-empty","details":{"field":"user_final","index":0}}}"#;

/// A `validation_failed` refusal for a text-diff row stamped further in the past than the
/// published clock-skew window.
///
/// The wire form of [`crate::TelemetryStampViolation::TooOld`]: the `message` is the violation's own
/// [`description`](crate::TelemetryStampViolation::description), `details.field` is
/// [`crate::TELEMETRY_FIELD_CREATED_AT_UNIX`], and `details.index` names the row — the same
/// `field` / `index` pair [`ERROR_FIELD_TOO_LONG`] and [`ERROR_USER_FINAL_EMPTY`] use, so one drain
/// reads a whole-batch refusal from any of the three per-row rules the same way.
///
/// The refusal is **not retryable** and it is not per-row: a wrong device clock fails the batch for
/// every row in it, so the fix is a corrected clock rather than a smaller batch. That is exactly
/// why [`crate::telemetry_stamp_violation`] is published — a drain runs it first, holds the row
/// back, and reports "your clock is wrong" instead of spending the flush group earning this body.
///
/// An unstamped row ([`EditDiff::created_at_unix`](crate::EditDiff) of `0`) never earns this body:
/// it is what a queue built before the stamp existed carries, and refusing it would break every
/// already-deployed client's text-diff sync on upgrade.
pub const ERROR_TEXT_DIFF_STAMP_TOO_OLD: &str = r#"{"error":{"code":"validation_failed","message":"created_at_unix is older than the tolerated clock skew","details":{"field":"created_at_unix","index":0}}}"#;

/// A `validation_failed` refusal for a text-diff row stamped further in the future than the
/// published clock-skew window.
///
/// The wire form of [`crate::TelemetryStampViolation::TooFarInFuture`], and the half of the rule a
/// fast clock earns: a device that has not synced its time reads hours ahead, so a row it stamps
/// today is stamped tomorrow by however much the clock is off. Same `code`, same
/// `details.field` / `details.index` shape as [`ERROR_TEXT_DIFF_STAMP_TOO_OLD`], same non-retryable
/// whole-batch consequence, and the same pre-check that keeps a client from earning it.
pub const ERROR_TEXT_DIFF_STAMP_TOO_FAR_IN_FUTURE: &str = r#"{"error":{"code":"validation_failed","message":"created_at_unix is further in the future than the tolerated clock skew","details":{"field":"created_at_unix","index":0}}}"#;

/// A `validation_failed` refusal for a text-diff row whose `audio_clip_ref` is an absolute URL.
///
/// The wire form of [`crate::AudioClipRefViolation::UrlHandle`]: the `message` is the violation's
/// own [`description`](crate::AudioClipRefViolation::description), `details.field` is
/// [`crate::TELEMETRY_FIELD_AUDIO_CLIP_REF`], and `details.index` names the row — the same
/// `field` / `index` pair [`ERROR_FIELD_TOO_LONG`], [`ERROR_USER_FINAL_EMPTY`], and the stamp
/// bodies use, so one drain reads a whole-batch refusal from any of the per-row rules the same
/// way.
///
/// `audio_clip_ref` is an opaque pointer into the user's own library, and the handle format is the
/// client's business — but a handle that is an `http://` or `https://` URL turns the row into a
/// pointer at remote media, which the flywheel must never carry, so a compatible backend refuses
/// the **whole batch** over it. The refusal is **not retryable** and not per-row: repeating the
/// same bytes earns the same body. That is exactly why
/// [`crate::audio_clip_ref_violation`] is published — a URL in a queue row is reachable from a
/// hand-edited project file or a corrupted local row, and a drain that ran the predicate first
/// holds the row back and reports the defect instead of wedging the flush group on a refusal it
/// can neither explain nor heal.
pub const ERROR_AUDIO_CLIP_REF_URL: &str = r#"{"error":{"code":"validation_failed","message":"audio_clip_ref must be an opaque handle, not a URL","details":{"field":"audio_clip_ref","index":0}}}"#;

/// A `validation_failed` refusal for an anonymous client id over the published length bound.
///
/// The body a compatible backend answers **any** identity-carrying request with when its
/// `anonymous_client_id` — body field or [`crate::ANONYMOUS_CLIENT_ID_HEADER`] — exceeds
/// [`crate::MAX_ANONYMOUS_CLIENT_ID_CHARS`] characters after trimming. It is the wire form of
/// [`crate::AnonymousClientIdViolation::TooLong`]: the `message` is the violation's own
/// [`description`](crate::AnonymousClientIdViolation::description), and the refusal carries no
/// `details` because the fix is never "send less of it" — the client's persisted id is corrupted
/// and must be regenerated, which no `details` key can do.
///
/// The `128` below is [`crate::MAX_ANONYMOUS_CLIENT_ID_CHARS`] written out, because a `const`
/// cannot interpolate; `the_published_identity_bound_matches_its_golden_body` fails the moment
/// the two drift. The refusal is **not retryable**: the same id presented again earns the same
/// refusal, so a client must repair its identity, not hammer the endpoint with it.
pub const ERROR_ANONYMOUS_ID_TOO_LONG: &str = r#"{"error":{"code":"validation_failed","message":"anonymous client id exceeds 128 characters"}}"#;

/// A `validation_failed` refusal for an anonymous client id carrying a character outside the
/// published charset.
///
/// The body a compatible backend answers with when the id contains anything besides ASCII
/// letters, digits, `'-'`, `'_'`, `'.'`, and `':'` — the charset
/// [`crate::AnonymousClientIdViolation::IllegalCharacter`] publishes, and the reason an id can
/// never smuggle a separator, a quote, or an e-mail address into a backend's logs, queries, and
/// object keys. The wire form of that violation, with its `description` as the `message` and no
/// `details`; **not retryable**, for the same reason as [`ERROR_ANONYMOUS_ID_TOO_LONG`].
pub const ERROR_ANONYMOUS_ID_ILLEGAL_CHARACTER: &str = r#"{"error":{"code":"validation_failed","message":"anonymous client id may only contain letters, digits, '-', '_', '.', ':'"}}"#;

/// A `validation_failed` refusal for a [`crate::ShieldConfig`] whose temporal padding is over the
/// published ceiling.
///
/// The body a compatible backend answers a `POST /v1/jobs/cloud-boost` with when its
/// `shield_config.temporal_padding_frames` exceeds [`crate::MAX_TEMPORAL_PADDING_FRAMES`]. It is
/// the wire form of [`crate::ShieldConfigViolation::TemporalPaddingFrames`]: the `message` is the
/// violation's own [`crate::ShieldConfigViolation::description`], and `details` carries the dotted
/// `field` path plus the offending `value` beside the `limit` it broke.
///
/// The `30` below is [`crate::MAX_TEMPORAL_PADDING_FRAMES`] written out, because a `const` cannot
/// interpolate; `the_published_shield_padding_ceiling_matches_its_golden_body` fails the moment the
/// two drift.
///
/// The refusal is **not retryable** and is deliberately whole-request rather than clamped: the
/// config the client sent is not the config a backend would run, so quietly substituting the
/// ceiling would answer a request nobody made. A `detect_privacy` job that turns every detector
/// off is refused with the same code and `details.reason =
/// [`crate::SHIELD_DETAIL_NO_DETECTOR`]` instead.
pub const ERROR_SHIELD_TEMPORAL_PADDING_OVER_CEILING: &str = r#"{"error":{"code":"validation_failed","message":"temporal_padding_frames exceeds the published frame ceiling","details":{"field":"shield_config.temporal_padding_frames","limit":30,"value":31}}}"#;

/// A `validation_failed` refusal for a [`ShieldConfig`](crate::ShieldConfig) that switches every
/// detector off on a [`CloudBoostTaskKind::DetectPrivacy`](crate::CloudBoostTaskKind::DetectPrivacy)
/// job.
///
/// The body a compatible backend answers a `detect_privacy` job whose `shield_config` turns every
/// detector off. It is the wire form of
/// [`ShieldConfigViolation::NoDetectorEnabled`](crate::ShieldConfigViolation::NoDetectorEnabled):
/// `details` carries the published `field` path and `reason` =
/// [`SHIELD_DETAIL_NO_DETECTOR`](crate::SHIELD_DETAIL_NO_DETECTOR) rather than a padding bound, so a
/// client branches on a machine-matchable reason instead of prose. The client pre-flights this with
/// [`shield_config_detects_nothing`](crate::shield_config_detects_nothing) before it uploads, so a
/// well-behaved client never sends the request that earns this body; the server still refuses it, and
/// this is the byte it refuses with.
///
/// The refusal is whole-request and **not retryable**: a `detect_privacy` job with nothing switched on
/// is refused rather than answered with an empty track list, because a caller that cannot tell "no
/// faces" from "nobody looked" ships an unredacted clip. The `field` and `reason` keys are published
/// under the same dotted convention as every other shield refusal, so a backend and a client cannot
/// drift apart on the name alone.
pub const ERROR_SHIELD_NO_DETECTOR: &str = r#"{"error":{"code":"validation_failed","message":"a detect_privacy job with every detector switched off has nothing to detect","details":{"field":"shield_config.detectors","reason":"no_detector_enabled"}}}"#;

/// A `validation_failed` refusal for a [`ShieldConfig`](crate::ShieldConfig) whose spatial padding
/// ratio is not finite, is negative, or is above the published ceiling
/// ([`MAX_SPATIAL_PADDING_RATIO`](crate::MAX_SPATIAL_PADDING_RATIO)).
///
/// The body a compatible backend answers a `shield_config` carrying a spatial padding ratio the
/// contract refuses. It is the wire form of
/// [`ShieldConfigViolation::SpatialPaddingRatio`](crate::ShieldConfigViolation::SpatialPaddingRatio):
/// `details` carries the dotted `field` path, the `limit` the published ceiling, and the offending
/// `value`. The `1.0` and `-1.0` below are [`MAX_SPATIAL_PADDING_RATIO`](crate::MAX_SPATIAL_PADDING_RATIO)
/// and a representative negative ratio written out, because a `const` cannot interpolate;
/// `the_published_spatial_padding_refusal_matches_its_golden_body` fails the moment the two drift, and
/// the cloud's parity suite pins the live refusal to these exact bytes.
///
/// Like the temporal-padding refusal this is whole-request, not clamped: the client sends the config
/// it means to run, and a backend that quietly substituted the ceiling would answer a request nobody
/// made. A `0.0` ratio is legal (no spatial padding) and only a non-finite, negative, or over-ceiling
/// value is refused, so the absent floor is by design rather than by omission.
pub const ERROR_SHIELD_SPATIAL_PADDING_OVER_CEILING: &str = r#"{"error":{"code":"validation_failed","message":"spatial_padding_ratio must be finite and within 0.0 to the published ceiling","details":{"field":"shield_config.spatial_padding_ratio","limit":1.0,"value":-1.0}}}"#;

/// A `validation_failed` refusal for a model-release download URL the published artifact-safety
/// rule rejects — the body a backend answers a *promotion* with.
///
/// The odd one out among these goldens: every other refusal is answered to a client mid-session,
/// while this one is answered to an **operator** at the door that writes a URL (the release
/// registry, on a self-hosted backend a `POST` that activates a checkpoint). It exists because the
/// same rule is enforced at two doors and the two must not name the same problem differently. A
/// registry that reported the column it stores the URL in (`r2_download_url`) while
/// [`validate_model_manifest`](crate::validate_model_manifest) reports the wire field an open
/// client actually refused on (`models[].download_url`) leaves an operator and a client pointing at
/// two spellings of one defect — and the fetch-side rule refuses the *whole* catalog over a single
/// bad artifact, so that mismatch costs every device its model catalog while the registry still
/// reports the promotion live.
///
/// So `details.field` is [`MODEL_FIELD_DOWNLOAD_URL`] — the published wire path, reached through
/// [`ModelArtifactUrlViolation::field`] rather than retyped — and `details.reason` is that
/// violation's [`ModelArtifactUrlViolation::reason`], the stable identifier an alert rule or a
/// dashboard grouping keys on. The `message` is the violation's own
/// [`ModelArtifactUrlViolation::description`], matching the three `shield_config` goldens, so no
/// private prose is frozen here.
///
/// The example URL carries `user:pass@` userinfo: the case a private look-alike rule most often
/// forgets, and the one the contract refuses on **every** scheme because it hides the host the
/// weights really come from. The refusal is **not retryable** and is deliberately whole-request —
/// nothing is stored, so no half-promoted release can outlive the refusal.
pub const ERROR_MODEL_DOWNLOAD_URL_UNSAFE: &str = r#"{"error":{"code":"validation_failed","message":"download_url must not carry userinfo (user:pass@host) on any scheme","details":{"field":"models[].download_url","reason":"download_url_userinfo"}}}"#;

/// A `job_not_found` refusal for a Cloud Boost job id the server does not know — the body a
/// compatible backend answers `GET /v1/jobs/{job_id}`, `.../stream`, and `.../result` with when the
/// id is wrong or the job has already been purged.
///
/// The unguessable UUIDv4 `job_id` is the *only* capability for a Cloud Boost job (the open client
/// sends no account identity on these routes), so this refusal is final: there is no other way to
/// reach the job and repeating the same id cannot conjure it. That is what separates it from
/// `conflict`, which a job still processing answers with — a different code, and a job that may yet
/// succeed. `details.job_id` echoes the id that was looked up, so a client can log which job it lost
/// track of without parsing the prose `message`.
///
/// The refusal is **not retryable** — the only retryable code in the contract is
/// [`crate::ERROR_CODE_SERVICE_UNAVAILABLE`] — and it carries the looked-up id back verbatim rather
/// than a count, so two clients that queried different unknown ids are never told they failed the
/// same way. The `9f1b0c2e-…` below is a fixed example id; the control plane's parity suite pins its
/// live unknown-job `404` to these exact bytes, so a re-worded message or a renamed `details` key
/// fails both suites at once instead of two locally-agreeing literals drifting from the contract.
pub const ERROR_JOB_NOT_FOUND: &str = r#"{"error":{"code":"job_not_found","message":"unknown or expired Cloud Boost job","details":{"job_id":"9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e"}}}"#;

// The five published floor refusals of `POST /v1/jobs/cloud-boost`, one per
// [`crate::CloudBoostRequestViolation`] variant, in the order
// [`crate::cloud_boost_request_violation`] tests them.
//
// They are pinned together because the rule is one rule with five fields, and a backend that
// reproduces four of them is as broken as one that reproduces none: a client pre-flighting against
// the published predicate would wave through a request this backend then refuses wholesale, after
// the smart proxy was already encoded and uploaded.

/// `POST /v1/jobs/cloud-boost` — a handshake whose `locale` arrived empty or whitespace-only.
///
/// Decodes into [`crate::ApiErrorEnvelope`]; the code is [`crate::ERROR_CODE_VALIDATION_FAILED`],
/// which is **not** retryable. Matches [`crate::CloudBoostRequestViolation::BlankLocale`].
pub const ERROR_CLOUD_BOOST_LOCALE_BLANK: &str = r#"{"error":{"code":"validation_failed","message":"locale must be non-empty","details":{"field":"locale"}}}"#;

/// `POST /v1/jobs/cloud-boost` — a handshake describing a zero-length media.
///
/// The reachable case is a media probe that could not read a duration, which yields `0` rather than
/// an error at this layer. Refused rather than dispatched: a zero-duration job burns a GPU lease and
/// returns an empty payload a client cannot tell from "nothing was found".
///
/// Decodes into [`crate::ApiErrorEnvelope`]; matches
/// [`crate::CloudBoostRequestViolation::ZeroMediaDuration`].
pub const ERROR_CLOUD_BOOST_MEDIA_DURATION_ZERO: &str = r#"{"error":{"code":"validation_failed","message":"media_duration_ms must be greater than zero","details":{"field":"media_duration_ms"}}}"#;

/// `POST /v1/jobs/cloud-boost` — a handshake describing an empty smart proxy.
///
/// The reachable case is a proxy build that wrote nothing (a full disk, an encoder that died on the
/// first frame): `proxy_size_bytes` is whatever the build produced, so an empty build reserves a
/// slot, spends storage and egress on an upload, and then hands a worker zero bytes to decode.
///
/// Decodes into [`crate::ApiErrorEnvelope`]; matches
/// [`crate::CloudBoostRequestViolation::ZeroProxySize`].
pub const ERROR_CLOUD_BOOST_PROXY_SIZE_ZERO: &str = r#"{"error":{"code":"validation_failed","message":"proxy_size_bytes must be greater than zero","details":{"field":"proxy_size_bytes"}}}"#;

/// `POST /v1/jobs/cloud-boost` — a handshake with no proxy MIME type.
///
/// Decodes into [`crate::ApiErrorEnvelope`]; matches
/// [`crate::CloudBoostRequestViolation::BlankProxyContentType`].
pub const ERROR_CLOUD_BOOST_PROXY_CONTENT_TYPE_BLANK: &str = r#"{"error":{"code":"validation_failed","message":"proxy_content_type must be non-empty","details":{"field":"proxy_content_type"}}}"#;

/// `POST /v1/jobs/cloud-boost` — a handshake whose glossary carries a blank term.
///
/// The one floor refusal that names a list position: `details.index` is the offset of the offending
/// entry, because "your glossary has an empty term" is not actionable while "term #3 is empty" is.
/// The body below pins index `1`, the second entry; a backend reporting a different blank entry
/// differs only in that number.
///
/// Decodes into [`crate::ApiErrorEnvelope`]; matches
/// [`crate::CloudBoostRequestViolation::BlankGlossaryTerm`].
pub const ERROR_CLOUD_BOOST_GLOSSARY_TERM_BLANK: &str = r#"{"error":{"code":"validation_failed","message":"glossary terms must be non-empty","details":{"field":"glossary_terms","index":1}}}"#;

// The three published refusals of `DELETE /v1/jobs/{job_id}`. Cancelling is the destructive half of
// the job lifecycle, so it is the one job verb with more than one way to be wrong, and every one of
// them lands on a client that has already given up on the job — an opaque refusal here is read as
// "my cancel failed and the job is still burning" when the truth is one of three very different
// things. They are pinned together, and next to
// [`ERROR_JOB_NOT_FOUND`] rather than far from it, because the first question a client asks about a
// refused cancel is always "did it stop?" and the code is the only answer.

/// `DELETE /v1/jobs/{job_id}` — the job had already finished, so there was nothing left to stop.
///
/// A *succeeded* job is refused rather than cancelled on purpose: its payload is still retrievable
/// from `GET /v1/jobs/{job_id}/result`, and a cancel that deleted it would destroy output the caller
/// paid for and may still want. `details.status` names the state it actually reached (`succeeded`,
/// `failed`), so a client can tell "your job finished, read the result" from "your job failed" — the
/// same `details.status` the result endpoint uses for the mirror-image refusal.
///
/// Decodes into [`crate::ApiErrorEnvelope`]; the code is [`crate::ERROR_CODE_CONFLICT`], which is
/// **not** retryable. The `9f1b0c2e-…` id and the `succeeded` status are a fixed example; the
/// control plane's parity suite pins its live already-finished `409` to these exact bytes.
pub const ERROR_JOB_CANCEL_ALREADY_FINISHED: &str = r#"{"error":{"code":"conflict","message":"cloud boost job 9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e already succeeded; nothing to cancel","details":{"status":"succeeded"}}}"#;

/// `DELETE /v1/jobs/{job_id}` — the caller presented an identity that does not own the job.
///
/// The published consequence of the ownership rule on
/// [`crate::CloudBoostJobCancellation`]: a `job_id` is a *read* capability and nothing more, so a
/// job created with [`crate::ANONYMOUS_CLIENT_ID_HEADER`] can only be cancelled by that same id.
/// Without this refusal, one `job_id` scraped out of a log line or an SSE frame would let a stranger
/// stop somebody else's paid GPU work and delete their uploaded proxy — a cheap denial-of-wallet.
///
/// Decodes into [`crate::ApiErrorEnvelope`]; the code is
/// [`crate::ERROR_CODE_ANONYMOUS_ID_MISMATCH`] (`400`), which is **not** retryable: repeating the
/// same identity earns the same refusal, so a client must not spin on it.
pub const ERROR_JOB_CANCEL_NOT_OWNER: &str = r#"{"error":{"code":"anonymous_client_id_mismatch","message":"x-tinycut-anonymous-client-id does not match the owner of this Cloud Boost job"}}"#;

/// `DELETE /v1/jobs/{job_id}` — an owned job was presented with no identity at all.
///
/// The other half of the same rule. The message deliberately does **not** quote the shared
/// [`crate::ERROR_CODE_MISSING_ANONYMOUS_CLIENT_ID`] wording ("header or `anonymous_client_id`
/// field"), because erasure and job creation can carry the id in a JSON body while a cancel is a
/// bodyless `DELETE` where the header is the only place an identity can ride — a message offering a
/// body field points a client at a door that does not exist on this endpoint.
///
/// Decodes into [`crate::ApiErrorEnvelope`]; the code is
/// [`crate::ERROR_CODE_MISSING_ANONYMOUS_CLIENT_ID`] (`400`), not retryable.
pub const ERROR_JOB_CANCEL_IDENTITY_REQUIRED: &str = r#"{"error":{"code":"missing_anonymous_client_id","message":"x-tinycut-anonymous-client-id is required to cancel a Cloud Boost job this identity does not own"}}"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ApiErrorEnvelope, CLOUD_BOOST_JOB_PARAMETERS_WIRE_FIELDS, CloudBoostJobParameters,
        CloudBoostTaskKind, CreateCloudBoostJobRequest, ERROR_CODE_ANONYMOUS_ID_MISMATCH,
        ERROR_CODE_CONFLICT,
        ERROR_CODE_JOB_NOT_FOUND, ERROR_CODE_MISSING_ANONYMOUS_CLIENT_ID,
        ERROR_CODE_SERVICE_UNAVAILABLE, ERROR_CODE_VALIDATION_FAILED, MODEL_FIELD_DOWNLOAD_URL,
        PROTOCOL_VERSION, SHIELD_DETAIL_NO_DETECTOR, SHIELD_FIELD_SPATIAL_PADDING_RATIO,
        SHIELD_FIELD_TEMPORAL_PADDING_FRAMES, ServerVersionInfo, TELEMETRY_DETAIL_BATCH_TOO_LARGE,
        TelemetryErasureResponse, TelemetryIngestReceipt, serde_wire_field_names,
    };

    /// Every published golden body must be parseable JSON, so a typo in a constant fails here
    /// before it can masquerade as a contract a backend is expected to reproduce.
    #[test]
    fn every_golden_body_is_valid_json() {
        for body in [
            VERSION_PROBE,
            TELEMETRY_INGEST_RECEIPT,
            TELEMETRY_ERASURE_RECEIPT,
            TELEMETRY_ERASURE_RECEIPT_NOTHING,
            CLOUD_BOOST_JOB_PARAMETERS,
            CLOUD_BOOST_JOB_PARAMETERS_MINIMAL,
            CLOUD_BOOST_CREATE_REQUEST,
            ERROR_VALIDATION_NO_DETAILS,
            ERROR_BATCH_TOO_LARGE,
            ERROR_SERVICE_UNAVAILABLE,
            ERROR_REQUEST_BODY_TOO_LARGE,
            ERROR_FIELD_TOO_LONG,
            ERROR_TELEMETRY_METADATA_TOO_LONG,
            ERROR_USER_FINAL_EMPTY,
            ERROR_TEXT_DIFF_STAMP_TOO_OLD,
            ERROR_TEXT_DIFF_STAMP_TOO_FAR_IN_FUTURE,
            ERROR_AUDIO_CLIP_REF_URL,
            ERROR_ANONYMOUS_ID_TOO_LONG,
            ERROR_ANONYMOUS_ID_ILLEGAL_CHARACTER,
            ERROR_SHIELD_TEMPORAL_PADDING_OVER_CEILING,
            ERROR_SHIELD_NO_DETECTOR,
            ERROR_SHIELD_SPATIAL_PADDING_OVER_CEILING,
            ERROR_MODEL_DOWNLOAD_URL_UNSAFE,
            ERROR_JOB_NOT_FOUND,
            ERROR_CLOUD_BOOST_LOCALE_BLANK,
            ERROR_CLOUD_BOOST_MEDIA_DURATION_ZERO,
            ERROR_CLOUD_BOOST_PROXY_SIZE_ZERO,
            ERROR_CLOUD_BOOST_PROXY_CONTENT_TYPE_BLANK,
            ERROR_CLOUD_BOOST_GLOSSARY_TERM_BLANK,
            ERROR_JOB_CANCEL_ALREADY_FINISHED,
            ERROR_JOB_CANCEL_NOT_OWNER,
            ERROR_JOB_CANCEL_IDENTITY_REQUIRED,
        ] {
            let value: serde_json::Value = serde_json::from_str(body)
                .unwrap_or_else(|error| panic!("golden body is not valid JSON ({error}): {body}"));
            assert!(
                value.is_object(),
                "a golden body must be a JSON object: {body}"
            );
        }
    }

    /// The strongest guarantee this module can make: each golden body is not merely *readable* by
    /// its DTO but is *exactly* what the DTO writes. Decoding then re-encoding must reproduce the
    /// constant byte-for-byte, so adding a field, renaming one, or flipping a `skip_serializing_if`
    /// in [`crate::protocol`] breaks this test on the client at the same moment it breaks the
    /// cloud's byte-for-byte assertion against the same constant — instead of two copies of a stale
    /// literal quietly agreeing with each other.
    #[test]
    fn version_probe_is_exactly_what_the_dto_writes() {
        let decoded: ServerVersionInfo = serde_json::from_str(VERSION_PROBE).expect("decodes");
        assert_eq!(decoded.protocol_version, PROTOCOL_VERSION);
        assert_eq!(
            serde_json::to_string(&decoded).expect("encodes"),
            VERSION_PROBE,
            "the published version probe must equal ServerVersionInfo's canonical encoding"
        );
    }

    #[test]
    fn telemetry_ingest_receipt_is_exactly_what_the_dto_writes() {
        let decoded: TelemetryIngestReceipt =
            serde_json::from_str(TELEMETRY_INGEST_RECEIPT).expect("decodes");
        assert_eq!(decoded.accepted, 2);
        assert_eq!(
            serde_json::to_string(&decoded).expect("encodes"),
            TELEMETRY_INGEST_RECEIPT
        );
    }

    #[test]
    fn telemetry_erasure_receipts_are_exactly_what_the_dto_writes() {
        for golden in [TELEMETRY_ERASURE_RECEIPT, TELEMETRY_ERASURE_RECEIPT_NOTHING] {
            let decoded: TelemetryErasureResponse = serde_json::from_str(golden).expect("decodes");
            assert_eq!(
                serde_json::to_string(&decoded).expect("encodes"),
                golden,
                "the erasure receipt must equal TelemetryErasureResponse's canonical encoding"
            );
        }

        // The populated receipt really did remove rows; the idempotent repeat really did not.
        let removed: TelemetryErasureResponse =
            serde_json::from_str(TELEMETRY_ERASURE_RECEIPT).expect("decodes");
        assert!(removed.erased && removed.records_deleted > 0);
        let repeated: TelemetryErasureResponse =
            serde_json::from_str(TELEMETRY_ERASURE_RECEIPT_NOTHING).expect("decodes");
        assert!(!repeated.erased && repeated.records_deleted == 0 && repeated.objects_purged == 0);
    }

    /// The full parameter envelope is byte-stable in both directions, so the claim surface a
    /// control plane renders for its worker is the same shape this crate publishes.
    #[test]
    fn cloud_boost_job_parameters_are_exactly_what_the_dto_writes() {
        let decoded: CloudBoostJobParameters =
            serde_json::from_str(CLOUD_BOOST_JOB_PARAMETERS).expect("decodes");
        assert_eq!(decoded.locale, "vi-VN");
        assert_eq!(decoded.glossary_terms, vec!["TinyCut".to_string()]);
        let shield = decoded
            .shield_config
            .as_ref()
            .expect("a full envelope carries a shield");
        assert!(shield.detect_plates && shield.detect_faces && shield.detect_qr);
        assert!(!shield.detect_screen_pii);
        assert_eq!(shield.temporal_padding_frames, 5);
        assert!(!decoded.is_default());

        assert_eq!(
            serde_json::to_string(&decoded).expect("encodes"),
            CLOUD_BOOST_JOB_PARAMETERS,
            "the parameter envelope must equal CloudBoostJobParameters' canonical encoding"
        );

        // The published key set is the constant, not whatever the struct happens to hold today.
        let fields = serde_wire_field_names(&decoded);
        let expected: std::collections::BTreeSet<String> = CLOUD_BOOST_JOB_PARAMETERS_WIRE_FIELDS
            .iter()
            .map(|f| (*f).to_string())
            .collect();
        assert_eq!(fields, expected, "the envelope's wire keys drifted");
    }

    /// The published create-request body is exactly what [`crate::CreateCloudBoostJobRequest`]
    /// encodes: it decodes into the DTO, re-renders to the same object (key set and values), and
    /// carries exactly the published key set. The create request is the one Cloud Boost body with no
    /// per-response identifier, so this is the byte-for-byte pin the identifier-bearing response
    /// bodies cannot carry — a rename, addition, or removal fails here rather than shipping a body the
    /// control plane rejects or, worse, silently asks it to do something different.
    #[test]
    fn cloud_boost_create_request_is_exactly_what_the_dto_writes() {
        let decoded: CreateCloudBoostJobRequest =
            serde_json::from_str(CLOUD_BOOST_CREATE_REQUEST).expect("decodes");
        assert_eq!(decoded.task, CloudBoostTaskKind::Transcribe);
        assert_eq!(decoded.locale, "vi-VN");
        assert_eq!(decoded.media_duration_ms, 600_000);
        assert_eq!(decoded.proxy_content_type, "audio/ogg");
        assert_eq!(decoded.proxy_size_bytes, 3_600_000);
        assert_eq!(decoded.glossary_terms, vec!["TinyCut".to_string()]);
        assert!(
            decoded.shield_config.is_none(),
            "a transcribe job carries no privacy config"
        );

        // Re-rendering reproduces the published object key for key. The comparison is an
        // order-independent `Value` equality because `CreateCloudBoostJobRequest` deliberately does
        // not implement `PartialEq`, exactly as the client's own round-trip test does it — the key set
        // and values are the contract, not the field order on the wire.
        let rendered = serde_json::to_value(&decoded).expect("encodes");
        let expected: serde_json::Value =
            serde_json::from_str(CLOUD_BOOST_CREATE_REQUEST).expect("golden is valid JSON");
        assert_eq!(
            rendered, expected,
            "the create request drifted from its published body"
        );

        // And the key set is the published one, read from serde's own output rather than a hand-typed
        // struct dump, so the pin tracks the DTO rather than a private copy of it.
        let fields = serde_wire_field_names(&decoded);
        let expected_fields: std::collections::BTreeSet<String> = [
            "task",
            "locale",
            "media_duration_ms",
            "proxy_content_type",
            "proxy_size_bytes",
            "glossary_terms",
            "shield_config",
        ]
        .iter()
        .map(|f| (*f).to_string())
        .collect();
        assert_eq!(fields, expected_fields, "the request's wire keys drifted");
    }

    /// An envelope that omits the optional keys still decodes — and re-encodes **filled in**, not
    /// omitted. That asymmetry is the contract: absent means "no glossary, no shield", while the
    /// canonical encoding of that answer is the empty list and an explicit `null`. A backend that
    /// echoes what it was given instead of what it parsed is still compatible, so this pins the
    /// tolerant read and the one strict write without demanding both spellings on the wire.
    #[test]
    fn a_minimal_parameter_envelope_reads_absent_parameters_as_their_defaults() {
        let decoded: CloudBoostJobParameters =
            serde_json::from_str(CLOUD_BOOST_JOB_PARAMETERS_MINIMAL).expect("decodes");
        assert_eq!(decoded.locale, "en-US");
        assert!(
            decoded.is_default(),
            "locale alone is the whole caller configuration"
        );
        assert_eq!(
            serde_json::to_string(&decoded).expect("encodes"),
            r#"{"locale":"en-US","glossary_terms":[],"shield_config":null}"#
        );
    }

    /// Two envelopes are compared by value, so a backend can tell "the parameters I recorded are
    /// the ones this request described" from "something changed" -- and a changed glossary term is
    /// a change, which is the comparison that matters when a job is re-sent.
    #[test]
    fn parameter_envelopes_compare_by_value() {
        let request: CreateCloudBoostJobRequest = serde_json::from_str(
            r#"{"task":"detect_privacy","locale":"vi-VN","media_duration_ms":12000,"proxy_content_type":"video/mp4","proxy_size_bytes":84000000,"glossary_terms":["TinyCut"],"shield_config":{"detect_plates":true,"detect_faces":true,"detect_screen_pii":false,"detect_qr":true,"blur_style":"pixelate","spatial_padding_ratio":0.15,"temporal_padding_frames":5}}"#,
        )
        .expect("decodes");
        assert_eq!(
            CloudBoostJobParameters::from_create_request(&request),
            CloudBoostJobParameters::from_create_request(&request),
            "the same request describes the same envelope"
        );
        assert_ne!(
            CloudBoostJobParameters::from_create_request(&request),
            CloudBoostJobParameters::new("vi-VN"),
            "a glossary the caller set is part of the envelope"
        );
        assert_ne!(
            CloudBoostJobParameters::new("vi-VN"),
            CloudBoostJobParameters::new("en-US"),
            "so is the locale"
        );
    }

    /// The single-parameter constructor renders exactly the minimal golden body's canonical form,
    /// so a backend that builds the envelope by hand and one that reads it off a request agree.
    #[test]
    fn the_locale_only_envelope_is_the_minimal_one_filled_in() {
        let built = CloudBoostJobParameters::new("en-US");
        assert!(built.is_default());
        let canonical = r#"{"locale":"en-US","glossary_terms":[],"shield_config":null}"#;
        assert_eq!(
            serde_json::to_string(&built).expect("encodes"),
            canonical,
            "building the envelope by hand must render the same bytes as reading it off the wire"
        );

        // And the minimal golden body *is* that envelope with the two optional keys left out, so
        // both spellings of "no glossary, no shield" land on the one value this constructor builds.
        let minimal: CloudBoostJobParameters =
            serde_json::from_str(CLOUD_BOOST_JOB_PARAMETERS_MINIMAL).expect("decodes");
        assert_eq!(serde_json::to_string(&minimal).expect("encodes"), canonical);
    }

    /// The envelope is *derived* from the create handshake, never hand-written beside it: the two
    /// must agree term for term, and the upload-description fields must stay out of it.
    #[test]
    fn the_parameter_envelope_is_what_the_create_request_describes() {
        let request: CreateCloudBoostJobRequest = serde_json::from_str(
            r#"{"task":"detect_privacy","locale":"vi-VN","media_duration_ms":12000,"proxy_content_type":"video/mp4","proxy_size_bytes":84000000,"glossary_terms":["TinyCut"],"shield_config":{"detect_plates":true,"detect_faces":true,"detect_screen_pii":false,"detect_qr":true,"blur_style":"pixelate","spatial_padding_ratio":0.15,"temporal_padding_frames":5}}"#,
        )
        .expect("the create request decodes");

        assert_eq!(
            serde_json::to_string(&CloudBoostJobParameters::from_create_request(&request))
                .expect("encodes"),
            CLOUD_BOOST_JOB_PARAMETERS,
            "the handshake's parameters must be exactly the published envelope"
        );

        // `locale` is the one field that always survives; the upload description never does.
        for (field, value) in [
            ("task", request.task.as_str()),
            ("media_duration_ms", "12000"),
            ("proxy_content_type", request.proxy_content_type.as_str()),
            ("proxy_size_bytes", "84000000"),
        ] {
            assert!(
                !serde_wire_field_names(&CloudBoostJobParameters::from_create_request(&request))
                    .contains(field),
                "{field} describes the upload, not the caller's intent"
            );
            assert!(!value.is_empty());
        }
    }

    #[test]
    fn error_envelopes_are_exactly_what_the_dto_writes() {
        for golden in [
            ERROR_VALIDATION_NO_DETAILS,
            ERROR_BATCH_TOO_LARGE,
            ERROR_SERVICE_UNAVAILABLE,
            ERROR_REQUEST_BODY_TOO_LARGE,
            ERROR_FIELD_TOO_LONG,
            ERROR_TELEMETRY_METADATA_TOO_LONG,
            ERROR_USER_FINAL_EMPTY,
            ERROR_TEXT_DIFF_STAMP_TOO_OLD,
            ERROR_TEXT_DIFF_STAMP_TOO_FAR_IN_FUTURE,
            ERROR_AUDIO_CLIP_REF_URL,
            ERROR_ANONYMOUS_ID_TOO_LONG,
            ERROR_ANONYMOUS_ID_ILLEGAL_CHARACTER,
            ERROR_SHIELD_TEMPORAL_PADDING_OVER_CEILING,
            ERROR_SHIELD_NO_DETECTOR,
            ERROR_SHIELD_SPATIAL_PADDING_OVER_CEILING,
            ERROR_MODEL_DOWNLOAD_URL_UNSAFE,
            ERROR_JOB_NOT_FOUND,
            ERROR_CLOUD_BOOST_LOCALE_BLANK,
            ERROR_CLOUD_BOOST_MEDIA_DURATION_ZERO,
            ERROR_CLOUD_BOOST_PROXY_SIZE_ZERO,
            ERROR_CLOUD_BOOST_PROXY_CONTENT_TYPE_BLANK,
            ERROR_CLOUD_BOOST_GLOSSARY_TERM_BLANK,
            ERROR_JOB_CANCEL_ALREADY_FINISHED,
            ERROR_JOB_CANCEL_NOT_OWNER,
            ERROR_JOB_CANCEL_IDENTITY_REQUIRED,
        ] {
            let decoded: ApiErrorEnvelope = serde_json::from_str(golden).expect("decodes");
            assert_eq!(
                serde_json::to_string(&decoded).expect("encodes"),
                golden,
                "the published error envelope must equal ApiErrorEnvelope's canonical encoding"
            );
        }

        // The no-details refusal really omits `details` (never an explicit null), and the codes
        // branch on the published constants, not on literals this module could restate wrong.
        let validation: ApiErrorEnvelope =
            serde_json::from_str(ERROR_VALIDATION_NO_DETAILS).expect("decodes");
        assert_eq!(validation.error.code, ERROR_CODE_VALIDATION_FAILED);
        assert!(validation.error.details.is_none());
        assert!(!validation.error.is_retryable());

        // The empty-`user_final` refusal names the row and the field the way the over-long
        // refusal does, but carries no bound: the rule is "must be non-empty", not a size.
        let empty_final: ApiErrorEnvelope =
            serde_json::from_str(ERROR_USER_FINAL_EMPTY).expect("decodes");
        assert_eq!(empty_final.error.code, ERROR_CODE_VALIDATION_FAILED);
        assert_eq!(
            empty_final
                .error
                .detail("field")
                .and_then(serde_json::Value::as_str),
            Some("user_final"),
            "the empty-final refusal must name the field it refuses"
        );
        assert_eq!(
            empty_final
                .error
                .detail("index")
                .and_then(serde_json::Value::as_u64),
            Some(0),
            "the empty-final refusal must name the offending row"
        );
        assert!(
            empty_final.error.detail("limit").is_none(),
            "an empty field breaks no numeric bound, so no limit is published"
        );
        assert!(!empty_final.error.is_retryable());

        let batch: ApiErrorEnvelope = serde_json::from_str(ERROR_BATCH_TOO_LARGE).expect("decodes");
        assert_eq!(batch.error.code, ERROR_CODE_VALIDATION_FAILED);
        assert_eq!(
            batch
                .error
                .detail("reason")
                .and_then(serde_json::Value::as_str),
            Some(TELEMETRY_DETAIL_BATCH_TOO_LARGE)
        );
        assert!(!batch.error.is_retryable());

        let unavailable: ApiErrorEnvelope =
            serde_json::from_str(ERROR_SERVICE_UNAVAILABLE).expect("decodes");
        assert_eq!(unavailable.error.code, ERROR_CODE_SERVICE_UNAVAILABLE);
        assert!(unavailable.error.is_retryable());

        // The unknown-job 404 is the one job refusal a client must NOT retry: the id is the only
        // capability for a Cloud Boost job, so a wrong or purged id is final, while a job still
        // processing answers `conflict` (a different code) and may succeed later. `details.job_id`
        // echoes the looked-up id, so a client logs which job it lost track of without parsing the
        // prose message.
        let missing: ApiErrorEnvelope = serde_json::from_str(ERROR_JOB_NOT_FOUND).expect("decodes");
        assert_eq!(missing.error.code, ERROR_CODE_JOB_NOT_FOUND);
        assert!(!missing.error.is_retryable());
        // The cancel refusals are the three ways `DELETE /v1/jobs/{job_id}` can be wrong, and none
        // of them is retryable: a job that already finished will not un-finish, and an identity the
        // backend does not record as the owner will not become the owner by being sent again. The
        // already-finished body must name the state the job reached under `details.status` — the same
        // key the result endpoint's mirror-image refusal uses — because "read the result" and "the
        // job failed" are different advice for the same HTTP code.
        let finished: ApiErrorEnvelope =
            serde_json::from_str(ERROR_JOB_CANCEL_ALREADY_FINISHED).expect("decodes");
        assert_eq!(finished.error.code, ERROR_CODE_CONFLICT);
        assert!(!finished.error.is_retryable());
        assert_eq!(
            finished
                .error
                .detail("status")
                .and_then(serde_json::Value::as_str),
            Some("succeeded"),
            "the already-finished refusal must name the state under details.status"
        );

        let not_owner: ApiErrorEnvelope =
            serde_json::from_str(ERROR_JOB_CANCEL_NOT_OWNER).expect("decodes");
        assert_eq!(not_owner.error.code, ERROR_CODE_ANONYMOUS_ID_MISMATCH);
        assert!(!not_owner.error.is_retryable());
        assert!(
            not_owner.error.details.is_none(),
            "the ownership refusal must not echo the rejected identity back: it is a \
             secret-adjacent value and an error page is the worst place to repeat one"
        );

        let identity_required: ApiErrorEnvelope =
            serde_json::from_str(ERROR_JOB_CANCEL_IDENTITY_REQUIRED).expect("decodes");
        assert_eq!(
            identity_required.error.code,
            ERROR_CODE_MISSING_ANONYMOUS_CLIENT_ID
        );
        assert!(!identity_required.error.is_retryable());

        assert_eq!(
            missing
                .error
                .detail("job_id")
                .and_then(serde_json::Value::as_str),
            Some("9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e"),
            "the golden body must echo the looked-up job_id under details.job_id"
        );
    }

    /// The cross-repo drift guard for the request-body ceiling.
    ///
    /// [`ERROR_REQUEST_BODY_TOO_LARGE`] spells the bound out as a literal because a `const` cannot
    /// interpolate, so this test is the only thing tying the two together. It fails here the moment
    /// [`crate::MAX_REQUEST_BODY_BYTES`] moves, and fails in `tinycut-cloud`'s wire-parity suite at
    /// the same moment, because that suite asserts the live server's own `413` body equals this
    /// constant — which is precisely the failure this module exists to replace, where two
    /// hand-copied literals agreed with each other and with no server.
    #[test]
    fn the_published_body_ceiling_matches_its_golden_body() {
        let envelope: ApiErrorEnvelope =
            serde_json::from_str(ERROR_REQUEST_BODY_TOO_LARGE).expect("decodes");
        assert_eq!(envelope.error.code, crate::ERROR_CODE_PAYLOAD_TOO_LARGE);
        // Not retryable: repeating the same bytes over the ceiling gets the same refusal, so a
        // client must size against the bound rather than retry past it.
        assert!(!envelope.error.is_retryable());
        assert_eq!(
            envelope
                .error
                .detail("limit_bytes")
                .and_then(serde_json::Value::as_u64),
            Some(crate::MAX_REQUEST_BODY_BYTES),
            "the golden body's `limit_bytes` must be MAX_REQUEST_BODY_BYTES exactly"
        );
        // And the message quotes the same number, so the prose cannot drift from the field the
        // client actually reads.
        assert!(
            envelope
                .error
                .message
                .contains(&crate::MAX_REQUEST_BODY_BYTES.to_string()),
            "the refusal message must quote the published ceiling: {}",
            envelope.error.message
        );
    }

    /// The cross-repo drift guard for the per-field text bound, and the check that makes its
    /// refusal actionable rather than merely informative.
    ///
    /// [`ERROR_FIELD_TOO_LONG`] is the refusal a poisoned queue actually meets, so two things are
    /// pinned: the bound it quotes is [`crate::MAX_TELEMETRY_TEXT_CHARS`] exactly — the literal
    /// `4000` in the constant cannot drift from the constant on its own — and the `details` carry
    /// the row `index` and `field` a caller needs to quarantine that one row and let the rest of
    /// the group drain.
    #[test]
    fn the_published_text_bound_matches_its_golden_body() {
        let envelope: ApiErrorEnvelope =
            serde_json::from_str(ERROR_FIELD_TOO_LONG).expect("decodes");
        assert_eq!(envelope.error.code, crate::ERROR_CODE_VALIDATION_FAILED);
        // Not retryable: the same row resubmitted gets the same refusal, so the only move is to
        // hold it back, never to hammer the endpoint with it again.
        assert!(!envelope.error.is_retryable());
        assert_eq!(
            envelope
                .error
                .detail("limit")
                .and_then(serde_json::Value::as_u64),
            Some(crate::MAX_TELEMETRY_TEXT_CHARS as u64),
            "the golden body's `limit` must be MAX_TELEMETRY_TEXT_CHARS exactly"
        );
        // The two keys a queue drain reads to find and quarantine the offending row.
        assert_eq!(
            envelope
                .error
                .detail("field")
                .and_then(serde_json::Value::as_str),
            Some("user_final")
        );
        assert_eq!(
            envelope
                .error
                .detail("index")
                .and_then(serde_json::Value::as_u64),
            Some(0)
        );
        assert!(
            envelope
                .error
                .message
                .contains(&crate::MAX_TELEMETRY_TEXT_CHARS.to_string()),
            "the refusal message must quote the published bound: {}",
            envelope.error.message
        );

        // And the bound it publishes is the one `telemetry_text_within_bound` enforces: a field of
        // exactly the bound fits, and the golden refusal is for one character past it.
        assert!(crate::telemetry_text_within_bound(
            &"x".repeat(crate::MAX_TELEMETRY_TEXT_CHARS)
        ));
        assert!(!crate::telemetry_text_within_bound(
            &"x".repeat(crate::MAX_TELEMETRY_TEXT_CHARS + 1)
        ));
    }

    /// The cross-repo drift guard for the metadata and label bounds.
    ///
    /// The literal `128` inside [`ERROR_TELEMETRY_METADATA_TOO_LONG`] is
    /// [`crate::MAX_TELEMETRY_METADATA_CHARS`], and the `message` is that violation's own
    /// `description` byte-for-byte — the same coupling
    /// `the_published_identity_bound_matches_its_golden_body` sets up for the identity bound, and
    /// for the same reason: a backend rendering the published rule and a client explaining it
    /// locally must never quote two sentences for one defect. The absence of `index` is asserted as
    /// deliberately as its presence is for a row.
    #[test]
    fn the_published_metadata_bounds_match_their_golden_bodies() {
        let envelope: ApiErrorEnvelope =
            serde_json::from_str(ERROR_TELEMETRY_METADATA_TOO_LONG).expect("decodes");
        assert_eq!(envelope.error.code, crate::ERROR_CODE_VALIDATION_FAILED);
        // Not retryable, and it must not become retryable: resubmitting the same build string gets
        // the same refusal, so a client that retried would spend its whole budget on a batch that
        // can only be fixed by rebuilding.
        assert!(!envelope.error.is_retryable());
        assert_eq!(
            envelope
                .error
                .detail("limit")
                .and_then(serde_json::Value::as_u64),
            Some(crate::MAX_TELEMETRY_METADATA_CHARS as u64),
            "the golden body's `limit` must be MAX_TELEMETRY_METADATA_CHARS exactly"
        );
        assert_eq!(
            envelope
                .error
                .detail("field")
                .and_then(serde_json::Value::as_str),
            Some(crate::TELEMETRY_FIELD_APP_VERSION)
        );
        assert_eq!(
            envelope.error.detail("index"),
            None,
            "batch metadata belongs to the whole batch; an `index` here would send a client to \
             quarantine a row that has nothing to do with the refusal"
        );

        // The published predicate renders exactly this body's `message` and `details`, so the two
        // can never disagree about what the rule says.
        let violation = crate::telemetry_field_violation(
            crate::TELEMETRY_FIELD_APP_VERSION,
            crate::MAX_TELEMETRY_METADATA_CHARS,
            &"v".repeat(crate::MAX_TELEMETRY_METADATA_CHARS + 1),
            None,
        )
        .expect("one character over the bound is refused");
        assert_eq!(violation.description(), envelope.error.message);
        assert_eq!(serde_json::to_value(violation.details()).unwrap(), {
            let mut details = envelope.error.details.clone().expect("details");
            details.as_object_mut().expect("object").remove("index");
            details
        });

        // And a walker built from a batch carrying only the offending metadata reports that same
        // single violation, which is what ties the golden body to the function a client calls.
        let batch = crate::TextDiffTelemetryBatch {
            anonymous_client_id: "anon-1".to_string(),
            app_version: "v".repeat(crate::MAX_TELEMETRY_METADATA_CHARS + 1),
            asr_model_version: "whisper-base".to_string(),
            llm_model_version: None,
            locale: "en-US".to_string(),
            content_domain: None,
            corrections: Vec::new(),
        };
        let found = crate::text_diff_metadata_violations(&batch);
        assert_eq!(found.len(), 1, "exactly one field is over the bound");
        assert_eq!(found[0].description(), envelope.error.message);

        // The label bound is published, quoted in no golden body yet, and enforced by the very same
        // predicate: inclusive at the bound, refused one character past it.
        assert!(
            crate::telemetry_field_violation(
                crate::TELEMETRY_FIELD_USER_LABEL,
                crate::MAX_TELEMETRY_LABEL_CHARS,
                &"l".repeat(crate::MAX_TELEMETRY_LABEL_CHARS),
                Some(0)
            )
            .is_none()
        );
        assert!(
            crate::telemetry_field_violation(
                crate::TELEMETRY_FIELD_USER_LABEL,
                crate::MAX_TELEMETRY_LABEL_CHARS,
                &"l".repeat(crate::MAX_TELEMETRY_LABEL_CHARS + 1),
                Some(0)
            )
            .is_some()
        );
    }

    /// The cross-repo drift guard for the anonymous identity bound: the literal `128` inside
    /// [`ERROR_ANONYMOUS_ID_TOO_LONG`] and the charset sentence inside
    /// [`ERROR_ANONYMOUS_ID_ILLEGAL_CHARACTER`] are the published rule's own words, so they are
    /// tied here to [`crate::MAX_ANONYMOUS_CLIENT_ID_CHARS`] and
    /// [`crate::anonymous_client_id_violation`]. A violation's `description` must equal the golden
    /// `message` byte-for-byte, and the ids the goldens describe must be the ones the predicate
    /// refuses — so a backend that moved its ceiling, or a client that renamed the rule, fails
    /// here and fails in `tinycut-cloud`'s parity suite at the same moment.
    #[test]
    fn the_published_identity_bound_matches_its_golden_body() {
        let too_long: ApiErrorEnvelope =
            serde_json::from_str(ERROR_ANONYMOUS_ID_TOO_LONG).expect("decodes");
        assert_eq!(too_long.error.code, crate::ERROR_CODE_VALIDATION_FAILED);
        // Not retryable: the same id presented again earns the same refusal, so the only move is
        // to repair the identity, never to hammer the endpoint with it.
        assert!(!too_long.error.is_retryable());
        assert_eq!(
            too_long.error.message,
            crate::AnonymousClientIdViolation::TooLong.description(),
            "the golden refusal must be the published bound's own description"
        );
        // The message quotes the bound itself, so the prose cannot drift from the constant the
        // client sizes against.
        assert!(
            too_long
                .error
                .message
                .contains(&crate::MAX_ANONYMOUS_CLIENT_ID_CHARS.to_string()),
            "the refusal message must quote the published bound: {}",
            too_long.error.message
        );

        let charset: ApiErrorEnvelope =
            serde_json::from_str(ERROR_ANONYMOUS_ID_ILLEGAL_CHARACTER).expect("decodes");
        assert_eq!(charset.error.code, crate::ERROR_CODE_VALIDATION_FAILED);
        assert!(!charset.error.is_retryable());
        assert_eq!(
            charset.error.message,
            crate::AnonymousClientIdViolation::IllegalCharacter.description()
        );

        // And the rule the goldens describe is the rule the predicate enforces: the ids the two
        // refusals name are refused by exactly that name, and the id shape the reference client
        // persists stays accepted.
        let oversized = "a".repeat(crate::MAX_ANONYMOUS_CLIENT_ID_CHARS + 1);
        assert_eq!(
            crate::anonymous_client_id_violation(&oversized),
            Some(crate::AnonymousClientIdViolation::TooLong)
        );
        assert_eq!(
            crate::anonymous_client_id_violation("user@example.com"),
            Some(crate::AnonymousClientIdViolation::IllegalCharacter)
        );
        assert_eq!(
            crate::anonymous_client_id_violation("5f2b1c9e-3a4d-4c8b-9f1a-2d7e6b5c4a3b"),
            None
        );
    }

    /// The cross-repo drift guard for the `shield_config` padding ceiling — the last Cloud Boost
    /// input the contract carried with no published bound.
    ///
    /// Three things are pinned together, because each alone is drift-able: the literal `30` in the
    /// golden body is [`crate::MAX_TEMPORAL_PADDING_FRAMES`] exactly; the refusal names its field
    /// under the published [`crate::SHIELD_FIELD_TEMPORAL_PADDING_FRAMES`] path rather than a
    /// re-typed one; and the config the golden refuses is precisely the one
    /// [`crate::shield_config_violation`] reports. A backend that moved its ceiling, or a client
    /// that renamed the field, fails here and fails in `tinycut-cloud`'s parity suite at the same
    /// moment.
    #[test]
    fn the_published_shield_padding_ceiling_matches_its_golden_body() {
        use crate::{ShieldConfig, ShieldConfigViolation};

        let envelope: ApiErrorEnvelope =
            serde_json::from_str(ERROR_SHIELD_TEMPORAL_PADDING_OVER_CEILING).expect("decodes");
        assert_eq!(envelope.error.code, crate::ERROR_CODE_VALIDATION_FAILED);
        // Not retryable: the same config resubmitted gets the same refusal, so the only move is to
        // fix the config, never to hammer the endpoint with it again.
        assert!(!envelope.error.is_retryable());
        assert_eq!(
            envelope
                .error
                .detail("field")
                .and_then(serde_json::Value::as_str),
            Some(SHIELD_FIELD_TEMPORAL_PADDING_FRAMES),
            "the refusal must name the field under the published wire path"
        );
        assert_eq!(
            envelope
                .error
                .detail("limit")
                .and_then(serde_json::Value::as_u64),
            Some(crate::MAX_TEMPORAL_PADDING_FRAMES as u64),
            "the golden body's `limit` must be MAX_TEMPORAL_PADDING_FRAMES exactly"
        );
        // The message is the violation's own description, so a client reading a refusal and a
        // client refusing locally say the same thing about the same bound.
        assert_eq!(
            envelope.error.message,
            ShieldConfigViolation::TemporalPaddingFrames.description()
        );

        // The refused config is the one the published rule refuses, and it is refused for exactly
        // this violation rather than for its (legal) spatial padding.
        let over = ShieldConfig {
            temporal_padding_frames: crate::MAX_TEMPORAL_PADDING_FRAMES + 1,
            ..ShieldConfig::default()
        };
        assert_eq!(
            crate::shield_config_violation(&over),
            Some(ShieldConfigViolation::TemporalPaddingFrames)
        );
        assert!(!crate::shield_config_within_bound(&over));
        // One frame under the ceiling is legal: the bound is a ceiling, never a floor.
        let at_ceiling = ShieldConfig {
            temporal_padding_frames: crate::MAX_TEMPORAL_PADDING_FRAMES,
            ..ShieldConfig::default()
        };
        assert!(crate::shield_config_within_bound(&at_ceiling));
        // And a config at the Studio's own zero padding is legal too — the contract publishes a
        // ceiling precisely so a deliberate zero is never refused.
        let tight = ShieldConfig {
            spatial_padding_ratio: 0.0,
            temporal_padding_frames: 0,
            ..ShieldConfig::default()
        };
        assert!(crate::shield_config_within_bound(&tight));

        // The spatial path is published under the same dotted convention, so a backend refusing it
        // and a client reporting it cannot drift apart on the name alone.
        assert_eq!(
            ShieldConfigViolation::SpatialPaddingRatio.field(),
            SHIELD_FIELD_SPATIAL_PADDING_RATIO
        );
        assert_eq!(
            ShieldConfigViolation::NoDetectorEnabled.field(),
            crate::SHIELD_FIELD_DETECTORS
        );
        assert_eq!(SHIELD_DETAIL_NO_DETECTOR, "no_detector_enabled");
    }

    /// The cross-repo drift guard for the `no_detector_enabled` refusal — the privacy-critical case
    /// where a `detect_privacy` job switches every detector off. It is pinned byte-for-byte here and,
    /// after the next `cargo update`, in `tinycut-cloud`'s parity suite, so a re-worded message, a
    /// renamed `field`, or a changed `reason` breaks both repos at the same moment instead of
    /// drifting silently behind two locally-agreeing literals.
    #[test]
    fn the_published_no_detector_refusal_matches_its_golden_body() {
        use crate::ShieldConfig;

        let envelope: ApiErrorEnvelope =
            serde_json::from_str(ERROR_SHIELD_NO_DETECTOR).expect("decodes");
        assert_eq!(envelope.error.code, crate::ERROR_CODE_VALIDATION_FAILED);
        // Not retryable: resubmitting the same all-off config gets the same refusal.
        assert!(!envelope.error.is_retryable());
        assert_eq!(
            envelope
                .error
                .detail("field")
                .and_then(serde_json::Value::as_str),
            Some(crate::SHIELD_FIELD_DETECTORS),
            "the refusal must name the field under the published wire path"
        );
        assert_eq!(
            envelope
                .error
                .detail("reason")
                .and_then(serde_json::Value::as_str),
            Some(SHIELD_DETAIL_NO_DETECTOR),
            "the refusal must carry the published reason a client branches on"
        );
        // A padding bound has no place here: the all-off refusal names a reason, not a limit, which
        // is exactly what separates it from the two padding goldens.
        assert!(envelope.error.detail("limit").is_none());
        // The message is the violation's own description, so a client reading a refusal and a client
        // refusing locally say the same thing about the same config.
        assert_eq!(
            envelope.error.message,
            crate::ShieldConfigViolation::NoDetectorEnabled.description()
        );

        // The all-off config is the one the client's pre-flight refuses, and it is refused on the
        // detector ground alone: it trips no padding bound, which is why it needs its own golden body
        // rather than riding one of the padding refusals.
        let all_off = ShieldConfig {
            detect_plates: false,
            detect_faces: false,
            detect_screen_pii: false,
            detect_qr: false,
            ..ShieldConfig::default()
        };
        assert!(crate::shield_config_detects_nothing(&all_off));
        assert!(
            crate::shield_config_violation(&all_off).is_none(),
            "the all-off config must not be a padding-bound violation; the refusal is the detector ground"
        );
        // Switching any one detector back on clears the refusal ground.
        let one_on = ShieldConfig {
            detect_faces: true,
            ..ShieldConfig::default()
        };
        assert!(!crate::shield_config_detects_nothing(&one_on));
    }

    /// The cross-repo drift guard for the spatial-padding refusal — the third `shield_config` bound,
    /// and the only one whose `details` carry a float. Pinned byte-for-byte here and, after the next
    /// `cargo update`, in `tinycut-cloud`'s parity suite, so the `limit`/`value` floats, the `field`
    /// path, and the message cannot drift apart between the two repos.
    #[test]
    fn the_published_spatial_padding_refusal_matches_its_golden_body() {
        use crate::{ShieldConfig, ShieldConfigViolation};

        let envelope: ApiErrorEnvelope =
            serde_json::from_str(ERROR_SHIELD_SPATIAL_PADDING_OVER_CEILING).expect("decodes");
        assert_eq!(envelope.error.code, crate::ERROR_CODE_VALIDATION_FAILED);
        assert!(!envelope.error.is_retryable());
        assert_eq!(
            envelope
                .error
                .detail("field")
                .and_then(serde_json::Value::as_str),
            Some(SHIELD_FIELD_SPATIAL_PADDING_RATIO),
            "the refusal must name the field under the published wire path"
        );
        // The `limit` is the published ceiling exactly, and the `value` is the offending ratio. Both
        // are floats on the wire, so they are read back as f64 and compared to the published bound.
        assert_eq!(
            envelope
                .error
                .detail("limit")
                .and_then(serde_json::Value::as_f64),
            Some(f64::from(crate::MAX_SPATIAL_PADDING_RATIO)),
            "the golden body's `limit` must be MAX_SPATIAL_PADDING_RATIO exactly"
        );
        assert!(
            envelope
                .error
                .detail("value")
                .and_then(serde_json::Value::as_f64)
                .is_some(),
            "the refusal must carry the offending `value` beside the `limit`"
        );
        assert_eq!(
            envelope.error.message,
            ShieldConfigViolation::SpatialPaddingRatio.description()
        );

        // The refused config is the one the published rule refuses, for exactly this violation.
        let negative = ShieldConfig {
            spatial_padding_ratio: -1.0,
            ..ShieldConfig::default()
        };
        assert_eq!(
            crate::shield_config_violation(&negative),
            Some(ShieldConfigViolation::SpatialPaddingRatio)
        );
        assert!(!crate::shield_config_within_bound(&negative));
        // A ratio just over the ceiling is refused too.
        let over = ShieldConfig {
            spatial_padding_ratio: crate::MAX_SPATIAL_PADDING_RATIO * 1.5,
            ..ShieldConfig::default()
        };
        assert!(!crate::shield_config_within_bound(&over));
        // A deliberate zero is legal — the bound is a ceiling, never a floor — so the absent floor in
        // the golden is by design, and a non-finite ratio is refused.
        let zero = ShieldConfig {
            spatial_padding_ratio: 0.0,
            ..ShieldConfig::default()
        };
        assert!(crate::shield_config_within_bound(&zero));
        let nan = ShieldConfig {
            spatial_padding_ratio: f32::NAN,
            ..ShieldConfig::default()
        };
        assert!(!crate::shield_config_within_bound(&nan));
    }

    /// The cross-repo drift guard for the model-release URL refusal — the one golden answered to an
    /// operator at the door that *writes* a URL rather than to a client mid-session.
    ///
    /// Everything a refusal here publishes comes from the published rule rather than from prose this
    /// module retyped: `details.field` is [`MODEL_FIELD_DOWNLOAD_URL`], `details.reason` is that
    /// violation's own [`ModelArtifactUrlViolation::reason`], and the `message` is its
    /// [`ModelArtifactUrlViolation::description`]. Pinned byte-for-byte here and, after the next
    /// `cargo update`, against the live registry refusal in `tinycut-cloud`, so a backend that
    /// reported the column name instead of the wire field — the two-spellings-of-one-problem
    /// failure — fails both repos at the same moment.
    #[test]
    fn the_published_model_url_refusal_matches_its_golden_body() {
        use crate::{
            ModelArtifactUrlViolation, is_safe_model_download_url, model_artifact_url_violation,
        };

        let envelope: ApiErrorEnvelope =
            serde_json::from_str(ERROR_MODEL_DOWNLOAD_URL_UNSAFE).expect("decodes");
        assert_eq!(envelope.error.code, crate::ERROR_CODE_VALIDATION_FAILED);
        // Not retryable: resubmitting the same URL gets the same refusal, and nothing was stored.
        assert!(!envelope.error.is_retryable());
        assert_eq!(
            envelope
                .error
                .detail("field")
                .and_then(serde_json::Value::as_str),
            Some(MODEL_FIELD_DOWNLOAD_URL),
            "the refusal must name the field a client refuses on, not a backend's own column"
        );
        assert_eq!(
            envelope
                .error
                .detail("reason")
                .and_then(serde_json::Value::as_str),
            Some(ModelArtifactUrlViolation::Userinfo.reason()),
            "the refusal must carry the published reason an alert rule can key on"
        );
        // A URL rule breaks no numeric bound, so a `limit` has no place here — the same separation
        // that keeps this golden distinct from the padding refusals.
        assert!(envelope.error.detail("limit").is_none());
        assert_eq!(
            envelope.error.message,
            ModelArtifactUrlViolation::Userinfo.description()
        );

        // The refused URL really is the one the published rule names for that violation, and the
        // boolean face agrees — the two faces are one predicate, so they cannot disagree.
        let smuggled = "https://user:pass@models.tinycut.app/asr/v1/model.gguf";
        assert_eq!(
            model_artifact_url_violation(smuggled),
            Some(ModelArtifactUrlViolation::Userinfo)
        );
        assert!(!is_safe_model_download_url(smuggled));
        // Userinfo is refused on **every** scheme, not only https, or a private look-alike rule that
        // checked the scheme first would wave a credentialed `http://` URL through.
        assert_eq!(
            model_artifact_url_violation("http://user:pass@127.0.0.1:8080/asr/v1/model.gguf"),
            Some(ModelArtifactUrlViolation::Userinfo)
        );

        // The other direction, which a stricter-than-contract rule gets wrong: `http://` to a
        // loopback host is legal, so a developer's local model server must never earn this refusal.
        assert!(is_safe_model_download_url(
            "http://127.0.0.1:8080/asr/v1/model.gguf"
        ));
        assert!(is_safe_model_download_url(
            "https://models.tinycut.app/asr/v1/model.gguf"
        ));

        // The fetch-side door refuses the whole manifest over this one artifact, which is exactly why
        // the write-side door must report it under the same field name rather than its own.
        let mut manifest = crate::default_model_manifest(0);
        manifest.models[0].download_url = smuggled.to_string();
        assert!(crate::validate_model_manifest(&manifest).is_err());
    }

    /// Every published violation owns a distinct, non-empty wire `reason`, and every one reports the
    /// one published `field`.
    ///
    /// [`ModelArtifactUrlViolation::reason`] identifiers are wire contract: a backend puts one in
    /// `details.reason` and an operator's alert rule keys on it, so a variant added without one — or
    /// with a reason copy-pasted from its neighbour — would ship a refusal two different problems
    /// cannot be told apart in. Enumerated from [`ModelArtifactUrlViolation::ALL`] so a new variant
    /// cannot skip the check.
    #[test]
    fn every_published_url_violation_has_its_own_wire_reason() {
        let mut reasons: Vec<&str> = Vec::new();
        for violation in crate::ModelArtifactUrlViolation::ALL {
            assert_eq!(
                violation.field(),
                MODEL_FIELD_DOWNLOAD_URL,
                "{:?} must report the published wire field",
                violation
            );
            let reason = violation.reason();
            assert!(
                !reason.is_empty() && reason.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "{:?} reason {reason:?} is not a stable snake_case identifier",
                violation
            );
            assert!(
                !reasons.contains(&reason),
                "{:?} reuses the reason {reason:?}; two problems must not share an identifier",
                violation
            );
            // Every variant is reachable from the predicate, and every one is unsafe: `reason()`
            // describes a refusal, so `is_safe_model_download_url` must agree it is one.
            let some_url = match violation {
                crate::ModelArtifactUrlViolation::Empty => "   ".to_string(),
                crate::ModelArtifactUrlViolation::Whitespace => {
                    // A terminal escape smuggled into the host: `is_control`, not `is_whitespace`,
                    // which is why the rule checks both.
                    "https://models.tinycut.app/asr/\u{1b}v1/model.gguf".to_string()
                }
                crate::ModelArtifactUrlViolation::MissingScheme => {
                    "models.tinycut.app/asr/v1/model.gguf".to_string()
                }
                crate::ModelArtifactUrlViolation::Userinfo => {
                    "https://user:pass@models.tinycut.app/asr/v1/model.gguf".to_string()
                }
                crate::ModelArtifactUrlViolation::MissingHost => "https://".to_string(),
                crate::ModelArtifactUrlViolation::SchemeNotAllowed => {
                    "ftp://models.tinycut.app/asr/v1/model.gguf".to_string()
                }
                crate::ModelArtifactUrlViolation::InsecureHttpHost => {
                    "http://models.tinycut.app/asr/v1/model.gguf".to_string()
                }
            };
            assert_eq!(
                crate::model_artifact_url_violation(&some_url),
                Some(violation),
                "{some_url} must reach {:?}",
                violation
            );
            assert!(!crate::is_safe_model_download_url(&some_url));
            reasons.push(reason);
        }
        assert_eq!(
            reasons.len(),
            crate::ModelArtifactUrlViolation::ALL.len(),
            "every variant must be enumerated"
        );
    }

    /// Builds a handshake that breaks exactly one published floor rule, so each golden body below
    /// can be produced by the published predicate rather than typed by hand.
    fn well_formed_cloud_boost_request() -> crate::CreateCloudBoostJobRequest {
        use crate::CloudBoostTaskKind;
        crate::CreateCloudBoostJobRequest {
            task: CloudBoostTaskKind::Transcribe,
            locale: "en-US".to_string(),
            media_duration_ms: 600_000,
            proxy_content_type: "audio/ogg".to_string(),
            proxy_size_bytes: 3_600_000,
            glossary_terms: vec!["TinyCut".to_string()],
            shield_config: None,
        }
    }

    /// The published floor rule renders **exactly** the pinned body for every variant.
    ///
    /// This is the cross-repo guarantee the golden module exists for: `tinycut-cloud` asserts its
    /// live `400` equals these constants byte-for-byte, and this test asserts the published
    /// predicate's own `message` + `details` produce them. A backend that re-worded a message, a
    /// renamed `details` key, or a new variant nobody pinned fails here *and* in the cloud's
    /// parity suite at once.
    #[test]
    fn cloud_boost_floor_refusals_are_exactly_what_the_published_rule_renders() {
        use crate::{
            CloudBoostRequestViolation, ERROR_CODE_VALIDATION_FAILED, cloud_boost_request_violation,
        };

        let cases: [(
            crate::CreateCloudBoostJobRequest,
            CloudBoostRequestViolation,
            &str,
        ); 5] = [
            (
                crate::CreateCloudBoostJobRequest {
                    locale: "   ".to_string(),
                    ..well_formed_cloud_boost_request()
                },
                CloudBoostRequestViolation::BlankLocale,
                ERROR_CLOUD_BOOST_LOCALE_BLANK,
            ),
            (
                crate::CreateCloudBoostJobRequest {
                    media_duration_ms: 0,
                    ..well_formed_cloud_boost_request()
                },
                CloudBoostRequestViolation::ZeroMediaDuration,
                ERROR_CLOUD_BOOST_MEDIA_DURATION_ZERO,
            ),
            (
                crate::CreateCloudBoostJobRequest {
                    proxy_size_bytes: 0,
                    ..well_formed_cloud_boost_request()
                },
                CloudBoostRequestViolation::ZeroProxySize,
                ERROR_CLOUD_BOOST_PROXY_SIZE_ZERO,
            ),
            (
                crate::CreateCloudBoostJobRequest {
                    proxy_content_type: "\t".to_string(),
                    ..well_formed_cloud_boost_request()
                },
                CloudBoostRequestViolation::BlankProxyContentType,
                ERROR_CLOUD_BOOST_PROXY_CONTENT_TYPE_BLANK,
            ),
            (
                crate::CreateCloudBoostJobRequest {
                    glossary_terms: vec!["TinyCut".to_string(), " ".to_string()],
                    ..well_formed_cloud_boost_request()
                },
                CloudBoostRequestViolation::BlankGlossaryTerm(1),
                ERROR_CLOUD_BOOST_GLOSSARY_TERM_BLANK,
            ),
        ];

        for (request, expected, golden) in cases {
            use crate::ApiErrorBody;
            // The predicate must reach the variant the golden body documents...
            assert_eq!(
                cloud_boost_request_violation(&request),
                Some(expected),
                "{} must be refused as {:?}",
                request.locale,
                expected
            );
            // ...and the variant must render the golden body byte-for-byte through the published
            // envelope, which is the shape a client decodes and a backend is checked against.
            let envelope = ApiErrorEnvelope {
                error: ApiErrorBody {
                    code: ERROR_CODE_VALIDATION_FAILED.to_string(),
                    message: expected.description().to_string(),
                    details: Some(expected.details()),
                },
            };
            assert_eq!(
                serde_json::to_string(&envelope).expect("encodes"),
                golden,
                "{:?} must render as the pinned golden body",
                expected
            );
            assert!(!envelope.error.is_retryable());
            assert_eq!(
                envelope
                    .error
                    .detail("field")
                    .and_then(serde_json::Value::as_str),
                Some(expected.field()),
                "{:?} must name its own wire field in details.field",
                expected
            );
        }
    }

    /// The wire field names the refusals quote are the published constants, not restated literals.
    ///
    /// A backend reporting `r2_download_url` beside a manifest path reporting
    /// `models[].download_url` leaves an operator and a client pointing at two spellings of one
    /// defect; the same trap applies to the five handshake fields.
    #[test]
    fn cloud_boost_floor_field_names_come_from_the_published_constants() {
        use crate::{
            CLOUD_BOOST_FIELD_GLOSSARY_TERMS, CLOUD_BOOST_FIELD_LOCALE,
            CLOUD_BOOST_FIELD_MEDIA_DURATION_MS, CLOUD_BOOST_FIELD_PROXY_CONTENT_TYPE,
            CLOUD_BOOST_FIELD_PROXY_SIZE_BYTES, CloudBoostRequestViolation,
        };

        for (violation, field) in [
            (
                CloudBoostRequestViolation::BlankLocale,
                CLOUD_BOOST_FIELD_LOCALE,
            ),
            (
                CloudBoostRequestViolation::ZeroMediaDuration,
                CLOUD_BOOST_FIELD_MEDIA_DURATION_MS,
            ),
            (
                CloudBoostRequestViolation::ZeroProxySize,
                CLOUD_BOOST_FIELD_PROXY_SIZE_BYTES,
            ),
            (
                CloudBoostRequestViolation::BlankProxyContentType,
                CLOUD_BOOST_FIELD_PROXY_CONTENT_TYPE,
            ),
            (
                CloudBoostRequestViolation::BlankGlossaryTerm(0),
                CLOUD_BOOST_FIELD_GLOSSARY_TERMS,
            ),
        ] {
            assert_eq!(violation.field(), field);
            assert_eq!(
                violation
                    .details()
                    .get("field")
                    .and_then(serde_json::Value::as_str),
                Some(field),
                "{violation:?} must name {field} in its details"
            );
        }

        // The indexed refusal is the only one that carries a position, and it carries the one the
        // caller passed rather than a constant.
        let indexed = CloudBoostRequestViolation::BlankGlossaryTerm(4);
        assert_eq!(indexed.details().get("index"), Some(&serde_json::json!(4)));
        assert!(
            CloudBoostRequestViolation::BlankLocale
                .details()
                .get("index")
                .is_none()
        );

        // Every variant owns a distinct `reason`, so an alert rule can group on them.
        let reasons = [
            CloudBoostRequestViolation::BlankLocale,
            CloudBoostRequestViolation::ZeroMediaDuration,
            CloudBoostRequestViolation::ZeroProxySize,
            CloudBoostRequestViolation::BlankProxyContentType,
            CloudBoostRequestViolation::BlankGlossaryTerm(0),
        ]
        .iter()
        .map(|violation| violation.reason())
        .collect::<Vec<_>>();
        let mut unique = reasons.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(
            unique.len(),
            reasons.len(),
            "every floor violation must own a distinct reason: {reasons:?}"
        );
    }

    /// A well-formed handshake breaks no published floor, so the pre-flight waves it through.
    #[test]
    fn a_well_formed_handshake_breaks_no_published_floor() {
        use crate::{cloud_boost_request_violation, cloud_boost_request_within_bound};

        let request = well_formed_cloud_boost_request();
        assert_eq!(cloud_boost_request_violation(&request), None);
        assert!(cloud_boost_request_within_bound(&request));

        // The ceilings are a separate published half: this predicate must not start judging them,
        // or a client would double-refuse and the two halves could disagree about which comes first.
        let at_the_ceilings = crate::CreateCloudBoostJobRequest {
            media_duration_ms: crate::MAX_MEDIA_DURATION_MS,
            proxy_size_bytes: crate::MAX_PROXY_BYTES,
            glossary_terms: vec![
                "x".repeat(crate::MAX_GLOSSARY_TERM_CHARS);
                crate::MAX_GLOSSARY_TERMS
            ],
            ..well_formed_cloud_boost_request()
        };
        assert_eq!(
            cloud_boost_request_violation(&at_the_ceilings),
            None,
            "a request exactly at every ceiling is legal as far as the floor rule goes"
        );
    }

    /// Each half of the published stamp rule renders **exactly** its golden body, so a backend that
    /// builds its `validation_failed` envelope out of [`TelemetryStampViolation`] reproduces the
    /// published bytes without quoting a message of its own.
    #[test]
    fn the_telemetry_stamp_rule_matches_its_golden_bodies() {
        use crate::{
            ApiErrorBody, ApiErrorEnvelope, ERROR_CODE_VALIDATION_FAILED,
            TELEMETRY_FIELD_CREATED_AT_UNIX, telemetry_stamp_violation,
        };

        let now = 1_700_000_000_u64;
        // One second outside the window on each side. `0` is deliberately not among them: it is the
        // unstamped marker, and `the_unstamped_stamp_is_not_a_stamp_violation` pins that.
        let too_old = telemetry_stamp_violation(now - crate::CLOCK_SKEW_TOLERANCE_SECS - 1, now);
        let too_far = telemetry_stamp_violation(now + crate::CLOCK_SKEW_TOLERANCE_SECS + 1, now);

        for (violation, golden) in [
            (too_old, ERROR_TEXT_DIFF_STAMP_TOO_OLD),
            (too_far, ERROR_TEXT_DIFF_STAMP_TOO_FAR_IN_FUTURE),
        ] {
            let violation = violation
                .unwrap_or_else(|| panic!("a stamp outside the window must be a violation"));
            let envelope = ApiErrorEnvelope {
                error: ApiErrorBody {
                    code: ERROR_CODE_VALIDATION_FAILED.to_string(),
                    message: violation.description().to_string(),
                    details: Some(violation.details(Some(0))),
                },
            };
            let rendered = serde_json::to_string(&envelope).expect("serializes");
            assert_eq!(
                rendered,
                golden,
                "the published rule must render the published bytes for {}",
                violation.reason()
            );

            // Decoding the golden back gives the same rule: the constant is a contract, not just a
            // literal, so it must survive the round trip both sides read it in.
            let parsed: ApiErrorEnvelope =
                serde_json::from_str(golden).expect("the golden body decodes");
            assert!(
                !parsed.error.is_retryable(),
                "a wrong clock does not heal on retry"
            );
            assert_eq!(
                parsed
                    .error
                    .detail("field")
                    .and_then(serde_json::Value::as_str),
                Some(TELEMETRY_FIELD_CREATED_AT_UNIX),
                "the refusal must name the field the published constant names"
            );
            assert_eq!(
                parsed
                    .error
                    .detail("index")
                    .and_then(serde_json::Value::as_u64),
                Some(0)
            );
        }
    }

    /// The published opaque-handle rule renders **exactly** its golden body, so a backend that
    /// builds its `validation_failed` envelope out of [`crate::AudioClipRefViolation`] reproduces
    /// the published bytes without quoting a message of its own — and the handles the contract
    /// itself ships (`clip://…`, `r2://…`) stay legal, because the rule refuses URLs, not schemes.
    #[test]
    fn the_audio_clip_ref_rule_matches_its_golden_body() {
        use crate::{
            ApiErrorBody, ApiErrorEnvelope, ERROR_CODE_VALIDATION_FAILED,
            TELEMETRY_FIELD_AUDIO_CLIP_REF, audio_clip_ref_violation,
        };

        // Every URL shape the rule names, in the casing a hand-edited row actually carries.
        for reference in [
            "http://evil.example/clip.opus",
            "https://evil.example/clip.opus",
            "HTTP://EVIL.EXAMPLE/clip.opus",
            "hTTps://mixed.example/clip.opus",
        ] {
            let violation = audio_clip_ref_violation(reference)
                .unwrap_or_else(|| panic!("{reference} must be refused"));
            let envelope = ApiErrorEnvelope {
                error: ApiErrorBody {
                    code: ERROR_CODE_VALIDATION_FAILED.to_string(),
                    message: violation.description().to_string(),
                    details: Some(violation.details(Some(0))),
                },
            };
            let rendered = serde_json::to_string(&envelope).expect("serializes");
            assert_eq!(
                rendered,
                ERROR_AUDIO_CLIP_REF_URL,
                "the published rule must render the published bytes for {reference}"
            );
        }

        // Opaque handles of any other shape are legal at any length under the size bound: the
        // handle format is the client's business, and the two schemes the contract itself ships
        // must never earn this body.
        for reference in [
            "clip://abc",
            "r2://clips/1",
            "local-clip-42",
            "",
            "not http://evil.example",
            " clip://leading-space",
        ] {
            assert_eq!(
                audio_clip_ref_violation(reference),
                None,
                "{reference} is an opaque handle, not a URL"
            );
        }

        // Decoding the golden back gives the same rule: the constant is a contract, not just a
        // literal, so it must survive the round trip both sides read it in.
        let parsed: ApiErrorEnvelope =
            serde_json::from_str(ERROR_AUDIO_CLIP_REF_URL).expect("the golden body decodes");
        assert!(
            !parsed.error.is_retryable(),
            "a URL handle does not heal on retry"
        );
        assert_eq!(
            parsed
                .error
                .detail("field")
                .and_then(serde_json::Value::as_str),
            Some(TELEMETRY_FIELD_AUDIO_CLIP_REF),
            "the refusal must name the field the published constant names"
        );
        assert_eq!(
            parsed
                .error
                .detail("index")
                .and_then(serde_json::Value::as_u64),
            Some(0)
        );
        assert_eq!(
            parsed.error.message,
            crate::AudioClipRefViolation::UrlHandle.description()
        );
    }

    /// A row whose `audio_clip_ref` is a URL is refused by [`crate::text_diff_unsendable_rows`],
    /// so a drain holds it back instead of sending a batch the server will refuse wholesale — the
    /// whole point of publishing the rule next to the size and non-empty rules it joins.
    #[test]
    fn a_url_shaped_clip_ref_makes_its_row_unsendable() {
        use crate::{EditDiff, EditType, TextDiffTelemetryBatch, text_diff_unsendable_rows};

        let row = |audio_clip_ref: Option<String>| EditDiff {
            raw_asr: "xin chào".into(),
            llm_draft: None,
            user_final: "xin chao".into(),
            edit_type: EditType::Rewrite,
            audio_clip_ref,
            created_at_unix: 0,
        };
        let batch = |corrections: Vec<EditDiff>| TextDiffTelemetryBatch {
            anonymous_client_id: "anon-1".into(),
            app_version: "1.2.3".into(),
            asr_model_version: "whisper-large-v3".into(),
            llm_model_version: None,
            locale: "vi".into(),
            content_domain: None,
            corrections,
        };

        // The two shapes the rule refuses, plus the uppercase spelling a hand-edited row carries.
        for reference in ["http://evil.example/a.opus", "HTTPS://evil.example/b.opus"] {
            let held = text_diff_unsendable_rows(&batch(vec![row(Some(reference.into()))]));
            assert_eq!(held, vec![0], "{reference} must hold its row back");
        }

        // A healthy row next to a URL row holds back exactly the URL row: the pre-check is
        // per-row, so the flush group keeps every row the server would accept.
        let mixed = text_diff_unsendable_rows(&batch(vec![
            row(Some("clip://abc".into())),
            row(Some("https://evil.example/a.opus".into())),
            row(None),
        ]));
        assert_eq!(mixed, vec![1]);
    }

    /// Every violation owns a distinct stable `reason`, and `details()` omits `index` when the
    /// caller has no row to point at.
    #[test]
    fn telemetry_stamp_violations_are_named_and_addressable() {
        use crate::{TELEMETRY_FIELD_CREATED_AT_UNIX, TelemetryStampViolation};

        let reasons: Vec<&str> = TelemetryStampViolation::ALL
            .iter()
            .map(|v| v.reason())
            .collect();
        let unique: std::collections::HashSet<&&str> = reasons.iter().collect();
        assert_eq!(
            unique.len(),
            reasons.len(),
            "every stamp violation must own a distinct reason: {reasons:?}"
        );
        assert!(
            TelemetryStampViolation::ALL
                .iter()
                .all(|v| v.field() == TELEMETRY_FIELD_CREATED_AT_UNIX),
            "both halves of the rule are the same wire field"
        );

        let batch_wide = TelemetryStampViolation::TooOld.details(None);
        assert!(
            batch_wide.get("index").is_none(),
            "a details object must not claim a row the caller never named: {batch_wide}"
        );
        let per_row = TelemetryStampViolation::TooFarInFuture.details(Some(3));
        assert_eq!(per_row["index"], serde_json::json!(3));
        assert_eq!(
            per_row["field"],
            serde_json::json!(TELEMETRY_FIELD_CREATED_AT_UNIX)
        );
    }

    /// A stamp of `0` means *unstamped*, not *wrong* — the one asymmetry between the two correction
    /// rows, and the whole reason the field is optional on the wire.
    ///
    /// If this ever starts returning a violation, every already-deployed client's text-diff queue
    /// stops syncing the moment a backend upgrades: those rows carry no `created_at_unix` key at all
    /// and decode to `0` by `#[serde(default)]`.
    #[test]
    fn the_unstamped_stamp_is_not_a_stamp_violation() {
        use crate::{
            Uuid, label_correction_unsendable_rows, telemetry_stamp_violation,
            telemetry_timestamp_within_bound,
        };

        let now = 1_700_000_000_u64;
        assert_eq!(
            telemetry_stamp_violation(0, now),
            None,
            "an unstamped row is legal, so an old client's queue keeps draining"
        );
        // The boolean predicate stays the stricter of the two on purpose: `0` is *not* "inside the
        // window", it is "no stamp", and only `telemetry_stamp_violation` gets to call it fine.
        assert!(!telemetry_timestamp_within_bound(0, now));
        assert!(telemetry_timestamp_within_bound(now, now));

        // A `LabelCorrectionFeedback` has always been required to stamp, so its unsendable-row
        // pre-check refuses `0` while a text diff's does not.
        let unstamped_label = crate::LabelCorrectionFeedback {
            id: Uuid::nil(),
            feature: crate::FeatureArea::Subtitles,
            correction: crate::CorrectionKind::TextFix,
            machine_label: None,
            user_label: None,
            machine_text: Some("machine".into()),
            user_text: Some("user".into()),
            machine_bbox: None,
            user_bbox: None,
            machine_start_ms: None,
            machine_end_ms: None,
            user_start_ms: None,
            user_end_ms: None,
            model_version: None,
            machine_confidence: None,
            locale: "vi".into(),
            content_domain: None,
            created_at_unix: 0,
        };
        let batch = crate::LabelCorrectionTelemetryBatch {
            anonymous_client_id: "anon".into(),
            app_version: "0.1.0".into(),
            locale: "vi".into(),
            content_domain: None,
            corrections: vec![unstamped_label],
        };
        assert_eq!(
            label_correction_unsendable_rows(&batch, now),
            vec![0],
            "a label correction with no stamp is still refused"
        );
    }

    /// The window's edges are inclusive, and the two sides of it are judged against the same
    /// instant — a row can never be both `TooOld` and `TooFarInFuture`.
    #[test]
    fn the_stamp_window_edges_are_inclusive_and_exclusive_one_second_out() {
        use crate::{TelemetryStampViolation, telemetry_stamp_violation};

        let now = 1_700_000_000_u64;
        let tolerance = crate::CLOCK_SKEW_TOLERANCE_SECS;
        for stamp in [now - tolerance, now, now + tolerance] {
            assert_eq!(
                telemetry_stamp_violation(stamp, now),
                None,
                "a stamp exactly {tolerance}s from now is inside the window"
            );
        }
        assert_eq!(
            telemetry_stamp_violation(now - tolerance - 1, now),
            Some(TelemetryStampViolation::TooOld)
        );
        assert_eq!(
            telemetry_stamp_violation(now + tolerance + 1, now),
            Some(TelemetryStampViolation::TooFarInFuture)
        );
    }

    /// The backward-compatibility core of the change: a batch from an **already-deployed** client —
    /// one whose JSON has no `created_at_unix` key anywhere — still decodes, still drains, and the
    /// rows it decodes to stay legal under the rule the same backend now enforces.
    #[test]
    fn a_batch_without_the_stamp_key_still_decodes_and_stays_sendable() {
        use crate::{EditDiff, telemetry_stamp_violation, text_diff_unsendable_rows};

        // Exactly what a pre-stamp client posts: the five fields it knows about, no stamp.
        let legacy_body = r#"[
            {"raw_asr":"xin chào","llm_draft":"xin chào","user_final":"xin chào.","edit_type":"punctuation"}
        ]"#;
        let diffs: Vec<EditDiff> = serde_json::from_str(legacy_body).expect("an old batch decodes");
        assert_eq!(diffs.len(), 1);
        assert_eq!(
            diffs[0].created_at_unix, 0,
            "an absent key must default to the unstamped marker, not fail the batch"
        );

        let batch = crate::TextDiffTelemetryBatch {
            anonymous_client_id: "anon".into(),
            app_version: "0.1.0".into(),
            asr_model_version: "asr-v1".into(),
            llm_model_version: None,
            locale: "vi".into(),
            content_domain: None,
            corrections: diffs.clone(),
        };
        let now = 1_700_000_000_u64;
        assert!(
            text_diff_unsendable_rows(&batch).is_empty(),
            "an old client's queue must keep draining after the upgrade"
        );
        assert_eq!(
            telemetry_stamp_violation(diffs[0].created_at_unix, now),
            None,
            "and the rule the backend enforces must agree with that"
        );
    }

    /// A stamped row survives a wire round trip byte-for-byte, so the stamp a device took at edit
    /// time is the stamp the backend stores rather than one it invented at ingest.
    #[test]
    fn an_edit_diff_stamp_survives_a_wire_round_trip() {
        use crate::{EditDiff, EditType};

        let diff = EditDiff {
            raw_asr: "tôi về nhà".into(),
            llm_draft: Some("tôi về nhà".into()),
            user_final: "tôi về nhà.".into(),
            edit_type: EditType::Punctuation,
            audio_clip_ref: None,
            created_at_unix: 1_700_000_000,
        };
        let wire = serde_json::to_value(&diff).expect("serializes");
        assert_eq!(
            wire["created_at_unix"],
            serde_json::json!(1_700_000_000_u64),
            "the stamp must be on the wire under the published field name"
        );
        assert_eq!(
            serde_json::from_value::<EditDiff>(wire).expect("round trips"),
            diff
        );
    }

    /// The wire field set of an `EditDiff` row, pinned exactly: the five fields that were already
    /// published plus the one this change adds. A rename or a removal breaks here rather than
    /// quietly breaking every already-deployed client, which is the failure an "additive only"
    /// promise has to be able to actually detect.
    #[test]
    fn the_edit_diff_wire_shape_is_additive() {
        use crate::{EditDiff, EditType};

        let diff = EditDiff {
            raw_asr: "a".into(),
            llm_draft: None,
            user_final: "b".into(),
            edit_type: EditType::WordFix,
            audio_clip_ref: Some("r2://clips/1".into()),
            created_at_unix: 1_700_000_000,
        };
        let wire = serde_json::to_value(&diff).expect("serializes");
        let object = wire.as_object().expect("an object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "audio_clip_ref",
                "created_at_unix",
                "edit_type",
                "llm_draft",
                "raw_asr",
                "user_final",
            ],
            "the published row is the five existing fields plus `created_at_unix`, and nothing else"
        );
        // Every pre-existing field keeps its spelling and its type, `llm_draft` included: an
        // `Option` still serializes as `null` rather than vanishing, so a strict older reader sees
        // exactly the shape it was written against.
        assert_eq!(object["llm_draft"], serde_json::Value::Null);
        assert_eq!(object["audio_clip_ref"], serde_json::json!("r2://clips/1"));
        assert_eq!(object["edit_type"], serde_json::json!("word_fix"));
    }
}
