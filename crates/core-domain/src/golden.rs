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
//! envelope, and the SSE progress frame — are instead pinned by *typed* round-trip tests in
//! [`crate::protocol`], which assert the key set and the decode-into-the-published-DTO rather than
//! one frozen example. Freezing one of those as a literal would only ever test against a `job_id`
//! no real server would emit.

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
pub const TELEMETRY_ERASURE_RECEIPT: &str = r#"{"erased":true,"records_deleted":2,"objects_purged":0}"#;

/// `DELETE /v1/telemetry/me` — the `200 OK` receipt for an idempotent repeat that removed nothing.
///
/// A second erasure for the same identity succeeds with this shape rather than `404`, so a client
/// retrying an erasure it never saw confirmed cannot wedge. Decodes into
/// [`crate::TelemetryErasureResponse`].
pub const TELEMETRY_ERASURE_RECEIPT_NOTHING: &str =
    r#"{"erased":false,"records_deleted":0,"objects_purged":0}"#;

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
pub const ERROR_SERVICE_UNAVAILABLE: &str =
    r#"{"error":{"code":"service_unavailable","message":"cloud boost is at capacity; try again shortly"}}"#;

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
pub const ERROR_REQUEST_BODY_TOO_LARGE: &str =
    r#"{"error":{"code":"payload_too_large","message":"request body exceeds the 33554432 byte limit","details":{"limit_bytes":33554432}}}"#;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ApiErrorEnvelope, ERROR_CODE_SERVICE_UNAVAILABLE, ERROR_CODE_VALIDATION_FAILED,
        PROTOCOL_VERSION, SHIELD_DETAIL_NO_DETECTOR, SHIELD_FIELD_SPATIAL_PADDING_RATIO,
        SHIELD_FIELD_TEMPORAL_PADDING_FRAMES, ServerVersionInfo, TELEMETRY_DETAIL_BATCH_TOO_LARGE,
        TelemetryErasureResponse, TelemetryIngestReceipt,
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
            ERROR_VALIDATION_NO_DETAILS,
            ERROR_BATCH_TOO_LARGE,
            ERROR_SERVICE_UNAVAILABLE,
            ERROR_REQUEST_BODY_TOO_LARGE,
            ERROR_FIELD_TOO_LONG,
            ERROR_SHIELD_TEMPORAL_PADDING_OVER_CEILING,
        ] {
            let value: serde_json::Value = serde_json::from_str(body)
                .unwrap_or_else(|error| panic!("golden body is not valid JSON ({error}): {body}"));
            assert!(value.is_object(), "a golden body must be a JSON object: {body}");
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
                "the published erasure receipt must equal TelemetryErasureResponse's canonical encoding"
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

    #[test]
    fn error_envelopes_are_exactly_what_the_dto_writes() {
        for golden in [
            ERROR_VALIDATION_NO_DETAILS,
            ERROR_BATCH_TOO_LARGE,
            ERROR_SERVICE_UNAVAILABLE,
            ERROR_REQUEST_BODY_TOO_LARGE,
            ERROR_FIELD_TOO_LONG,
            ERROR_SHIELD_TEMPORAL_PADDING_OVER_CEILING,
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

        let batch: ApiErrorEnvelope = serde_json::from_str(ERROR_BATCH_TOO_LARGE).expect("decodes");
        assert_eq!(batch.error.code, ERROR_CODE_VALIDATION_FAILED);
        assert_eq!(
            batch.error.detail("reason").and_then(serde_json::Value::as_str),
            Some(TELEMETRY_DETAIL_BATCH_TOO_LARGE)
        );
        assert!(!batch.error.is_retryable());

        let unavailable: ApiErrorEnvelope =
            serde_json::from_str(ERROR_SERVICE_UNAVAILABLE).expect("decodes");
        assert_eq!(unavailable.error.code, ERROR_CODE_SERVICE_UNAVAILABLE);
        assert!(unavailable.error.is_retryable());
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
            envelope.error.detail("field").and_then(serde_json::Value::as_str),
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
}
