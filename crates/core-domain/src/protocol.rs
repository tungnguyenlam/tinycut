use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{EditDiff, LabelCorrectionFeedback, ModelManifest, ShieldConfig};

/// Version tag for TinyCut's open client-server HTTP/JSON wire contract.
///
/// Any compatible backend (official TinyCut Cloud Boost or self-hosted) implements
/// these `/v1/*` payload shapes while keeping server storage, billing, GPU workers,
/// and training pipelines decoupled from the open-source client.
pub const PROTOCOL_VERSION: &str = "v1";

/// Version-handshake response from `GET /v1/version`, the endpoint a client probes before it
/// commits to a Cloud Boost job or a telemetry upload.
///
/// The two sides negotiate on the open [`PROTOCOL_VERSION`] tag: a client that has never talked to
/// a given backend — a fresh install, a self-hosted server, or one whose `TINYCUT_API_BASE_URL`
/// just changed — can ask what the server speaks and refuse early with an actionable message,
/// instead of letting every later call fail with a confusing per-endpoint error. The field is a
/// plain string rather than an enum, so a backend running a version tag this client has never
/// heard of still answers cleanly and the client compares it to [`PROTOCOL_VERSION`] itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ServerVersionInfo {
    /// The `/v1` protocol version this backend speaks, e.g. `"v1"`.
    pub protocol_version: String,
}

impl ServerVersionInfo {
    /// Builds the shape directly, for a backend rendering it by hand and for tests.
    pub fn new(protocol_version: impl Into<String>) -> Self {
        Self {
            protocol_version: protocol_version.into(),
        }
    }

    /// `true` when this backend speaks exactly the `version` the caller implements.
    ///
    /// A protocol version is an exact tag, not a range: a `v2` backend must not read as compatible
    /// with a `v1`-only client, because the `/v1` payload shapes are what the client was written
    /// against. This is the check a client runs on the probe response.
    pub fn supports(&self, version: &str) -> bool {
        self.protocol_version == version
    }
}

/// Batch of locally PII-scrubbed, opt-in subtitle corrections sent to
/// `POST /v1/telemetry/text-diffs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct TextDiffTelemetryBatch {
    pub anonymous_client_id: String,
    pub app_version: String,
    pub asr_model_version: String,
    pub llm_model_version: Option<String>,
    pub locale: String,
    pub content_domain: Option<String>,
    pub corrections: Vec<EditDiff>,
}

/// Batch of locally PII-scrubbed, strictly opt-in manual label corrections
/// (missing labels, false positives, reclassifications, and bound adjustments)
/// sent to `POST /v1/telemetry/label-corrections`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct LabelCorrectionTelemetryBatch {
    pub anonymous_client_id: String,
    pub app_version: String,
    pub locale: String,
    pub content_domain: Option<String>,
    pub corrections: Vec<LabelCorrectionFeedback>,
}

/// Request to upload a user-confirmed visual false-positive ("hard negative") crop
/// (`<= 256x256px`) to `POST /v1/telemetry/vision-negatives`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct VisionHardNegativeRequest {
    pub anonymous_client_id: String,
    pub app_version: String,
    pub model_version: String,
    pub rejected_label: String,
    pub crop_width: u32,
    pub crop_height: u32,
}

/// Presigned upload slot returned for a vision hard-negative crop.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct VisionHardNegativeUploadResponse {
    pub upload_id: Uuid,
    pub upload_url: String,
    pub expires_in_secs: u64,
}

/// Largest number of corrections one `/v1/telemetry/*` batch may carry.
///
/// The bound belongs in the published contract because the server's refusal is **wholesale and
/// non-retryable**: a batch one row over the limit is rejected whole with
/// [`ERROR_CODE_VALIDATION_FAILED`], not trimmed and accepted. A client that guesses the number
/// and gets it wrong therefore does not degrade — every sync cycle fails the same way, forever, on
/// a payload the client believes is legal. Publishing it lets the open client size its offline
/// queue flush against the real bound (see `split_text_diff_batch` in `tinycut-sync-client`)
/// instead of discovering the limit one rejected batch at a time.
pub const MAX_CORRECTIONS_PER_BATCH: usize = 500;

/// `details.reason` the server attaches to a [`ERROR_CODE_VALIDATION_FAILED`] envelope when a
/// batch exceeds [`MAX_CORRECTIONS_PER_BATCH`], alongside `count` and `limit`.
///
/// Published because it is the one validation refusal a client can act on without guessing: the
/// fix is to send less per request, not to repair the payload. A server may still use other
/// reasons, and an unknown one is simply ignored.
pub const TELEMETRY_DETAIL_BATCH_TOO_LARGE: &str = "batch_too_large";

/// The `202 Accepted` body of `POST /v1/telemetry/text-diffs` and
/// `POST /v1/telemetry/label-corrections`.
///
/// A compatible backend reports **how many rows it actually persisted**, not merely that the call
/// succeeded. The open client deletes queued corrections only after the server accepts a batch, so
/// without this count "the server took my batch" and "the server stored nothing" look identical —
/// and the client would throw away rows that never landed. It also lets a backend that
/// deduplicates or trims a batch say so, instead of silently dropping the difference.
///
/// `TelemetryClient::submit_text_diff_batch_receipt` returns `None` when the endpoint answered
/// success without this shape, which a caller must read as "accepted, count unknown" and never as
/// `0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct TelemetryIngestReceipt {
    /// Rows persisted by the server, which may be fewer than the batch carried.
    ///
    /// Optional on the read side so a backend that answers a bare `202` still decodes; an absent
    /// key reads as `0`, the conservative answer for a queue drain that must not delete rows it
    /// cannot confirm.
    #[serde(default)]
    pub accepted: u64,
}

impl TelemetryIngestReceipt {
    /// Builds a receipt directly, for a backend rendering the shape by hand and for tests.
    pub fn new(accepted: u64) -> Self {
        Self { accepted }
    }

    /// `true` when the server stored every correction the batch carried.
    pub fn covers(&self, sent: usize) -> bool {
        self.accepted_of(sent) >= sent
    }

    /// How many of a `sent`-row batch the server kept — the number of rows a caller may safely
    /// drop from its offline queue.
    ///
    /// Clamped to `sent` so a backend that echoes a larger count (or a poisoned one) cannot make a
    /// client delete rows it never sent.
    pub fn accepted_of(&self, sent: usize) -> usize {
        usize::try_from(self.accepted)
            .unwrap_or(usize::MAX)
            .min(sent)
    }
}

/// Receipt for `DELETE /v1/telemetry/me`: what a server actually erased for one
/// `anonymous_client_id`.
///
/// Right-to-Erasure is the one `/v1` call whose *result* the user is entitled to read, so the
/// counts belong in the published contract rather than in a private response struct: a
/// self-hosted backend gets a shape to implement, and the open client can tell "nothing was stored
/// under that id" from "N records and M ephemeral objects are gone" instead of only knowing the
/// call returned `200 OK`.
///
/// `erased` is deliberately **not** a failure signal. Erasure is idempotent by contract: an
/// identity that was never stored still answers `200 OK` with `erased: false` rather than `404`,
/// so a retry, a double-tap, or a second device erasing the same retired id is safe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct TelemetryErasureResponse {
    /// `true` when this request removed something; `false` on an idempotent repeat.
    pub erased: bool,
    /// Telemetry rows deleted: text diffs, label corrections and vision hard negatives.
    pub records_deleted: u64,
    /// Ephemeral objects deleted alongside the rows — uploaded Cloud Boost proxies and staged
    /// hard-negative crops.
    ///
    /// Optional so a backend that sends only the two originally documented fields still reads;
    /// an absent key decodes as `0`.
    #[serde(default)]
    pub objects_purged: u64,
}

impl TelemetryErasureResponse {
    /// Builds a receipt directly, for a backend rendering the shape by hand and for tests.
    pub fn new(erased: bool, records_deleted: u64, objects_purged: u64) -> Self {
        Self {
            erased,
            records_deleted,
            objects_purged,
        }
    }

    /// `true` when the request removed anything at all — rows or ephemeral objects.
    ///
    /// A server reports `erased: false` alongside zero counts for an unknown id, so this is the
    /// predicate a client shows as "there was nothing to erase" rather than reading `erased`
    /// alone, which says nothing about objects a stricter backend may have purged.
    pub fn removed_anything(&self) -> bool {
        self.erased || self.records_deleted > 0 || self.objects_purged > 0
    }
}

/// Type of heavy inference job offloaded via Smart Proxy Offloading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum CloudBoostTaskKind {
    Transcribe,
    FixSubtitles,
    DetectPrivacy,
}

/// Request payload for `POST /v1/jobs/cloud-boost`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct CreateCloudBoostJobRequest {
    pub task: CloudBoostTaskKind,
    pub locale: String,
    pub media_duration_ms: u64,
    pub proxy_content_type: String,
    pub proxy_size_bytes: u64,
    #[serde(default)]
    pub glossary_terms: Vec<String>,
    #[serde(default)]
    pub shield_config: Option<ShieldConfig>,
}

/// Response payload from `POST /v1/jobs/cloud-boost` containing an ephemeral
/// upload URL for the smart proxy and the SSE progress stream path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct CreateCloudBoostJobResponse {
    pub job_id: Uuid,
    pub upload_url: String,
    pub upload_expires_in_secs: u64,
    pub stream_path: String,
}

/// Server-Sent Event (SSE) progress frame streamed by `GET /v1/jobs/{job_id}/stream`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct JobProgressEvent {
    pub job_id: Uuid,
    pub stage: String,
    pub percent: u8,
    pub message: String,
}

/// Lifecycle state of a Cloud Boost job, as reported by the `GET /v1/jobs/{job_id}` snapshot.
///
/// This is the point-in-time companion to the streamed [`JobProgressEvent`]: a client that
/// missed the SSE feed — a dropped connection, an app restart, or a job another device started —
/// can poll the snapshot to learn where a `job_id` stands without re-running the job. The wire
/// strings (`queued`, `processing`, `succeeded`, `failed`) are part of the published contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum CloudBoostJobState {
    /// Reserved, waiting for a worker to claim it.
    Queued,
    /// A worker is actively processing the proxy.
    Processing,
    /// Finished successfully; the final result is delivered through the stream.
    Succeeded,
    /// Ended in failure; [`CloudBoostJobStatus::error`] explains why.
    Failed,
}

impl CloudBoostJobState {
    /// `true` for a state that ends the job, so no further progress will arrive.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed)
    }
}

/// Point-in-time snapshot of a Cloud Boost job, returned by `GET /v1/jobs/{job_id}`.
///
/// A compact status a client can poll when it is not (or no longer) reading the SSE stream. It
/// carries the same `stage` / `percent` / `message` as a [`JobProgressEvent`] frame plus the
/// terminal `status` and `error`, so one type describes "where is this job" on both the live and
/// the recovered path. The `job_id` is the same one [`CreateCloudBoostJobResponse`] handed back,
/// so the id is enough to recover a job after a dropped stream or an app restart.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct CloudBoostJobStatus {
    pub job_id: Uuid,
    pub task: CloudBoostTaskKind,
    pub status: CloudBoostJobState,
    pub stage: String,
    pub percent: u8,
    pub message: String,
    /// Populated only when `status` is [`CloudBoostJobState::Failed`].
    ///
    /// Serialized as an explicit `null` when absent rather than omitted, matching the snapshot
    /// the control plane has always emitted; deserialization tolerates a missing key too, so a
    /// server that omits it stays readable.
    #[serde(default)]
    pub error: Option<String>,
}

/// Response wrapper for `GET /v1/models/manifest`.
pub type ModelManifestResponse = ModelManifest;

/// Header naming the caller's locally-persisted anonymous client id on requests that carry no
/// JSON body (for example `DELETE /v1/telemetry/me`).
///
/// `POST /v1/jobs/cloud-boost` also carries this header when the caller's identity is known,
/// even though that request has a JSON body: a compatible server records it as the job's owner,
/// so `DELETE /v1/telemetry/me` can cancel and fail that identity's in-flight Cloud Boost work
/// instead of leaving a worker to infer on a proxy the user just erased. A server that ignores
/// the header keeps serving capability-only jobs — the `job_id` remains the only handle a
/// compatible client needs to upload a proxy, stream progress, and recover a job — so carrying
/// the header is backward-compatible in both directions.
///
/// A compatible server scopes erasure by this header and refuses a request whose header and
/// body identities disagree (`anonymous_client_id_mismatch`) rather than picking one: silently
/// attributing one user's corrections to another would corrupt the training set and break
/// Right-to-Erasure.
pub const ANONYMOUS_CLIENT_ID_HEADER: &str = "x-tinycut-anonymous-client-id";

/// Response header a compatible backend uses to surface the `/v1` protocol version it speaks,
/// e.g. `x-tinycut-protocol-version: v1`.
///
/// It carries the same value `GET /v1/version` returns in its body, and is also set on ordinary
/// responses so a client (or an operator reading a proxy log) can confirm which contract a
/// deployment answers with without a second round trip. A client that does not recognise the
/// value treats the backend as incompatible rather than guessing, exactly as for an unknown
/// `error.code`.
pub const PROTOCOL_VERSION_HEADER: &str = "x-tinycut-protocol-version";

// Stable `error.code` values of the `/v1` failure envelope.
//
// These are identifiers, not prose: a compatible server keeps them forever, and a client may
// branch on them. A server may also emit codes this list does not know — the client treats an
// unrecognised code as "do not retry" rather than guessing.

/// The request is well-formed JSON but breaks a `/v1` bound. Retrying as-is cannot succeed.
pub const ERROR_CODE_VALIDATION_FAILED: &str = "validation_failed";
/// The body was not JSON the endpoint accepts.
pub const ERROR_CODE_MALFORMED_JSON: &str = "malformed_json";
/// The body exceeded the server's byte limit (`details.limit_bytes` names the bound).
pub const ERROR_CODE_PAYLOAD_TOO_LARGE: &str = "payload_too_large";
/// The endpoint expects `application/json` (`details.expected` names it).
pub const ERROR_CODE_UNSUPPORTED_MEDIA_TYPE: &str = "unsupported_media_type";
/// No anonymous client id was supplied in the header or the payload.
pub const ERROR_CODE_MISSING_ANONYMOUS_CLIENT_ID: &str = "missing_anonymous_client_id";
/// The header and payload anonymous client ids contradict each other.
pub const ERROR_CODE_ANONYMOUS_ID_MISMATCH: &str = "anonymous_client_id_mismatch";
/// The bearer credential is missing or wrong.
pub const ERROR_CODE_UNAUTHORIZED: &str = "unauthorized";
/// The Cloud Boost job is unknown or already purged.
pub const ERROR_CODE_JOB_NOT_FOUND: &str = "job_not_found";
/// No such endpoint.
pub const ERROR_CODE_NOT_FOUND: &str = "not_found";
/// The request collides with existing immutable state; repeating it will not succeed.
pub const ERROR_CODE_CONFLICT: &str = "conflict";
/// The service cannot take the work right now. **Safe to retry**: nothing was recorded.
pub const ERROR_CODE_SERVICE_UNAVAILABLE: &str = "service_unavailable";
/// Unexpected server-side failure. The cause is never echoed to the client.
pub const ERROR_CODE_INTERNAL: &str = "internal_error";

/// The `error` object of every non-success `/v1` response.
///
/// Every compatible backend — official TinyCut Cloud Boost or self-hosted — answers a rejected
/// request with exactly this shape, so the open client can explain a failure to the user instead
/// of surfacing a bare `HTTP 503`. `message` is human-readable and must never carry PII, media
/// bytes, or credentials; `details` is optional structured context whose schema is owned by the
/// server.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ApiErrorBody {
    /// Stable machine-readable identifier, snake_case, e.g. `service_unavailable`.
    pub code: String,
    /// Human-readable, PII-free explanation of the failure.
    pub message: String,
    /// Optional server-defined context (`limit_bytes`, `job_id`, `path`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl ApiErrorBody {
    /// Builds a body from a stable wire code and a human-readable message.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    /// `true` when the server reports that it could not take the work *right now* and recorded
    /// nothing, so repeating the byte-identical request may succeed.
    ///
    /// Only [`ERROR_CODE_SERVICE_UNAVAILABLE`] qualifies. An unknown code is deliberately
    /// **not** retryable: a code this build has never seen is more likely a contract change than
    /// a transient fault, and retrying it in a loop turns one rejected request into a hammering
    /// one.
    pub fn is_retryable(&self) -> bool {
        self.code == ERROR_CODE_SERVICE_UNAVAILABLE
    }

    /// Reads one entry of `details` by key, e.g. `detail("limit_bytes")`.
    pub fn detail(&self, key: &str) -> Option<&Value> {
        self.details.as_ref()?.get(key)
    }
}

/// Top-level `/v1` failure body: `{ "error": { … } }`.
///
/// Unknown fields inside `error` are ignored on purpose, so a server that starts sending a new
/// code or a new context field stays readable by an older client.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ApiErrorEnvelope {
    pub error: ApiErrorBody,
}

impl ApiErrorEnvelope {
    /// Parses a response body as the `/v1` failure envelope.
    ///
    /// Returns `None` when the body is absent, is not JSON, or is not shaped like the envelope —
    /// a load balancer's HTML error page, an empty `502`, or a server that does not speak
    /// TinyCut at all all land here, leaving the caller to fall back to the bare HTTP status.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The exact bodies `tinycut-cloud`'s control plane renders, transcribed as golden fixtures.
    /// Both sides must agree on these byte-for-byte: the client parses them, the server emits
    /// them, and neither may silently change the shape. Each one below is copied from a passing
    /// assertion in `tinycut-cloud/control-plane/tests/`, so re-wording a server message without
    /// updating both sides fails one of the two suites.
    ///
    /// `GOLDEN_NO_DETAILS` is the server's real `validation.rs` wording for an empty `locale`,
    /// emitted without `details`; the control plane also renders it with
    /// `details: {"field": "locale"}`, which is what `GOLDEN_WITH_FIELD` covers.
    const GOLDEN_NO_DETAILS: &str =
        r#"{"error":{"code":"validation_failed","message":"locale must be non-empty"}}"#;
    const GOLDEN_WITH_FIELD: &str = r#"{"error":{"code":"validation_failed","message":"locale must be non-empty","details":{"field":"locale"}}}"#;
    const GOLDEN_WITH_DETAILS: &str = r#"{"error":{"code":"payload_too_large","message":"request body exceeds the 26214400 byte limit","details":{"limit_bytes":26214400}}}"#;
    const GOLDEN_JOB_NOT_FOUND: &str = r#"{"error":{"code":"job_not_found","message":"unknown or expired Cloud Boost job","details":{"job_id":"9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e"}}}"#;
    const GOLDEN_UNAVAILABLE: &str = r#"{"error":{"code":"service_unavailable","message":"cloud boost is at capacity; try again shortly"}}"#;

    /// Every documented code must survive the wire unchanged, so a client build that predates a
    /// code still recognises the older ones.
    #[test]
    fn every_documented_error_code_is_stable_snake_case() {
        let codes = [
            ERROR_CODE_VALIDATION_FAILED,
            ERROR_CODE_MALFORMED_JSON,
            ERROR_CODE_PAYLOAD_TOO_LARGE,
            ERROR_CODE_UNSUPPORTED_MEDIA_TYPE,
            ERROR_CODE_MISSING_ANONYMOUS_CLIENT_ID,
            ERROR_CODE_ANONYMOUS_ID_MISMATCH,
            ERROR_CODE_UNAUTHORIZED,
            ERROR_CODE_JOB_NOT_FOUND,
            ERROR_CODE_NOT_FOUND,
            ERROR_CODE_CONFLICT,
            ERROR_CODE_SERVICE_UNAVAILABLE,
            ERROR_CODE_INTERNAL,
        ];
        // Wire codes are identifiers, not prose: never camelCase, never spaced, never duplicated.
        let mut sorted: Vec<&str> = codes.to_vec();
        sorted.sort_unstable();
        let unique = sorted.len();
        sorted.dedup();
        assert_eq!(sorted.len(), unique, "error codes must be distinct");
        for code in codes {
            assert!(
                !code.is_empty()
                    && code
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit()),
                "unstable error code: {code:?}"
            );
        }
    }

    #[test]
    fn the_anonymous_identity_header_name_is_pinned() {
        assert_eq!(
            ANONYMOUS_CLIENT_ID_HEADER, "x-tinycut-anonymous-client-id",
            "the header name is part of the published /v1 contract"
        );
    }

    #[test]
    fn the_protocol_version_header_name_is_pinned() {
        assert_eq!(
            PROTOCOL_VERSION_HEADER, "x-tinycut-protocol-version",
            "the header name is part of the published /v1 contract"
        );
    }

    #[test]
    fn golden_version_probe_round_trips_through_json() {
        // The exact body the control plane renders for `GET /v1/version`, transcribed as a golden
        // fixture: both sides must agree the probe carries the protocol version under this key.
        let golden = r#"{"protocol_version":"v1"}"#;
        let info: ServerVersionInfo = serde_json::from_str(golden).expect("golden probe must decode");
        assert_eq!(info.protocol_version, PROTOCOL_VERSION);
        assert!(info.supports(PROTOCOL_VERSION));

        // Key order and whitespace may differ, but the decoded shape must survive a
        // serialize/parse cycle untouched, or the two sides would drift on an upgrade.
        let rendered = serde_json::to_string(&info).unwrap();
        let again: ServerVersionInfo = serde_json::from_str(&rendered).unwrap();
        assert_eq!(info, again, "round trip changed the version probe");
    }

    #[test]
    fn a_version_probe_stays_readable_when_a_backend_adds_fields() {
        // A backend that later reports more about itself (build, region, …) must still answer a
        // client that predates those fields: an unknown key is skipped, not a decode failure.
        let forward: ServerVersionInfo = serde_json::from_str(
            r#"{"protocol_version":"v1","build":"2026.1","region":"local"}"#,
        )
        .unwrap();
        assert_eq!(forward.protocol_version, "v1");
    }

    #[test]
    fn a_backend_speaking_another_version_is_not_compatible() {
        // The whole point of the probe: a `v2` backend must read as incompatible to a `v1` client
        // rather than being trusted just because "it answered".
        let v2 = ServerVersionInfo::new("v2");
        assert!(!v2.supports(PROTOCOL_VERSION));
        assert!(v2.supports("v2"));
    }

    #[test]
    fn golden_envelopes_deserialize_into_the_typed_body() {
        let bare: ApiErrorEnvelope = serde_json::from_str(GOLDEN_NO_DETAILS).unwrap();
        assert_eq!(bare.error.code, ERROR_CODE_VALIDATION_FAILED);
        assert_eq!(bare.error.message, "locale must be non-empty");
        assert_eq!(bare.error.details, None);

        let oversized: ApiErrorEnvelope = serde_json::from_str(GOLDEN_WITH_DETAILS).unwrap();
        assert_eq!(
            oversized
                .error
                .detail("limit_bytes")
                .and_then(Value::as_u64),
            Some(26_214_400)
        );

        let missing: ApiErrorEnvelope = serde_json::from_str(GOLDEN_JOB_NOT_FOUND).unwrap();
        assert_eq!(missing.error.code, ERROR_CODE_JOB_NOT_FOUND);
        assert_eq!(
            missing.error.detail("job_id").and_then(Value::as_str),
            Some("9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e")
        );

        // A `details` object the client has never seen before still parses: the schema is the
        // server's to own, and `detail(key)` is the only way in.
        let with_field: ApiErrorEnvelope = serde_json::from_str(GOLDEN_WITH_FIELD).unwrap();
        assert_eq!(with_field.error.code, ERROR_CODE_VALIDATION_FAILED);
        assert_eq!(
            with_field.error.detail("field").and_then(Value::as_str),
            Some("locale")
        );
        assert!(
            !with_field.error.is_retryable(),
            "a rejected payload stays rejected on repeat"
        );
    }

    #[test]
    fn golden_envelopes_round_trip_through_json() {
        let cases: [(&str, &str); 5] = [
            (GOLDEN_NO_DETAILS, ERROR_CODE_VALIDATION_FAILED),
            (GOLDEN_WITH_FIELD, ERROR_CODE_VALIDATION_FAILED),
            (GOLDEN_WITH_DETAILS, ERROR_CODE_PAYLOAD_TOO_LARGE),
            (GOLDEN_JOB_NOT_FOUND, ERROR_CODE_JOB_NOT_FOUND),
            (GOLDEN_UNAVAILABLE, ERROR_CODE_SERVICE_UNAVAILABLE),
        ];
        for (golden, expected_code) in cases {
            let envelope: ApiErrorEnvelope =
                serde_json::from_str(golden).expect("golden fixture must decode");
            assert_eq!(envelope.error.code, expected_code);

            // Key order and whitespace may differ, but the decoded shape must survive a
            // serialize/parse cycle untouched, or the two sides would drift on an upgrade.
            let rendered = serde_json::to_string(&envelope).unwrap();
            let again: ApiErrorEnvelope = serde_json::from_str(&rendered).unwrap();
            assert_eq!(envelope, again, "round trip changed {golden}");
        }
    }

    #[test]
    fn details_is_omitted_when_absent_and_kept_when_present() {
        let bare = ApiErrorBody::new(ERROR_CODE_CONFLICT, "that model version is immutable");
        let rendered = serde_json::to_value(&bare).unwrap();
        assert_eq!(rendered["code"], ERROR_CODE_CONFLICT);
        assert!(
            rendered.get("details").is_none(),
            "an absent `details` must not be sent as `null`: {rendered}"
        );

        let mut detailed = bare.clone();
        detailed.details = Some(json!({ "limit_bytes": 1024 }));
        let rendered = serde_json::to_value(&detailed).unwrap();
        assert_eq!(rendered["details"]["limit_bytes"], 1024);
    }

    #[test]
    fn only_service_unavailable_is_declared_retryable() {
        for code in [
            ERROR_CODE_VALIDATION_FAILED,
            ERROR_CODE_MALFORMED_JSON,
            ERROR_CODE_PAYLOAD_TOO_LARGE,
            ERROR_CODE_UNSUPPORTED_MEDIA_TYPE,
            ERROR_CODE_MISSING_ANONYMOUS_CLIENT_ID,
            ERROR_CODE_ANONYMOUS_ID_MISMATCH,
            ERROR_CODE_UNAUTHORIZED,
            ERROR_CODE_JOB_NOT_FOUND,
            ERROR_CODE_NOT_FOUND,
            ERROR_CODE_CONFLICT,
            ERROR_CODE_INTERNAL,
        ] {
            assert!(
                !ApiErrorBody::new(code, "x").is_retryable(),
                "{code} must not be retried blindly"
            );
        }
        assert!(ApiErrorBody::new(ERROR_CODE_SERVICE_UNAVAILABLE, "x").is_retryable());
    }

    #[test]
    fn an_unknown_code_and_unknown_fields_stay_readable() {
        // A newer server may add codes and context this build has never seen. It must still
        // decode the envelope, and must not treat the unfamiliar code as retryable.
        let forward = r#"{"error":{"code":"rate_limited","message":"slow down","details":{"retry_after_ms":1500},"server":"tinycut-cloud 0.2"}}"#;
        let envelope =
            ApiErrorEnvelope::parse(forward.as_bytes()).expect("forward-compatible body parses");
        assert_eq!(envelope.error.code, "rate_limited");
        assert!(!envelope.error.is_retryable());
        assert_eq!(
            envelope
                .error
                .detail("retry_after_ms")
                .and_then(Value::as_u64),
            Some(1500)
        );
    }

    #[test]
    fn a_non_envelope_body_is_rejected_rather_than_guessed() {
        // A load balancer's HTML page, an empty 502, a proxy's XML S3 error, and a JSON body
        // that is not the envelope all fall through, so the caller reports the bare status.
        for body in [
            "",
            "   ",
            "<html><body>502 Bad Gateway</body></html>",
            "<?xml version=\"1.0\"?><Error><Code>AccessDenied</Code></Error>",
            "{}",
            r#"{"error":"validation_failed"}"#,
            r#"{"detail":"not found"}"#,
            "not json at all",
        ] {
            assert!(
                ApiErrorEnvelope::parse(body.as_bytes()).is_none(),
                "must not masquerade as an envelope: {body:?}"
            );
        }
    }

    #[test]
    fn a_missing_detail_key_reads_as_absent_not_as_a_error() {
        let envelope: ApiErrorEnvelope = serde_json::from_str(GOLDEN_NO_DETAILS).unwrap();
        assert!(envelope.error.detail("limit_bytes").is_none());
        assert!(
            ApiErrorBody::new(ERROR_CODE_INTERNAL, "x")
                .detail("anything")
                .is_none()
        );
    }

    /// The exact bodies `tinycut-cloud`'s `GET /v1/jobs/{job_id}` handler renders, transcribed
    /// as golden fixtures. The control plane builds them from a server-side `Job`; these strings
    /// pin the shape both sides agree on so a re-worded server field fails one of the two suites.
    const GOLDEN_JOB_STATUS_PROCESSING: &str = r#"{"job_id":"9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e","task":"fix_subtitles","status":"processing","stage":"fixing","percent":50,"message":"llm rewriting","error":null}"#;
    const GOLDEN_JOB_STATUS_FAILED: &str = r#"{"job_id":"9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e","task":"transcribe","status":"failed","stage":"failed","percent":100,"message":"worker lost the lease","error":"gpu out of memory"}"#;

    #[test]
    fn golden_job_status_snapshots_deserialize_into_the_typed_body() {
        let processing: CloudBoostJobStatus =
            serde_json::from_str(GOLDEN_JOB_STATUS_PROCESSING).unwrap();
        assert_eq!(processing.status, CloudBoostJobState::Processing);
        assert_eq!(processing.task, CloudBoostTaskKind::FixSubtitles);
        assert_eq!(processing.percent, 50);
        assert_eq!(processing.error, None);
        assert!(
            !processing.status.is_terminal(),
            "a running job is not terminal"
        );

        let failed: CloudBoostJobStatus =
            serde_json::from_str(GOLDEN_JOB_STATUS_FAILED).unwrap();
        assert_eq!(failed.status, CloudBoostJobState::Failed);
        assert_eq!(failed.error.as_deref(), Some("gpu out of memory"));
        assert!(failed.status.is_terminal());
    }

    #[test]
    fn golden_job_status_snapshots_round_trip_through_json() {
        for golden in [GOLDEN_JOB_STATUS_PROCESSING, GOLDEN_JOB_STATUS_FAILED] {
            let status: CloudBoostJobStatus =
                serde_json::from_str(golden).expect("golden snapshot must decode");
            let rendered = serde_json::to_string(&status).unwrap();
            let again: CloudBoostJobStatus = serde_json::from_str(&rendered).unwrap();
            assert_eq!(status, again, "round trip changed {golden}");
        }
    }

    #[test]
    fn job_status_state_codes_are_stable_snake_case() {
        // The `status` strings on the wire are identifiers a client may branch on, so each one is
        // pinned to the snake_case form the server emits — never camelCase, never spaced.
        let cases = [
            (CloudBoostJobState::Queued, json!("queued")),
            (CloudBoostJobState::Processing, json!("processing")),
            (CloudBoostJobState::Succeeded, json!("succeeded")),
            (CloudBoostJobState::Failed, json!("failed")),
        ];
        for (state, expected) in cases {
            assert_eq!(serde_json::to_value(state).unwrap(), expected);
        }
        assert!(!CloudBoostJobState::Queued.is_terminal());
        assert!(!CloudBoostJobState::Processing.is_terminal());
        assert!(CloudBoostJobState::Succeeded.is_terminal());
        assert!(CloudBoostJobState::Failed.is_terminal());
    }

    #[test]
    fn job_status_error_is_an_explicit_null_and_tolerates_absence() {
        // A non-failed job carries `error: null` on the wire — the same shape the untyped
        // snapshot has always had — so the typed DTO never silently drops the key.
        let ok: CloudBoostJobStatus =
            serde_json::from_str(GOLDEN_JOB_STATUS_PROCESSING).unwrap();
        let rendered = serde_json::to_value(&ok).unwrap();
        assert_eq!(
            rendered["error"],
            Value::Null,
            "the snapshot keeps an explicit null error: {rendered}"
        );

        // A server that omits the key entirely still parses, so the field is forward/backward
        // tolerant on the read side even though it is always written.
        let omitted: CloudBoostJobStatus = serde_json::from_str(
            r#"{"job_id":"9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e","task":"transcribe","status":"succeeded","stage":"complete","percent":100,"message":"done"}"#,
        )
        .unwrap();
        assert_eq!(omitted.error, None);
        assert_eq!(omitted.status, CloudBoostJobState::Succeeded);
    }

    /// The `202 Accepted` body `tinycut-cloud`'s telemetry handlers render, transcribed as golden
    /// fixtures. `GOLDEN_INGEST_PARTIAL` is the interesting one: a backend that stored less than it
    /// was sent, which is exactly the case a caller must not read as "all queued".
    const GOLDEN_INGEST_ALL: &str = r#"{"accepted":2}"#;
    const GOLDEN_INGEST_PARTIAL: &str = r#"{"accepted":1}"#;
    /// A backend that answers a bare `202` with no body shape at all.
    const GOLDEN_INGEST_EMPTY_OBJECT: &str = r#"{}"#;
    /// The exact envelope `tinycut-cloud`'s correction validators render for an over-limit batch.
    /// Transcribed in the order the control plane actually emits — `details` is a `serde_json::Map`,
    /// which serializes its keys sorted — so comparing these bytes literally also holds. The `limit`
    /// inside `details` must equal [`MAX_CORRECTIONS_PER_BATCH`], which the test below asserts, so
    /// widening the server's bound without republishing it fails this suite.
    const GOLDEN_BATCH_TOO_LARGE: &str = r#"{"error":{"code":"validation_failed","message":"batch holds 501 corrections, limit is 500","details":{"count":501,"limit":500,"reason":"batch_too_large"}}}"#;

    #[test]
    fn the_published_batch_bound_is_pinned() {
        // A bound a client sizes its own requests against is an identifier, not a tuning knob:
        // lowering it server-side without republishing it makes every over-long batch a permanent
        // `validation_failed`. Both numbers live in this crate now, so they cannot drift apart.
        assert_eq!(
            MAX_CORRECTIONS_PER_BATCH, 500,
            "the /v1 batch bound is published; changing it is a contract change"
        );
        assert_eq!(
            TELEMETRY_DETAIL_BATCH_TOO_LARGE, "batch_too_large",
            "the refusal reason is part of the published contract"
        );
    }

    #[test]
    fn golden_ingest_receipts_deserialize_into_the_typed_body() {
        let all: TelemetryIngestReceipt = serde_json::from_str(GOLDEN_INGEST_ALL).unwrap();
        assert_eq!(all.accepted, 2);
        assert!(all.covers(2));
        assert!(!all.covers(3), "two stored rows do not cover three sent");

        // The partial batch: the server kept one of five, so only one may leave the queue.
        let partial: TelemetryIngestReceipt = serde_json::from_str(GOLDEN_INGEST_PARTIAL).unwrap();
        assert_eq!(partial.accepted_of(5), 1);
        assert!(!partial.covers(5));

        // A bare `202` still decodes, and reads as "nothing confirmed" rather than failing.
        let bare: TelemetryIngestReceipt = serde_json::from_str(GOLDEN_INGEST_EMPTY_OBJECT).unwrap();
        assert_eq!(bare.accepted, 0);
        assert!(!bare.covers(1));
        assert_eq!(bare.accepted_of(4), 0);
    }

    #[test]
    fn a_receipt_never_claims_more_rows_than_were_sent() {
        // A backend that echoes a count larger than the batch (or a bogus one) must not make a
        // caller delete rows it never sent, so the accepted count is clamped to what was sent.
        assert_eq!(TelemetryIngestReceipt::new(9_999).accepted_of(3), 3);
        assert!(TelemetryIngestReceipt::new(9_999).covers(3));
        // And an empty batch is covered by anything, including no receipt row at all.
        assert!(TelemetryIngestReceipt::new(0).covers(0));
    }

    #[test]
    fn golden_ingest_receipts_round_trip_through_json() {
        for golden in [GOLDEN_INGEST_ALL, GOLDEN_INGEST_PARTIAL, GOLDEN_INGEST_EMPTY_OBJECT] {
            let receipt: TelemetryIngestReceipt =
                serde_json::from_str(golden).expect("golden receipt must decode");
            let rendered = serde_json::to_string(&receipt).unwrap();
            let again: TelemetryIngestReceipt = serde_json::from_str(&rendered).unwrap();
            assert_eq!(receipt, again, "round trip changed {golden}");
        }
    }

    #[test]
    fn the_receipt_is_always_written_in_full() {
        // `accepted` is optional to *read* only. A receipt this client renders always carries the
        // key, so a peer never has to special-case its absence on the way back.
        let rendered = serde_json::to_value(TelemetryIngestReceipt::new(0)).unwrap();
        assert_eq!(rendered, json!({"accepted":0}));
        let rendered = serde_json::to_value(TelemetryIngestReceipt::new(500)).unwrap();
        assert_eq!(rendered, json!({"accepted":500}));
    }

    #[test]
    fn a_new_backend_may_add_receipt_fields_without_breaking_the_read() {
        // Deduplication or a per-batch cap is the server's to report; an older client must still
        // decode the count it understands.
        let forward: TelemetryIngestReceipt =
            serde_json::from_str(r#"{"accepted":3,"deduplicated":2,"limit":500}"#).unwrap();
        assert_eq!(forward.accepted, 3);
        assert_eq!(forward.accepted_of(5), 3);
    }

    #[test]
    fn the_over_limit_refusal_names_the_published_bound() {
        let envelope: ApiErrorEnvelope =
            serde_json::from_str(GOLDEN_BATCH_TOO_LARGE).expect("golden refusal must decode");
        assert_eq!(envelope.error.code, ERROR_CODE_VALIDATION_FAILED);
        assert_eq!(
            envelope.error.detail("reason").and_then(Value::as_str),
            Some(TELEMETRY_DETAIL_BATCH_TOO_LARGE),
            "the one refusal a client can act on by sending less per request"
        );
        // The server's own limit must be the published one, or a client sizing its flush against
        // the constant would keep producing batches the server rejects.
        assert_eq!(
            envelope.error.detail("limit").and_then(Value::as_u64),
            Some(MAX_CORRECTIONS_PER_BATCH as u64)
        );
        assert_eq!(
            envelope.error.detail("count").and_then(Value::as_u64),
            Some((MAX_CORRECTIONS_PER_BATCH + 1) as u64)
        );
        // Whole batch rejected, and not worth repeating: the fix is a smaller batch, not a retry.
        assert!(!envelope.error.is_retryable());

        // And the refusal round-trips, so a client that logs and re-parses it keeps the reason.
        let rendered = serde_json::to_string(&envelope).unwrap();
        let again: ApiErrorEnvelope = serde_json::from_str(&rendered).unwrap();
        assert_eq!(envelope, again);
    }

    /// The bodies `tinycut-cloud`'s `DELETE /v1/telemetry/me` handler renders, transcribed as
    /// golden fixtures. Each mirrors a passing assertion in the control-plane suite
    /// (`v1_wire_parity.rs` erases two text-diff rows; `hard_firewall.rs` erases one staged hard
    /// negative and purges its object), so re-shaping the server receipt without updating both
    /// sides fails one of the two suites.
    const GOLDEN_ERASURE_ROWS: &str = r#"{"erased":true,"records_deleted":2,"objects_purged":0}"#;
    const GOLDEN_ERASURE_WITH_OBJECTS: &str =
        r#"{"erased":true,"records_deleted":1,"objects_purged":1}"#;
    const GOLDEN_ERASURE_NOTHING: &str = r#"{"erased":false,"records_deleted":0,"objects_purged":0}"#;
    /// A backend implementing only the two fields `BASELINE.md` documented before this DTO was
    /// published: no `objects_purged` key at all.
    const GOLDEN_ERASURE_TWO_FIELD: &str = r#"{"erased":true,"records_deleted":2}"#;

    #[test]
    fn golden_erasure_receipts_deserialize_into_the_typed_body() {
        let rows: TelemetryErasureResponse = serde_json::from_str(GOLDEN_ERASURE_ROWS).unwrap();
        assert!(rows.erased);
        assert_eq!(rows.records_deleted, 2);
        assert_eq!(rows.objects_purged, 0);
        assert!(rows.removed_anything());

        let with_objects: TelemetryErasureResponse =
            serde_json::from_str(GOLDEN_ERASURE_WITH_OBJECTS).unwrap();
        assert_eq!(
            (with_objects.records_deleted, with_objects.objects_purged),
            (1, 1)
        );

        // The idempotent repeat: a retired id with nothing left behind.
        let nothing: TelemetryErasureResponse =
            serde_json::from_str(GOLDEN_ERASURE_NOTHING).unwrap();
        assert!(!nothing.erased);
        assert!(
            !nothing.removed_anything(),
            "an erasure that removed nothing must not read as a removal"
        );
    }

    #[test]
    fn objects_purged_is_optional_so_an_older_backend_still_reads() {
        // `objects_purged` was published after the two-field shape was documented, so its absence
        // is a supported read, not a malformed receipt.
        let legacy: TelemetryErasureResponse =
            serde_json::from_str(GOLDEN_ERASURE_TWO_FIELD).unwrap();
        assert!(legacy.erased);
        assert_eq!(legacy.records_deleted, 2);
        assert_eq!(legacy.objects_purged, 0);
        assert!(legacy.removed_anything());

        // A newer backend adding context fields stays readable by a client that predates them.
        let forward: TelemetryErasureResponse = serde_json::from_str(
            r#"{"erased":true,"records_deleted":3,"objects_purged":1,"jobs_cancelled":2,"purged_through":"2026-12-12T00:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(forward.records_deleted, 3);
        assert_eq!(forward.objects_purged, 1);
    }

    #[test]
    fn golden_erasure_receipts_round_trip_through_json() {
        for golden in [
            GOLDEN_ERASURE_ROWS,
            GOLDEN_ERASURE_WITH_OBJECTS,
            GOLDEN_ERASURE_NOTHING,
        ] {
            let receipt: TelemetryErasureResponse =
                serde_json::from_str(golden).expect("golden receipt must decode");
            // Key order and whitespace may differ, but the decoded shape must survive a
            // serialize/parse cycle untouched, or the two sides would drift on an upgrade.
            let rendered = serde_json::to_string(&receipt).unwrap();
            let again: TelemetryErasureResponse = serde_json::from_str(&rendered).unwrap();
            assert_eq!(receipt, again, "round trip changed {golden}");
        }
    }

    #[test]
    fn the_erasure_receipt_is_always_written_in_full() {
        // Unlike the error envelope's optional `details`, no key of this receipt is skipped when
        // absent: the server's shape has always carried all three, and a client reading
        // `objects_purged` must never meet a missing key it has to special-case.
        let rendered = serde_json::to_value(TelemetryErasureResponse::new(false, 0, 0)).unwrap();
        assert_eq!(
            rendered,
            json!({"erased":false,"records_deleted":0,"objects_purged":0})
        );

        let rendered = serde_json::to_value(TelemetryErasureResponse::new(true, 5, 2)).unwrap();
        assert_eq!(
            rendered,
            json!({"erased":true,"records_deleted":5,"objects_purged":2})
        );
    }

    #[test]
    fn removed_anything_tracks_every_source_of_removal() {
        // Objects alone: a backend that counts only ephemeral media.
        assert!(TelemetryErasureResponse::new(false, 0, 1).removed_anything());
        // Records alone.
        assert!(TelemetryErasureResponse::new(false, 1, 0).removed_anything());
        // The flag alone, for a backend that purges without counting.
        assert!(TelemetryErasureResponse::new(true, 0, 0).removed_anything());
        assert!(!TelemetryErasureResponse::new(false, 0, 0).removed_anything());
    }
}
