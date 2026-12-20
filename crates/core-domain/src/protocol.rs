use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    DomainResult, EditDiff, LabelCorrectionFeedback, ModelArtifact, ModelManifest, ModelType,
    RedactionTrack, ShieldConfig, Transcript,
};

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

/// Client-side verdict of a `GET /v1/version` connection probe, surfaced by the Studio's
/// *Settings → Privacy Firewall* "Check connection" action.
///
/// This is **not** a wire shape — the contract only defines [`ServerVersionInfo`]; this struct is
/// what the client records after comparing that answer to the [`PROTOCOL_VERSION`] it implements,
/// so the UI can tell "reachable and compatible" apart from "reachable, but a different protocol"
/// without re-probing. An incompatible answer is a *successful* probe with `compatible: false`,
/// never an error: the backend is up, it just speaks a version tag this build refuses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct BackendConnectionReport {
    /// The protocol version the backend answered with, verbatim from its body.
    pub protocol_version: String,
    /// The protocol tag this client build implements (always [`PROTOCOL_VERSION`]).
    pub expected_protocol_version: String,
    /// `true` when the backend speaks exactly the tag this client implements.
    pub compatible: bool,
    /// Wall-clock milliseconds the probe took, so a slow self-hosted backend is visible.
    pub latency_ms: u64,
}

impl BackendConnectionReport {
    /// Builds the verdict for a probe answer against the version tag this client implements.
    pub fn from_version_info(info: &ServerVersionInfo, latency_ms: u64) -> Self {
        Self {
            protocol_version: info.protocol_version.clone(),
            expected_protocol_version: PROTOCOL_VERSION.to_string(),
            compatible: info.supports(PROTOCOL_VERSION),
            latency_ms,
        }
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
/// (`<= 256x256px`, i.e. [`MAX_HARD_NEGATIVE_CROP_PX`]) to `POST /v1/telemetry/vision-negatives`.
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

/// Largest accepted edge, in pixels, of an opt-in vision hard-negative crop.
///
/// This is the single source of truth for the privacy bound on [`VisionHardNegativeRequest`]: the
/// open client's on-device scrubber (`tinycut-sync-client`), the control-plane validator, and the
/// GPU worker's safety pass all source it from here rather than restating a private literal, so the
/// number a crop is refused at cannot drift apart between the layers that enforce it. The bound is a
/// property of the *shared* request contract, not of any one consumer, which is why it lives in the
/// wire crate rather than in the sync client — exactly as [`MAX_CORRECTIONS_PER_BATCH`] does for
/// telemetry batches. A crop at exactly this edge is the largest legal upload; one pixel over is
/// refused by every enforcing layer.
pub const MAX_HARD_NEGATIVE_CROP_PX: u32 = 256;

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

/// Largest accepted characters in one free-text telemetry field.
///
/// The **per-row** counterpart to the two batch-level bounds, and the last of the three that were
/// missing from this contract. [`MAX_CORRECTIONS_PER_BATCH`] bounds how many rows a batch carries
/// and [`MAX_REQUEST_BODY_BYTES`] bounds how many bytes it serializes to; neither says anything
/// about how wide a single row may be. A compatible backend bounds each free-text field too —
/// every [`EditDiff`] text field (`raw_asr`, `llm_draft`, `user_final`) and every
/// [`LabelCorrectionFeedback`] text field (`machine_text`, `user_text`) — and, like the batch
/// bounds, it refuses **the whole batch** rather than trimming one row and accepting the rest.
///
/// That makes this bound the nastiest of the three to guess, because the consequence is not one
/// failed request but a **permanently poisoned queue**. A client that lets one over-wide row into
/// an offline queue asks for the same refusal every sync cycle for the life of the install, and —
/// because a batch is all-or-nothing — that one unsendable row holds up to
/// [`MAX_CORRECTIONS_PER_BATCH`] *healthy* rows in its flush group hostage behind it, forever.
/// The row is not corrupt and the server is not broken; the client simply never asked.
///
/// Counted in **characters**, not bytes: a 4,000-character line of Vietnamese diacritics or emoji
/// is legal, while the same line measured in UTF-8 bytes is not. `tinycut_core_domain::
/// telemetry_text_within_bound` is the check to size against, and `text_diff_unsendable_rows` /
/// `label_correction_unsendable_rows` apply it to a whole batch.
pub const MAX_TELEMETRY_TEXT_CHARS: usize = 4_000;

/// Clock drift a compatible backend tolerates on a telemetry row's `created_at_unix`, in seconds
/// (5 minutes).
///
/// A row stamped more than this far in the past, or further in the future than this, is refused
/// with [`ERROR_CODE_VALIDATION_FAILED`] — and, as with every validation refusal here, **the whole
/// batch** goes with it. The rule exists because a timestamp is what places a correction on the
/// training timeline: a row stamped a decade ago or next year would silently corrupt every
/// recency-weighted merge a model trainer performs, and a client whose clock is off cannot be
/// trusted to stamp the rest correctly either.
///
/// It is published for the same reason [`MAX_TELEMETRY_TEXT_CHARS`] is, and it bites harder: the
/// bound is not a property of the data but of the *device*, so it fails identically for every row
/// in the queue and no amount of retrying helps. A machine whose clock is wrong by an hour does
/// not lose one correction — it loses its whole label-correction queue, non-retriably, with no
/// way to tell from the refusal that the fix is a corrected clock rather than a smaller batch.
/// `tinycut_core_domain::telemetry_timestamp_within_bound` is the check to run before sending.
///
/// Both correction rows carry a stamp and are judged by this one window: a
/// [`LabelCorrectionFeedback::created_at_unix`] and an [`EditDiff::created_at_unix`]. The two
/// differ on one point, and [`telemetry_stamp_violation`] is where the difference is written down:
/// a label-correction row must **always** be stamped, while an unstamped ([`0`]) text diff stays
/// legal so a queue built by a pre-stamp client keeps syncing after the upgrade.
pub const CLOCK_SKEW_TOLERANCE_SECS: u64 = 300;

/// `true` when `text` fits inside [`MAX_TELEMETRY_TEXT_CHARS`], counted in characters.
///
/// A text of exactly [`MAX_TELEMETRY_TEXT_CHARS`] characters fits; one character over does not.
/// Counted in characters rather than bytes so a multi-byte script is measured the way a backend
/// measures it.
pub fn telemetry_text_within_bound(text: &str) -> bool {
    text.chars().count() <= MAX_TELEMETRY_TEXT_CHARS
}

/// Largest number of characters a telemetry batch's **metadata** strings may carry (128).
///
/// [`MAX_TELEMETRY_TEXT_CHARS`] bounds the content a correction *is*; this bounds the strings that
/// *describe* it — [`TextDiffTelemetryBatch::app_version`],
/// [`TextDiffTelemetryBatch::asr_model_version`],
/// [`TextDiffTelemetryBatch::llm_model_version`], [`EditDiff::audio_clip_ref`], the label and
/// version strings of a [`LabelCorrectionFeedback`], and the `app_version` / `model_version` of a
/// [`VisionHardNegativeRequest`]. It deliberately does **not** cover
/// [`TextDiffTelemetryBatch::locale`], [`TextDiffTelemetryBatch::content_domain`] and the same two
/// on [`LabelCorrectionTelemetryBatch`] and every [`LabelCorrectionFeedback`]: those carry an
/// application's own vocabulary, and bounding them would refuse a legitimate locale or a project
/// domain this contract cannot enumerate. They are bounded by the body instead —
/// [`MAX_REQUEST_BODY_BYTES`], on the request as a whole.
///
/// The rule exists because a metadata field is copied onto **every row of the batch** at ingest:
/// one oversized `model_version` on a 500-row batch is not one oversized value, it is five hundred,
/// and unlike a text field — which [`MAX_TELEMETRY_TEXT_CHARS`] keeps finite — nothing else bounded
/// them. A version string is produced by the app's own build, so an unbounded one is not a
/// hypothetical attack but an ordinary accident: a CI build that writes its full commit description
/// into `app_version` would push that description into every telemetry row the device ever sent.
///
/// A compatible backend refuses the **whole batch** with [`ERROR_CODE_VALIDATION_FAILED`] and
/// `details.field` naming the offending field, exactly as it does for
/// [`MAX_TELEMETRY_TEXT_CHARS`]. `tinycut_core_domain::telemetry_field_violation` is the check to
/// size against, and the `*_metadata_violations` functions below apply it to a whole batch.
pub const MAX_TELEMETRY_METADATA_CHARS: usize = 128;

/// Largest number of characters a telemetry **label** may carry (128).
///
/// The label half of a label correction — [`LabelCorrectionFeedback::machine_label`],
/// [`LabelCorrectionFeedback::user_label`] and [`VisionHardNegativeRequest::rejected_label`] — is
/// supervised signal a classifier is trained on, and a classifier's label set is small and fixed.
/// A label of any length at all is therefore not merely wasteful but unusable: it is a row whose
/// training target no model will ever produce, and unlike an over-long text field it cannot be
/// quarantined as "too long to judge" because there is no rule saying how long a label is.
///
/// A compatible backend refuses the **whole batch** with [`ERROR_CODE_VALIDATION_FAILED`], for the
/// same reason and rendered the same way as [`MAX_TELEMETRY_METADATA_CHARS`].
pub const MAX_TELEMETRY_LABEL_CHARS: usize = 128;

/// Largest number of characters an [`EditDiff::audio_clip_ref`] handle may carry (256).
///
/// Wider than [`MAX_TELEMETRY_METADATA_CHARS`] because the field is not free text: it is an opaque
/// pointer into the user's own library, and a client's handle format is its business. It is
/// published at all for the same reason the others are — the reference is copied onto every row.
///
/// The shape half of the rule — *never a URL* — is published as
/// [`audio_clip_ref_violation`] and pinned by
/// [`ERROR_AUDIO_CLIP_REF_URL`](crate::golden::ERROR_AUDIO_CLIP_REF_URL); this constant is only
/// the size half, and the two are checked independently.
pub const MAX_AUDIO_CLIP_REF_CHARS: usize = 256;

/// Wire names of the telemetry batch and row fields the size bounds above are reported under, in a
/// refusal's `details.field`.
///
/// Published for the same reason [`TELEMETRY_FIELD_CREATED_AT_UNIX`] is: a client that recovers
/// from a refusal by reading a `details` key is guessing at the contract otherwise, and the three
/// telemetry endpoints must name a defect the same way.
pub const TELEMETRY_FIELD_APP_VERSION: &str = "app_version";
pub const TELEMETRY_FIELD_ASR_MODEL_VERSION: &str = "asr_model_version";
pub const TELEMETRY_FIELD_LLM_MODEL_VERSION: &str = "llm_model_version";
pub const TELEMETRY_FIELD_MODEL_VERSION: &str = "model_version";
pub const TELEMETRY_FIELD_AUDIO_CLIP_REF: &str = "audio_clip_ref";
pub const TELEMETRY_FIELD_MACHINE_LABEL: &str = "machine_label";
pub const TELEMETRY_FIELD_USER_LABEL: &str = "user_label";
pub const TELEMETRY_FIELD_REJECTED_LABEL: &str = "rejected_label";

/// The wire field names each of the three telemetry ingest contracts puts on the wire, in serde's
/// own spellings and in declaration order.
///
/// The size bounds above say how *big* a field may get; these lists say which fields exist at all.
/// Both halves matter to a backend for the same reason, and the second half is the one that gets
/// missed: `POST /v1/telemetry/*` answers `202 {"accepted": n}`, which is a claim that *n* rows were
/// kept. A row a backend accepts, counts, and then has nowhere to put is a training row the flywheel
/// loses in silence — the client is told it landed, the creator is told their opt-in correction was
/// recorded, and nothing anywhere is wrong in a way a test on either side alone would catch. Only
/// the client knows which fields the contract carries and only the backend knows which columns it
/// has, so the lists are published here and the backend binds its schema to them.
///
/// Two shapes are published per correction endpoint because the two land in different places: the
/// **batch** fields are shared by every row of one upload and are copied onto each row at ingest,
/// while the **row** fields are per-correction. [`VisionHardNegativeRequest`] has no batch
/// envelope — the crop is its own request — so it is published as one list.
///
/// The lists are pinned to serde's own output by [`serde_wire_field_names`] on both sides of the
/// wire: the client's tests compare them to a real serialization, and a backend's persistence tests
/// read the columns off the same function, so a field added to a DTO breaks whichever side is not
/// ready for it rather than quietly falling out of a hand-copied list.
pub const TEXT_DIFF_BATCH_WIRE_FIELDS: &[&str] = &[
    "anonymous_client_id",
    TELEMETRY_FIELD_APP_VERSION,
    TELEMETRY_FIELD_ASR_MODEL_VERSION,
    TELEMETRY_FIELD_LLM_MODEL_VERSION,
    "locale",
    "content_domain",
    "corrections",
];

/// Per-correction fields of [`EditDiff`], the row `POST /v1/telemetry/text-diffs` carries.
pub const TEXT_DIFF_ROW_WIRE_FIELDS: &[&str] = &[
    "raw_asr",
    "llm_draft",
    "user_final",
    "edit_type",
    TELEMETRY_FIELD_AUDIO_CLIP_REF,
    TELEMETRY_FIELD_CREATED_AT_UNIX,
];

/// Batch-level fields of [`LabelCorrectionTelemetryBatch`].
pub const LABEL_CORRECTION_BATCH_WIRE_FIELDS: &[&str] = &[
    "anonymous_client_id",
    TELEMETRY_FIELD_APP_VERSION,
    "locale",
    "content_domain",
    "corrections",
];

/// Per-correction fields of [`LabelCorrectionFeedback`], the row
/// `POST /v1/telemetry/label-corrections` carries.
pub const LABEL_CORRECTION_ROW_WIRE_FIELDS: &[&str] = &[
    "id",
    "feature",
    "correction",
    TELEMETRY_FIELD_MACHINE_LABEL,
    TELEMETRY_FIELD_USER_LABEL,
    "machine_text",
    "user_text",
    "machine_bbox",
    "user_bbox",
    "machine_start_ms",
    "machine_end_ms",
    "user_start_ms",
    "user_end_ms",
    "model_version",
    "machine_confidence",
    "locale",
    "content_domain",
    TELEMETRY_FIELD_CREATED_AT_UNIX,
];

/// Every field [`VisionHardNegativeRequest`] carries. A crop is a request of its own, so there is
/// no batch envelope to separate from the row.
pub const VISION_HARD_NEGATIVE_WIRE_FIELDS: &[&str] = &[
    "anonymous_client_id",
    TELEMETRY_FIELD_APP_VERSION,
    TELEMETRY_FIELD_MODEL_VERSION,
    TELEMETRY_FIELD_REJECTED_LABEL,
    "crop_width",
    "crop_height",
];

/// The keys a serialized DTO actually puts on the wire, as a sorted set.
///
/// A DTO's published field-name list is only as good as its last edit, and the failure mode is
/// quiet: add a field to a struct, update nothing else, and every consumer that read the list keeps
/// compiling and keeps being wrong. This function removes the list from the loop for anyone who can
/// build a value — serialize one and ask serde what it emitted, rather than asking the contract what
/// it claims to send.
///
/// Only the **top level** is walked: a row's nested objects (`NormalizedBox`) and its `Vec` of rows
/// are the row's own business, and a backend stores a nested object whole or not at all. That is the
/// same depth the ingest contracts are bound at, which is why the lists above are flat.
///
/// Every DTO involved answers with `null` for an absent `Option`, because none of them
/// `skip_serializing_if`: the key is on the wire either way, and a column that is allowed to be
/// `NULL` is what makes that round-trip.
pub fn serde_wire_field_names<T: Serialize>(value: &T) -> std::collections::BTreeSet<String> {
    match serde_json::to_value(value) {
        Ok(Value::Object(map)) => map.keys().cloned().collect(),
        Ok(_) => std::collections::BTreeSet::new(),
        // A DTO this crate defines always serializes; an `Err` means a caller passed something
        // that is not a wire DTO at all, and an empty answer is the honest one rather than a panic
        // in a dependency-injected validator.
        Err(_) => std::collections::BTreeSet::new(),
    }
}

/// One bounded string of a telemetry batch that breaks its published bound.
///
/// A batch is refused **whole** over a single one of these, so a client that learns of the defect
/// needs to know which field to fix and — for a row field — which row. `index` is `None` for the
/// batch's own metadata and `Some(row)` for a correction's, exactly as
/// [`TelemetryStampViolation::details`] renders it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelemetryFieldViolation {
    field: &'static str,
    limit: usize,
    chars: usize,
    index: Option<usize>,
}

impl TelemetryFieldViolation {
    /// The offending field's wire name, matching the constant this was reported under.
    pub fn field(self) -> &'static str {
        self.field
    }

    /// The bound that was broken, in characters.
    pub fn limit(self) -> usize {
        self.limit
    }

    /// How many characters the offending string actually carried.
    ///
    /// Carried so a client can say *by how much* it was over rather than only that it was, which is
    /// the difference between "your build string is wrong" and "your build string is three pages
    /// long".
    pub fn chars(self) -> usize {
        self.chars
    }

    /// The offending row, or `None` for the batch's own metadata.
    pub fn index(self) -> Option<usize> {
        self.index
    }

    /// A short human-readable statement of the broken rule, for a refusal `message`.
    ///
    /// Exactly the `message` the official control plane's `validation_failed` envelope carries and
    /// the golden bodies in [`crate::golden`] pin, so a backend rendering the published rule and a
    /// client explaining it locally never quote two sentences for one defect.
    pub fn description(self) -> String {
        format!("{} exceeds {} characters", self.field, self.limit)
    }

    /// The structured `details` object a [`ERROR_CODE_VALIDATION_FAILED`] envelope carries.
    ///
    /// The same `field` / `limit` / `index` keys [`TelemetryStampViolation::details`] and the
    /// [`MAX_TELEMETRY_TEXT_CHARS`] refusal use, so one queue drain reads a whole-batch telemetry
    /// refusal the same way whichever of the rules produced it.
    pub fn details(self) -> Value {
        match self.index {
            Some(index) => serde_json::json!({
                "field": self.field,
                "limit": self.limit,
                "index": index,
            }),
            None => serde_json::json!({ "field": self.field, "limit": self.limit }),
        }
    }
}

/// The published size rule for one bounded telemetry string, as a violation the caller can render.
///
/// `None` is the answer that matters: the string fits its bound, so a batch may carry it. `field`
/// names the wire name a refusal reports it under — one of the
/// [`TELEMETRY_FIELD_APP_VERSION`] and friends — and `index` is `Some(row)` for a correction's
/// field, `None` for the batch's own. Counted in characters, not bytes, for the reason
/// [`MAX_TELEMETRY_TEXT_CHARS`] is.
///
/// This is the **single** rule both a backend's validator and a client's pre-flight call, which is
/// the point: the two sides agreeing on a bound they each wrote themselves is how a published
/// contract drifts into two contracts.
pub fn telemetry_field_violation(
    field: &'static str,
    limit: usize,
    value: &str,
    index: Option<usize>,
) -> Option<TelemetryFieldViolation> {
    let chars = value.chars().count();
    if chars > limit {
        return Some(TelemetryFieldViolation {
            field,
            limit,
            chars,
            index,
        });
    }
    None
}

/// Helper for the batch walkers below: checks one optional string, naming its row.
fn optional_field_violation(
    field: &'static str,
    limit: usize,
    value: Option<&String>,
    index: Option<usize>,
) -> Option<TelemetryFieldViolation> {
    value.and_then(|value| telemetry_field_violation(field, limit, value, index))
}

/// Every published size bound a `POST /v1/telemetry/text-diffs` batch breaks.
///
/// Empty is the answer that matters: as far as this contract can tell the batch is sendable. A
/// non-empty list names the fields to fix before sending, because the refusal is whole-batch and
/// non-retryable — the same argument as [`text_diff_unsendable_rows`], reached by a different rule.
///
/// Checks the batch's own `app_version` / `asr_model_version` / `llm_model_version` against
/// [`MAX_TELEMETRY_METADATA_CHARS`] and every row's `audio_clip_ref` against
/// [`MAX_AUDIO_CLIP_REF_CHARS`]. It does **not** check the content fields —
/// [`text_diff_unsendable_rows`] owns [`MAX_TELEMETRY_TEXT_CHARS`] and the non-empty `user_final`
/// rule for those — and it does not check `locale` / `content_domain`, which carry no published
/// bound.
pub fn text_diff_metadata_violations(
    batch: &TextDiffTelemetryBatch,
) -> Vec<TelemetryFieldViolation> {
    let mut found = Vec::new();
    found.extend(telemetry_field_violation(
        TELEMETRY_FIELD_APP_VERSION,
        MAX_TELEMETRY_METADATA_CHARS,
        &batch.app_version,
        None,
    ));
    found.extend(telemetry_field_violation(
        TELEMETRY_FIELD_ASR_MODEL_VERSION,
        MAX_TELEMETRY_METADATA_CHARS,
        &batch.asr_model_version,
        None,
    ));
    found.extend(optional_field_violation(
        TELEMETRY_FIELD_LLM_MODEL_VERSION,
        MAX_TELEMETRY_METADATA_CHARS,
        batch.llm_model_version.as_ref(),
        None,
    ));
    for (index, correction) in batch.corrections.iter().enumerate() {
        found.extend(optional_field_violation(
            TELEMETRY_FIELD_AUDIO_CLIP_REF,
            MAX_AUDIO_CLIP_REF_CHARS,
            correction.audio_clip_ref.as_ref(),
            Some(index),
        ));
    }
    found
}

/// [`text_diff_metadata_violations`] for `POST /v1/telemetry/label-corrections`.
///
/// Checks the batch's `app_version` against [`MAX_TELEMETRY_METADATA_CHARS`] and, per row,
/// `model_version` against the same bound and both labels against
/// [`MAX_TELEMETRY_LABEL_CHARS`]. A row may carry its own `locale` / `content_domain` overriding
/// the batch's; neither carries a published bound, and neither is checked here.
pub fn label_correction_metadata_violations(
    batch: &LabelCorrectionTelemetryBatch,
) -> Vec<TelemetryFieldViolation> {
    let mut found = Vec::new();
    found.extend(telemetry_field_violation(
        TELEMETRY_FIELD_APP_VERSION,
        MAX_TELEMETRY_METADATA_CHARS,
        &batch.app_version,
        None,
    ));
    for (index, correction) in batch.corrections.iter().enumerate() {
        let row = Some(index);
        found.extend(optional_field_violation(
            TELEMETRY_FIELD_MACHINE_LABEL,
            MAX_TELEMETRY_LABEL_CHARS,
            correction.machine_label.as_ref(),
            row,
        ));
        found.extend(optional_field_violation(
            TELEMETRY_FIELD_USER_LABEL,
            MAX_TELEMETRY_LABEL_CHARS,
            correction.user_label.as_ref(),
            row,
        ));
        found.extend(optional_field_violation(
            TELEMETRY_FIELD_MODEL_VERSION,
            MAX_TELEMETRY_METADATA_CHARS,
            correction.model_version.as_ref(),
            row,
        ));
    }
    found
}

/// [`text_diff_metadata_violations`] for `POST /v1/telemetry/vision-negatives`.
///
/// The single-request endpoint has no rows, so every violation it returns carries no `index`.
/// Checks `app_version` and `model_version` against [`MAX_TELEMETRY_METADATA_CHARS`] and
/// `rejected_label` against [`MAX_TELEMETRY_LABEL_CHARS`]; the crop pixels themselves are bounded
/// by [`MAX_HARD_NEGATIVE_CROP_PX`], which the caller enforces before uploading.
///
/// All three are plain `String` here rather than optional, so an empty one is the only shape this
/// function lets through — and the control plane, not this crate, is what refuses it.
pub fn vision_hard_negative_metadata_violations(
    request: &VisionHardNegativeRequest,
) -> Vec<TelemetryFieldViolation> {
    let mut found = Vec::new();
    found.extend(telemetry_field_violation(
        TELEMETRY_FIELD_APP_VERSION,
        MAX_TELEMETRY_METADATA_CHARS,
        &request.app_version,
        None,
    ));
    found.extend(telemetry_field_violation(
        TELEMETRY_FIELD_MODEL_VERSION,
        MAX_TELEMETRY_METADATA_CHARS,
        &request.model_version,
        None,
    ));
    found.extend(telemetry_field_violation(
        TELEMETRY_FIELD_REJECTED_LABEL,
        MAX_TELEMETRY_LABEL_CHARS,
        &request.rejected_label,
        None,
    ));
    found
}

/// `true` when `created_at_unix` sits inside the [`CLOCK_SKEW_TOLERANCE_SECS`] window around
/// `now_unix`.
///
/// The caller supplies `now_unix` rather than this crate reading the clock, so the check stays
/// deterministic and testable (and `core-domain` stays free of a time source). A stamp of exactly
/// `now_unix ± CLOCK_SKEW_TOLERANCE_SECS` is inside the window; one second further out is not, and
/// a stamp of `0` — the "never stamped" default of a freshly built row — never is.
pub fn telemetry_timestamp_within_bound(created_at_unix: u64, now_unix: u64) -> bool {
    created_at_unix != 0
        && created_at_unix >= now_unix.saturating_sub(CLOCK_SKEW_TOLERANCE_SECS)
        && created_at_unix <= now_unix.saturating_add(CLOCK_SKEW_TOLERANCE_SECS)
}

/// Wire name of a telemetry row's `created_at_unix` in a refusal's `details.field`.
///
/// Published for the same reason [`MODEL_FIELD_DOWNLOAD_URL`] is: a client that recovers from a
/// refusal by reading `details` keys is guessing at the contract otherwise, and the two correction
/// endpoints must name the defect the same way.
pub const TELEMETRY_FIELD_CREATED_AT_UNIX: &str = "created_at_unix";

/// Which published [`CLOCK_SKEW_TOLERANCE_SECS`] rule a telemetry stamp breaks.
///
/// The variants exist so a backend's validator and a client's pre-flight name the **same** broken
/// stamp the same way, exactly as [`CloudBoostRequestViolation`] does for the Cloud Boost handshake
/// floor. "your timestamp was rejected" leaves a creator whose device clock is an hour fast with
/// nothing to act on; "two hours in the future" says to fix the clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelemetryStampViolation {
    /// The stamp is older than `now_unix - CLOCK_SKEW_TOLERANCE_SECS`.
    TooOld,
    /// The stamp is further in the future than `now_unix + CLOCK_SKEW_TOLERANCE_SECS`.
    TooFarInFuture,
}

impl TelemetryStampViolation {
    /// Every variant, in the order a test enumerates them.
    pub const ALL: [Self; 2] = [Self::TooOld, Self::TooFarInFuture];

    /// The dotted wire path this violation belongs to, for a refusal's `details.field`.
    pub fn field(self) -> &'static str {
        TELEMETRY_FIELD_CREATED_AT_UNIX
    }

    /// The stable identifier this violation is reported under — snake_case, unique across
    /// everything the contract reports — for a backend that reports a named `details.reason`.
    pub fn reason(self) -> &'static str {
        match self {
            Self::TooOld => "created_at_too_old",
            Self::TooFarInFuture => "created_at_too_far_in_future",
        }
    }

    /// A short human-readable statement of the broken rule, for a refusal `message`.
    ///
    /// Each description is exactly the `message` the official control plane's `validation_failed`
    /// envelope carries, pinned byte-for-byte by the golden bodies in [`crate::golden`], so a
    /// backend rendering the published rule and a client explaining it locally never quote two
    /// sentences for one defect.
    pub fn description(self) -> &'static str {
        match self {
            Self::TooOld => "created_at_unix is older than the tolerated clock skew",
            Self::TooFarInFuture => {
                "created_at_unix is further in the future than the tolerated clock skew"
            }
        }
    }

    /// The structured `details` object a [`ERROR_CODE_VALIDATION_FAILED`] envelope carries.
    ///
    /// `index` names the offending row when the caller has one — every correction row does, and a
    /// dotted path alone cannot point at one row of a list — and is omitted for `None`.
    pub fn details(self, index: Option<usize>) -> Value {
        match index {
            Some(index) => serde_json::json!({
                "field": self.field(),
                "index": index,
            }),
            None => serde_json::json!({ "field": self.field() }),
        }
    }
}

/// The published [`CLOCK_SKEW_TOLERANCE_SECS`] rule for one telemetry stamp, as a **named**
/// violation.
///
/// `None` is the answer that matters: the stamp is inside the window, or unstamped, so a backend
/// may take the row. A `Some` says which side of the window it fell out of.
///
/// **`0` is unstamped, not wrong.** A stamp of `0` is what an [`EditDiff`] written by a build that
/// predates the field carries — the key is absent on the wire and `#[serde(default)]` supplies it —
/// and refusing it would break every already-deployed client's offline queue the moment a backend
/// upgraded. So a backend treats a `0` text-diff stamp as "no stamp": the row is accepted and dated
/// at ingest, which is what it did before the field existed. A [`LabelCorrectionFeedback`] is the
/// opposite case — its stamp has always been required, and a `0` there is still
/// `validation_failed` — so the two callers read this differently on purpose, and this is the one
/// place that difference is written down rather than left to each validator.
///
/// `now_unix` is the caller's current Unix time in seconds, passed in rather than read from a clock
/// so the rule stays deterministic and `core-domain` stays free of a time source, exactly as
/// [`telemetry_timestamp_within_bound`] does.
pub fn telemetry_stamp_violation(
    created_at_unix: u64,
    now_unix: u64,
) -> Option<TelemetryStampViolation> {
    if created_at_unix == 0 {
        return None;
    }
    if created_at_unix < now_unix.saturating_sub(CLOCK_SKEW_TOLERANCE_SECS) {
        return Some(TelemetryStampViolation::TooOld);
    }
    if created_at_unix > now_unix.saturating_add(CLOCK_SKEW_TOLERANCE_SECS) {
        return Some(TelemetryStampViolation::TooFarInFuture);
    }
    None
}

/// The published opaque-handle rule for [`EditDiff::audio_clip_ref`], as a **named** violation.
///
/// `audio_clip_ref` is an opaque pointer into the user's own library — a client's handle format is
/// its business, and the official control plane copies the handle onto the stored row verbatim.
/// What the contract does publish is the one shape a handle may never have: an absolute URL.
/// A handle that is an `http://` or `https://` URL turns a telemetry row into a pointer at remote
/// media, which is exactly the kind of reference the flywheel must never carry, so the official
/// control plane refuses the whole batch over it and this predicate is the published form of that
/// rule.
///
/// `None` is the answer that matters: the handle is opaque (or absent), so a backend may take the
/// row. A `Some` says the handle is a URL and the batch must be held back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioClipRefViolation {
    /// The handle is an absolute `http://` or `https://` URL (ASCII case-insensitive prefix).
    UrlHandle,
}

impl AudioClipRefViolation {
    /// Every variant, in the order a test enumerates them.
    pub const ALL: [Self; 1] = [Self::UrlHandle];

    /// The dotted wire path this violation belongs to, for a refusal's `details.field`.
    pub fn field(self) -> &'static str {
        TELEMETRY_FIELD_AUDIO_CLIP_REF
    }

    /// The stable identifier this violation is reported under — snake_case, unique across
    /// everything the contract reports — for a backend that reports a named `details.reason`.
    pub fn reason(self) -> &'static str {
        match self {
            Self::UrlHandle => "audio_clip_ref_url",
        }
    }

    /// A short human-readable statement of the broken rule, for a refusal `message`.
    ///
    /// Exactly the `message` the official control plane's `validation_failed` envelope carries,
    /// pinned byte-for-byte by [`ERROR_AUDIO_CLIP_REF_URL`](crate::golden::ERROR_AUDIO_CLIP_REF_URL),
    /// so a backend rendering the published rule and a client explaining it locally never quote
    /// two sentences for one defect.
    pub fn description(self) -> &'static str {
        match self {
            Self::UrlHandle => "audio_clip_ref must be an opaque handle, not a URL",
        }
    }

    /// The structured `details` object a [`ERROR_CODE_VALIDATION_FAILED`] envelope carries.
    ///
    /// `index` names the offending row when the caller has one — every correction row does — and
    /// is omitted for `None`.
    pub fn details(self, index: Option<usize>) -> Value {
        match index {
            Some(index) => serde_json::json!({
                "field": self.field(),
                "index": index,
            }),
            None => serde_json::json!({ "field": self.field() }),
        }
    }
}

/// The published opaque-handle rule for one [`EditDiff::audio_clip_ref`] handle, as a verdict.
///
/// `None` is the answer that matters: the handle is opaque — or the row carries none — so a
/// backend may take the row. A `Some` says the handle is an absolute `http://` or `https://` URL
/// (ASCII case-insensitive prefix match, no trimming — the official control plane's rule verbatim,
/// so publishing it changes nobody's accepted set), and a compatible backend refuses the **whole
/// batch** with [`ERROR_CODE_VALIDATION_FAILED`], non-retryably, through the golden body
/// [`ERROR_AUDIO_CLIP_REF_URL`](crate::golden::ERROR_AUDIO_CLIP_REF_URL).
///
/// The size bound is a different rule, published separately as
/// [`MAX_AUDIO_CLIP_REF_CHARS`]; this predicate says nothing about length. A handle of any other
/// shape — `clip://…`, `r2://…`, a plain local identifier — is legal at any length under the
/// size bound, because the handle format is the client's business.
pub fn audio_clip_ref_violation(reference: &str) -> Option<AudioClipRefViolation> {
    let lowered = reference.to_ascii_lowercase();
    if lowered.starts_with("http://") || lowered.starts_with("https://") {
        Some(AudioClipRefViolation::UrlHandle)
    } else {
        None
    }
}

/// Indices of the corrections of a `POST /v1/telemetry/text-diffs` batch that a compatible backend
/// would refuse on a **published** rule.
///
/// Empty is the answer that matters: it means the batch is sendable as far as this contract can
/// tell, so a queue drain may hand it to the server. A non-empty list names the rows to hold back
/// first — see `tinycut_sync_client::quarantine_text_diff_batch` — because the refusal is
/// whole-batch and non-retryable, and letting one of them through costs the *entire* batch, not
/// just that row.
///
/// Three published rules are checked: the [`MAX_TELEMETRY_TEXT_CHARS`] bound on every free-text
/// field; the non-empty `user_final` rule behind
/// [`ERROR_USER_FINAL_EMPTY`](crate::golden::ERROR_USER_FINAL_EMPTY) — a correction whose final
/// text is empty or whitespace-only is refused wholesale, so a drain holds it back rather than
/// spending the whole flush group on a row the server can never accept. (The rule is reachable
/// from a real gesture: a creator who deletes every word of a cue produces exactly that row.);
/// and the opaque-handle rule behind
/// [`ERROR_AUDIO_CLIP_REF_URL`](crate::golden::ERROR_AUDIO_CLIP_REF_URL) — a row whose
/// `audio_clip_ref` is an absolute URL is refused wholesale too, and a URL in a queue row is
/// reachable from a hand-edited project file or a corrupted local row, so a drain holds it back
/// rather than wedging the whole flush group on a row the server can never accept.
///
/// The third per-row rule — the [`CLOCK_SKEW_TOLERANCE_SECS`] window on
/// [`EditDiff::created_at_unix`] — is **not** checked here and cannot be: this function takes no
/// clock, and a stamp can only be judged against one the caller supplies. Run
/// [`telemetry_stamp_violation`] per row alongside it, which is what
/// `tinycut_sync_client::quarantine_text_diff_batch` does and why that one takes `now_unix` while
/// this one does not.
///
/// A backend may still refuse a batch for reasons no client can pre-check — a semantic rule about
/// a correction's shape, or a policy that changed server-side — and those still arrive as an
/// [`ERROR_CODE_VALIDATION_FAILED`] envelope to be read through [`ApiErrorBody::detail`].
pub fn text_diff_unsendable_rows(batch: &TextDiffTelemetryBatch) -> Vec<usize> {
    batch
        .corrections
        .iter()
        .enumerate()
        .filter(|(_, diff)| {
            !telemetry_text_within_bound(&diff.raw_asr)
                || diff
                    .llm_draft
                    .as_deref()
                    .is_some_and(|draft| !telemetry_text_within_bound(draft))
                || !telemetry_text_within_bound(&diff.user_final)
                || diff.user_final.trim().is_empty()
                || diff
                    .audio_clip_ref
                    .as_deref()
                    .is_some_and(|reference| audio_clip_ref_violation(reference).is_some())
        })
        .map(|(index, _)| index)
        .collect()
}

/// Indices of the corrections of a `POST /v1/telemetry/label-corrections` batch that a compatible
/// backend would refuse on a **published** bound.
///
/// The label-correction counterpart of [`text_diff_unsendable_rows`], and the one check of the two
/// that can condemn a whole queue at once: a device whose clock is outside
/// [`CLOCK_SKEW_TOLERANCE_SECS`] of `now_unix` fails it for *every* row, so a drain that ran this
/// first holds the batch back and reports "your clock is wrong" instead of submitting rows the
/// server will refuse forever.
///
/// `now_unix` is the caller's current Unix time in seconds; it is a parameter rather than a clock
/// read so the check stays deterministic and `core-domain` stays free of a time source.
pub fn label_correction_unsendable_rows(
    batch: &LabelCorrectionTelemetryBatch,
    now_unix: u64,
) -> Vec<usize> {
    batch
        .corrections
        .iter()
        .enumerate()
        .filter(|(_, correction)| {
            !telemetry_timestamp_within_bound(correction.created_at_unix, now_unix)
                || correction
                    .machine_text
                    .as_deref()
                    .is_some_and(|text| !telemetry_text_within_bound(text))
                || correction
                    .user_text
                    .as_deref()
                    .is_some_and(|text| !telemetry_text_within_bound(text))
        })
        .map(|(index, _)| index)
        .collect()
}

/// Largest request body any `/v1` JSON endpoint accepts, in bytes (32 MiB).
///
/// This is the one bound the failure envelope quotes back to the caller and the contract did not
/// used to carry: a body over it is refused **before parsing** with
/// [`ERROR_CODE_PAYLOAD_TOO_LARGE`], whose `details.limit_bytes` names it, and the refusal is
/// **non-retryable** — repeating the same bytes gets the same answer. Every other `/v1` limit is
/// published here so a compatible backend cannot drift from the one the open client sizes against
/// (see [`MAX_PROXY_BYTES`]); this one lived only inside the official control plane, which is
/// exactly the silent divergence the published constants exist to prevent.
///
/// It matters most for the telemetry batches, whose *row* bound is [`MAX_CORRECTIONS_PER_BATCH`]:
/// row count and byte size are independent bounds, and a batch that satisfies the row bound can
/// still clear this one when a correction carries long text or a long opaque
/// [`EditDiff::audio_clip_ref`] handle. [`MAX_CORRECTIONS_PER_BATCH`] alone therefore cannot make
/// an offline-queue flush succeed — `tinycut_sync_client::split_text_diff_batch` and
/// `split_label_correction_batch` drain the queue against **both**.
///
/// Hard-negative crops and Cloud Boost proxies are exempt by construction: they stream to a
/// presigned upload URL and never arrive inline, which is why this ceiling is a few tens of
/// megabytes rather than [`MAX_PROXY_BYTES`].
pub const MAX_REQUEST_BODY_BYTES: u64 = 32 * 1024 * 1024;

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

impl CloudBoostTaskKind {
    /// The stable wire spelling of this task, as it appears in [`CreateCloudBoostJobRequest::task`]
    /// and [`CloudBoostJobResult::task`].
    ///
    /// Published so a backend can name a task in a log line, an error `details` field, or a
    /// diagnostic without re-deriving serde's `snake_case` rule, and so a self-hosted backend's
    /// vocabulary is checkable against the client's instead of guessed at.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Transcribe => "transcribe",
            Self::FixSubtitles => "fix_subtitles",
            Self::DetectPrivacy => "detect_privacy",
        }
    }

    /// The [`CloudBoostTaskKind`] a wire spelling names, or `None` for one this build has never
    /// heard of. Never fails a decode: an unknown task must still reach a caller as an unknown task.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "transcribe" => Some(Self::Transcribe),
            "fix_subtitles" => Some(Self::FixSubtitles),
            "detect_privacy" => Some(Self::DetectPrivacy),
            _ => None,
        }
    }

    /// The payload shape this task's finished job stores, as a human-readable hint for diagnostics.
    pub fn result_payload_hint(self) -> &'static str {
        match self {
            Self::Transcribe | Self::FixSubtitles => "a Transcript",
            Self::DetectPrivacy => "a Vec<RedactionTrack>",
        }
    }
}

// Published bounds of the `POST /v1/jobs/cloud-boost` handshake.
//
// Like `MAX_CORRECTIONS_PER_BATCH` and `MAX_HARD_NEGATIVE_CROP_PX`, these numbers are part of
// the contract rather than one deployment's private: the open client sizes its smart-proxy
// offloading against them — refusing a job the `/v1` service would only refuse later, after the
// proxy was already encoded — and every compatible backend (the official control plane above
// all, which enforces them by re-exporting these very constants) refuses the same way. A bound
// that lived only inside one server could drift from the one every open client build assumes,
// which is exactly the silent divergence these shared constants exist to prevent.

/// Largest smart-proxy upload the handshake accepts, in bytes. 512 MiB covers hours of
/// 48 kbps Opus audio or 720p video; a [`CreateCloudBoostJobRequest::proxy_size_bytes`] above
/// it is refused with `validation_failed`.
pub const MAX_PROXY_BYTES: u64 = 512 * 1024 * 1024;
/// Longest media duration a Cloud Boost job may describe, in milliseconds (6 h). A
/// [`CreateCloudBoostJobRequest::media_duration_ms`] above it is refused with
/// `validation_failed`.
pub const MAX_MEDIA_DURATION_MS: u64 = 6 * 60 * 60 * 1000;
/// Most glossary terms one [`CreateCloudBoostJobRequest::glossary_terms`] may carry; above it
/// the request is refused with `validation_failed`.
pub const MAX_GLOSSARY_TERMS: usize = 64;
/// Longest accepted characters in one [`CreateCloudBoostJobRequest::glossary_terms`] entry;
/// above it the request is refused with `validation_failed`.
pub const MAX_GLOSSARY_TERM_CHARS: usize = 64;

/// Widest [`ShieldConfig::spatial_padding_ratio`] a compatible backend accepts.
///
/// The padding ratio expands a detection box outward as a fraction of its own size, so `1.0` is
/// already "the redaction is as wide as the thing it hides" — beyond that a box covers its own
/// neighbourhood and the export is a blackout rather than a redaction. This is a **ceiling, not a
/// floor**: zero is a legal, deliberate choice (a creator who wants tight boxes gets tight boxes),
/// and the Studio's own stepper spans `0.00`–`0.30`.
///
/// The bound exists because [`CreateCloudBoostJobRequest::shield_config`] is the only field on this
/// contract through which a client can ask a backend to change how *less* carefully it protects a
/// frame, and it was the one Cloud Boost input the contract carried with no published bound at all.
/// The value is not merely typed: a `tinycut-project` import re-reads it from an untrusted file,
/// and a hand-edited `1e30` survives every clamp the Studio applies except the ones published
/// here.
pub const MAX_SPATIAL_PADDING_RATIO: f32 = 1.0;
/// Most [`ShieldConfig::temporal_padding_frames`] a compatible backend accepts (one second at
/// 30 fps).
///
/// The same reasoning as [`MAX_SPATIAL_PADDING_RATIO`], for the frame-count axis: a track extended
/// by millions of frames is not a padded redaction, it is the whole timeline redacted, and the
/// number arrives from the same untrusted places.
///
/// Again a ceiling, not a floor — the Studio's stepper spans `0`–`15`.
pub const MAX_TEMPORAL_PADDING_FRAMES: u32 = 30;

/// Wire name of [`ShieldConfig::spatial_padding_ratio`] in a refusal's `details.field`.
///
/// The dotted path is published so a backend's `details` and a client's error text name the same
/// thing: `details.field` is how a caller recovers from a refusal without string-matching prose,
/// and a config the client sent as one nested object is reported as one path, not two ambiguous
/// bare names.
pub const SHIELD_FIELD_SPATIAL_PADDING_RATIO: &str = "shield_config.spatial_padding_ratio";
/// Wire name of [`ShieldConfig::temporal_padding_frames`] in a refusal's `details.field`.
pub const SHIELD_FIELD_TEMPORAL_PADDING_FRAMES: &str = "shield_config.temporal_padding_frames";
/// Wire name of the detector switches in a refusal's `details.field`.
pub const SHIELD_FIELD_DETECTORS: &str = "shield_config.detectors";
/// `details.reason` of a [`ShieldConfig`] that switches every detector off.
///
/// A `detect_privacy` job that asks a backend to detect nothing is work the service cannot honour:
/// the GPU burns a lease, the client uploads a proxy, and the answer is an empty track list that is
/// indistinguishable from "nothing was found". Refused rather than run, and named by a reason a
/// client can branch on rather than by prose it has to match.
pub const SHIELD_DETAIL_NO_DETECTOR: &str = "no_detector_enabled";

/// Which published [`ShieldConfig`] bound a config breaks.
///
/// The variants exist so both sides can report the *same* problem the same way: the client's
/// pre-flight refuses before it encodes a smart proxy, the server's validator refuses the request,
/// and a caller reading either learns which knob to turn rather than that "the config was bad".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShieldConfigViolation {
    /// [`ShieldConfig::spatial_padding_ratio`] is not finite, is negative, or is above
    /// [`MAX_SPATIAL_PADDING_RATIO`].
    SpatialPaddingRatio,
    /// [`ShieldConfig::temporal_padding_frames`] is above [`MAX_TEMPORAL_PADDING_FRAMES`].
    TemporalPaddingFrames,
    /// Every detector switch is off, so a [`CloudBoostTaskKind::DetectPrivacy`] job has nothing to
    /// run. Only ever reported for that task — a `shield_config` riding an unrelated task is
    /// ignored by both sides, and is nobody's business here.
    NoDetectorEnabled,
}

impl ShieldConfigViolation {
    /// The dotted wire path this violation belongs to, for a refusal's `details.field`.
    pub fn field(self) -> &'static str {
        match self {
            Self::SpatialPaddingRatio => SHIELD_FIELD_SPATIAL_PADDING_RATIO,
            Self::TemporalPaddingFrames => SHIELD_FIELD_TEMPORAL_PADDING_FRAMES,
            Self::NoDetectorEnabled => SHIELD_FIELD_DETECTORS,
        }
    }

    /// A short human-readable statement naming the bound, for a refusal `message`.
    pub fn description(self) -> &'static str {
        match self {
            Self::SpatialPaddingRatio => {
                "spatial_padding_ratio must be finite and within 0.0 to the published ceiling"
            }
            Self::TemporalPaddingFrames => {
                "temporal_padding_frames exceeds the published frame ceiling"
            }
            Self::NoDetectorEnabled => {
                "a detect_privacy job with every detector switched off has nothing to detect"
            }
        }
    }
}

/// The one rule every compatible backend applies to a [`CreateCloudBoostJobRequest::shield_config`].
///
/// `None` is the answer that matters: the config is inside every published bound, so a backend may
/// honour it as sent. A `Some` names the first bound it breaks, so both sides refuse for the same
/// reason and report it under the same `details.field`.
///
/// Deliberately **ceiling-only**. The zero-leak margins are a floor the product guarantees at its
/// defaults, not one a caller must meet: a creator who sets `0.0` padding is asking for tighter
/// boxes, not weaker privacy, and refusing that would take away a deliberate choice. What is not
/// negotiable is a value no redactor could have meant — non-finite, negative, or wide enough to
/// erase the frame around its subject — because that value reaches the wire from places a user
/// never typed it (an imported project file, a hand-edited store row).
///
/// The detector switches are *not* judged here. Whether an all-off config is meaningful depends on
/// the task, which this function does not see; ask [`shield_config_detects_nothing`] alongside it.
pub fn shield_config_violation(cfg: &ShieldConfig) -> Option<ShieldConfigViolation> {
    let ratio = cfg.spatial_padding_ratio;
    if !ratio.is_finite() || ratio < 0.0 || ratio > MAX_SPATIAL_PADDING_RATIO {
        return Some(ShieldConfigViolation::SpatialPaddingRatio);
    }
    if cfg.temporal_padding_frames > MAX_TEMPORAL_PADDING_FRAMES {
        return Some(ShieldConfigViolation::TemporalPaddingFrames);
    }
    None
}

/// `true` when [`shield_config_violation`] finds nothing to refuse.
///
/// The convenience a pre-flight reads: `shield_config_within_bound(&cfg)` rather than matching on
/// an `Option` it has no use for.
pub fn shield_config_within_bound(cfg: &ShieldConfig) -> bool {
    shield_config_violation(cfg).is_none()
}

/// `true` when every detector switch in `cfg` is off.
///
/// Pair it with [`shield_config_violation`] and the task: a [`CloudBoostTaskKind::DetectPrivacy`]
/// job whose config asks for no detection at all is refused with
/// [`SHIELD_DETAIL_NO_DETECTOR`] instead of being dispatched to burn a GPU lease and return an
/// empty track list a client cannot tell from "nothing was found".
pub fn shield_config_detects_nothing(cfg: &ShieldConfig) -> bool {
    !cfg.detect_plates && !cfg.detect_faces && !cfg.detect_screen_pii && !cfg.detect_qr
}

// The published **floor** half of the `POST /v1/jobs/cloud-boost` envelope.
//
// Every bound published above is a *ceiling*: a number the client sizes against so it never builds
// a proxy the backend would refuse. A compatible backend also refuses the opposite end of five
// fields — a value that is absent rather than too large — and until this block existed those
// refusals lived only inside the official control plane. That asymmetry is expensive rather than
// tidy:
//
// * every one of them is a whole-request, **non-retryable** `validation_failed`, and the refusal
//   lands only after the client has already spent minutes encoding the smart proxy, because the
//   proxy build is what produces `proxy_size_bytes` in the first place;
// * two of them are reachable from ordinary faults rather than hand-edited files. `media_duration_ms
//   == 0` is what a media probe that could not read a duration yields, and `proxy_size_bytes == 0`
//   is what a proxy build that wrote nothing yields (a full disk, an encoder that died on the first
//   frame). Neither is a value a user typed; both arrive as "the pipeline produced an empty thing";
// * a `glossary_terms` entry that is empty or nothing but whitespace earns the same refusal as an
//   over-long one, and the glossary is user-entered text stored locally and re-read from a
//   `tinycut-glossary` file on import.
//
// Publishing the rule lets the client run it at the same pre-encode gate as the ceilings, so the
// refusal names the empty field locally instead of surfacing as an opaque rejection after the
// upload was paid for. The wire form of each refusal is pinned by a golden body in
// [`crate::golden`], and the official control plane renders these very variants rather than
// restating a private literal.

/// Wire name of [`CreateCloudBoostJobRequest::locale`] in a refusal's `details.field`.
pub const CLOUD_BOOST_FIELD_LOCALE: &str = "locale";
/// Wire name of [`CreateCloudBoostJobRequest::media_duration_ms`] in a refusal's `details.field`.
pub const CLOUD_BOOST_FIELD_MEDIA_DURATION_MS: &str = "media_duration_ms";
/// Wire name of [`CreateCloudBoostJobRequest::proxy_size_bytes`] in a refusal's `details.field`.
pub const CLOUD_BOOST_FIELD_PROXY_SIZE_BYTES: &str = "proxy_size_bytes";
/// Wire name of [`CreateCloudBoostJobRequest::proxy_content_type`] in a refusal's `details.field`.
pub const CLOUD_BOOST_FIELD_PROXY_CONTENT_TYPE: &str = "proxy_content_type";
/// Wire name of [`CreateCloudBoostJobRequest::glossary_terms`] in a refusal's `details.field`.
///
/// The offending entry is named beside it in `details.index`, the same way a per-row telemetry
/// refusal does: a dotted path alone cannot point at one term of a list.
pub const CLOUD_BOOST_FIELD_GLOSSARY_TERMS: &str = "glossary_terms";

/// Which published [`CreateCloudBoostJobRequest`] floor rule a request breaks.
///
/// The variants exist so the client's pre-flight and a backend's validator name the **same** empty
/// field the same way. A refusal is only actionable if it says which field arrived empty: "the
/// request was invalid" leaves a creator whose proxy build wrote zero bytes with nothing to fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudBoostRequestViolation {
    /// [`CreateCloudBoostJobRequest::locale`] is empty, or nothing but whitespace once trimmed.
    /// The locale is what selects the ASR and subtitle-fix language, so a job without one cannot
    /// be run at all.
    BlankLocale,
    /// [`CreateCloudBoostJobRequest::media_duration_ms`] is `0`.
    ///
    /// A zero-length job has no frames to infer on, and it is what a media probe that could not
    /// read a duration produces rather than a deliberate request. Refused rather than dispatched,
    /// because a worker given a zero duration burns a lease and returns an empty payload a client
    /// cannot tell from "nothing was found".
    ZeroMediaDuration,
    /// [`CreateCloudBoostJobRequest::proxy_size_bytes`] is `0`.
    ///
    /// The same story on the other side of the proxy build: an empty upload is work the service
    /// cannot honour, and the presigned slot it would be pointed at is real storage and real
    /// egress spent on nothing.
    ZeroProxySize,
    /// [`CreateCloudBoostJobRequest::proxy_content_type`] is empty, or nothing but whitespace.
    /// The backend needs the MIME type to pick a decoder before it can read the upload at all.
    BlankProxyContentType,
    /// One [`CreateCloudBoostJobRequest::glossary_terms`] entry is empty or nothing but
    /// whitespace. The index names it, because a list of terms is only actionable when the caller
    /// can find the blank one.
    BlankGlossaryTerm(usize),
}

impl CloudBoostRequestViolation {
    /// The dotted wire path this violation belongs to, for a refusal's `details.field`.
    pub fn field(self) -> &'static str {
        match self {
            Self::BlankLocale => CLOUD_BOOST_FIELD_LOCALE,
            Self::ZeroMediaDuration => CLOUD_BOOST_FIELD_MEDIA_DURATION_MS,
            Self::ZeroProxySize => CLOUD_BOOST_FIELD_PROXY_SIZE_BYTES,
            Self::BlankProxyContentType => CLOUD_BOOST_FIELD_PROXY_CONTENT_TYPE,
            Self::BlankGlossaryTerm(_) => CLOUD_BOOST_FIELD_GLOSSARY_TERMS,
        }
    }

    /// A short human-readable statement of the broken rule, for a refusal `message`.
    ///
    /// Each description is exactly the `message` the official control plane's `validation_failed`
    /// envelope carries, pinned byte-for-byte by the golden bodies in [`crate::golden`], so a
    /// backend rendering the published rule and a client explaining it locally never quote two
    /// sentences for one defect.
    pub fn description(self) -> &'static str {
        match self {
            Self::BlankLocale => "locale must be non-empty",
            Self::ZeroMediaDuration => "media_duration_ms must be greater than zero",
            Self::ZeroProxySize => "proxy_size_bytes must be greater than zero",
            Self::BlankProxyContentType => "proxy_content_type must be non-empty",
            Self::BlankGlossaryTerm(_) => "glossary terms must be non-empty",
        }
    }

    /// The stable identifier this violation is reported under — snake_case, unique across
    /// everything the contract reports.
    ///
    /// The official control plane answers these refusals with the prose [`description`](Self::
    /// description) and a `details.field`, and no `details.reason`; the identifiers are published
    /// so a backend that *does* report a named reason — and any client reading one — can branch on
    /// a machine-matchable value instead of string-matching a sentence, exactly as
    /// [`AnonymousClientIdViolation::reason`] does for the identity rule.
    pub fn reason(self) -> &'static str {
        match self {
            Self::BlankLocale => "locale_blank",
            Self::ZeroMediaDuration => "media_duration_zero",
            Self::ZeroProxySize => "proxy_size_zero",
            Self::BlankProxyContentType => "proxy_content_type_blank",
            Self::BlankGlossaryTerm(_) => "glossary_term_blank",
        }
    }

    /// The structured `details` object a `validation_failed` envelope carries for this violation.
    ///
    /// Always a JSON object with `field`, plus `index` for a glossary entry — the shape the
    /// published golden bodies pin, so a backend rendering it and a client reading it through
    /// [`ApiErrorBody::detail`] agree without either side guessing a key name.
    pub fn details(self) -> Value {
        match self {
            Self::BlankGlossaryTerm(index) => serde_json::json!({
                "field": self.field(),
                "index": index,
            }),
            _ => serde_json::json!({ "field": self.field() }),
        }
    }
}

/// The published floor rule every compatible backend applies to a `POST /v1/jobs/cloud-boost`
/// handshake, as a **named** violation.
///
/// `None` is the answer that matters: no field arrived empty, so a backend may take the request.
/// A `Some` names the **first** floor the request breaks, in the order the official control plane
/// tests them — locale, media duration, proxy size, proxy content type, then the glossary entries
/// in list order — so a client's pre-flight and a backend's validator can never disagree about
/// which refusal one request earns.
///
/// Only the *floor* half of the envelope is judged here. The ceilings
/// ([`MAX_MEDIA_DURATION_MS`], [`MAX_PROXY_BYTES`], [`MAX_GLOSSARY_TERMS`],
/// [`MAX_GLOSSARY_TERM_CHARS`]) and the [`ShieldConfig`] envelope are published separately and are
/// the checks a client runs alongside this one; together the two halves are the whole published
/// rule, and a backend is free to test them in whichever order it likes as long as each one it
/// reports matches a variant here.
///
/// "Empty" means **empty after trimming** surrounding whitespace, matching the rule the official
/// control plane enforces: a locale of `"  "` is as unusable as `""`, and a glossary term of `" \t
/// "` injects nothing into an ASR prompt.
pub fn cloud_boost_request_violation(
    req: &CreateCloudBoostJobRequest,
) -> Option<CloudBoostRequestViolation> {
    if req.locale.trim().is_empty() {
        return Some(CloudBoostRequestViolation::BlankLocale);
    }
    if req.media_duration_ms == 0 {
        return Some(CloudBoostRequestViolation::ZeroMediaDuration);
    }
    if req.proxy_size_bytes == 0 {
        return Some(CloudBoostRequestViolation::ZeroProxySize);
    }
    if req.proxy_content_type.trim().is_empty() {
        return Some(CloudBoostRequestViolation::BlankProxyContentType);
    }
    if let Some(index) = req
        .glossary_terms
        .iter()
        .position(|term| term.trim().is_empty())
    {
        return Some(CloudBoostRequestViolation::BlankGlossaryTerm(index));
    }
    None
}

/// `true` when [`cloud_boost_request_violation`] finds nothing to refuse.
///
/// The convenience a pre-flight reads: `cloud_boost_request_within_bound(&req)` rather than
/// matching on an `Option` it has no use for.
pub fn cloud_boost_request_within_bound(req: &CreateCloudBoostJobRequest) -> bool {
    cloud_boost_request_violation(req).is_none()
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

/// The wire field names of [`CloudBoostJobParameters`], in order.
///
/// Pinned as a constant for the same reason the telemetry field arrays are: a rename on either side
/// changes the wire silently, and "the backend ignored my language setting" is invisible until a
/// user notices their transcript came back in the wrong language.
pub const CLOUD_BOOST_JOB_PARAMETERS_WIRE_FIELDS: &[&str] =
    &["locale", "glossary_terms", "shield_config"];

/// The caller-configured, non-media parameters of one Cloud Boost job.
///
/// `POST /v1/jobs/cloud-boost` carries three fields that describe *what the caller wants done* —
/// [`CreateCloudBoostJobRequest::locale`], [`CreateCloudBoostJobRequest::glossary_terms`] and
/// [`CreateCloudBoostJobRequest::shield_config`] — rather than what the proxy is. Until now nothing
/// published what a compatible backend was supposed to do with them, and a private control plane
/// that validated all three and then dropped them was, by the published contract, *correct*. The
/// consequence was invisible from either repository: a job asked for in French was inferred in the
/// backend's own configured language, a personal glossary was silently ignored, and a shield the
/// user tightened in settings did not change what the detector ran.
///
/// This type names the trio as one thing — the job's **parameters**, as opposed to its media — so
/// the seam has a name on both sides. The remaining three request fields are deliberately *not*
/// members: `task` is already the discriminant the worker routes on, and `proxy_content_type` /
/// `proxy_size_bytes` / `media_duration_ms` describe the upload, which the control plane acts on
/// while minting the slot.
///
/// # Where these may travel
///
/// **The parameters are caller data, and one of them is user text.** [`Self::glossary_terms`] holds
/// the caller's personal glossary verbatim, so this envelope must never be copied onto a channel
/// that is replicated, logged, or readable by an unauthenticated party — a dispatch queue entry or
/// a status snapshot is exactly that. A backend delivers the parameters to the worker that holds a
/// lease over the job and nowhere else, and keeps the queue entry free of them.
///
/// # Absence is not refusal
///
/// Every field except `locale` is optional on the wire. A job created without a shield runs with the
/// backend's own defaults rather than being refused, and an empty `glossary_terms` means "no
/// glossary", never "no glossary field" — which is why `shield_config` is `Option` and the glossary
/// is `#[serde(default)]` rather than required. `locale` is the one field the contract always carries,
/// because it is the one whose absence would make a transcript lie about the language it is in.
// `PartialEq` so a backend can ask whether the parameters it recorded are the ones a request
// described, and not `Eq`: the embedded `ShieldConfig` carries an `f32` padding ratio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct CloudBoostJobParameters {
    /// The locale the caller asked the job to run in (BCP-47, e.g. `vi`, `en-US`).
    ///
    /// A backend that cannot serve it answers `validation_failed` at create time rather than
    /// substituting its own default: the transcript's `locale` field is what the client displays and
    /// what a later local run compares against, so stamping it with the backend's configured language
    /// reports work the caller never asked for.
    pub locale: String,
    /// The caller's personal glossary, verbatim, in the order they configured it.
    ///
    /// At most [`MAX_GLOSSARY_TERMS`] entries, each within [`MAX_TELEMETRY_LABEL_CHARS`]; a batch
    /// over either is `validation_failed`. A backend that cannot carry them to its worker must say so
    /// at create time instead of accepting them and ignoring them.
    #[serde(default)]
    pub glossary_terms: Vec<String>,
    /// The privacy-detection configuration the caller wants, when they set one.
    ///
    /// Only `detect_privacy` reads it; the other task kinds ignore it rather than refusing it, so a
    /// client may keep one configured shield and send it with every job. Bounds are the published
    /// [`ShieldConfig`] ones.
    #[serde(default)]
    pub shield_config: Option<ShieldConfig>,
}

impl CloudBoostJobParameters {
    /// Builds the envelope from the one parameter the contract always carries.
    ///
    /// The glossary and the shield are empty/absent, which is the whole caller configuration of a
    /// job that set neither — the shape [`golden::CLOUD_BOOST_JOB_PARAMETERS_MINIMAL`] pins. This
    /// exists so a backend can name the locale a job runs in without spelling out two `Default`s:
    /// there is deliberately no `Default` impl, because an envelope whose `locale` is the empty
    /// string is a job the contract refuses, and a type that can be built into that state by
    /// forgetting a field would let one slip through.
    pub fn new(locale: impl Into<String>) -> Self {
        Self {
            locale: locale.into(),
            glossary_terms: Vec::new(),
            shield_config: None,
        }
    }

    /// Builds the parameters a [`CreateCloudBoostJobRequest`] describes, dropping the fields that
    /// describe the upload instead of the caller's intent.
    ///
    /// This is the one conversion both sides need: a control plane reads the parameters off the
    /// request it just validated, and a client building a job the other way round gets the same
    /// envelope back out of a request it rendered by hand.
    pub fn from_create_request(request: &CreateCloudBoostJobRequest) -> Self {
        Self {
            locale: request.locale.clone(),
            glossary_terms: request.glossary_terms.clone(),
            shield_config: request.shield_config.clone(),
        }
    }

    /// `true` when the caller configured nothing beyond the locale the handshake always carries.
    ///
    /// A backend uses this to tell "this job asked for no glossary and no shield" from "this job
    /// predated the parameters" without a sentinel value.
    pub fn is_default(&self) -> bool {
        self.glossary_terms.is_empty() && self.shield_config.is_none()
    }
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

/// Builds the `GET /v1/jobs/{job_id}/result` path for a job id.
///
/// The path is published because both sides need to agree on it: the client builds it from a bare
/// [`Uuid`] it recovered from a status snapshot (it has no `stream_path` left after a restart), and
/// a self-hosted backend must serve the same URL a hosted one does.
pub fn cloud_boost_result_path(job_id: Uuid) -> String {
    format!("/v1/jobs/{job_id}/result")
}

/// Stored payload of a finished Cloud Boost job, returned by `GET /v1/jobs/{job_id}/result`.
///
/// This is the **non-streaming** companion to the SSE `result` frame, and it exists because the
/// stream is the only channel that ever carried a payload. A job's output is worth real GPU work
/// and a real upload, so a client that missed the frame must be able to ask for it again instead of
/// re-running the job:
///
/// * the connection dropped right after the worker finished — the snapshot already reads
///   [`CloudBoostJobState::Succeeded`], but the payload was in the frame that never arrived;
/// * the app restarted mid-job, or the job was started on another device — the client holds a
///   `job_id` and can poll [`CloudBoostJobStatus`], which stops at "succeeded" and says nothing
///   about *what* succeeded;
/// * the payload exceeded the client's own [`SseStreamLimits`](#) frame budget on a self-hosted
///   backend, which the client must treat as fatal rather than grow its heap to accommodate.
///
/// A backend answers this endpoint only for a job that has **succeeded**; an unknown id is
/// `job_not_found`, a malformed id is `validation_failed`, and a job that is still queued or
/// processing — or one that failed, so there is no payload to serve — is `conflict`. Both are
/// refusals in the shared failure envelope, so a client reads *"not available yet"* the same way it
/// reads every other rejection rather than as a decode failure.
///
/// The payload itself stays opaque here on purpose. [`CloudBoostJobResult::result`] carries the
/// worker's JSON verbatim, so a backend may serve a task shape this build has never heard of, and a
/// newer client can decode it without a contract change; [`CloudBoostJobResult::payload`] narrows
/// it to the type a [`CloudBoostTaskKind`] publishes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct CloudBoostJobResult {
    /// The job this payload belongs to — the same id the handshake and the status snapshot use.
    pub job_id: Uuid,
    /// The task that produced it, so a caller can tell a transcript from a redaction track list
    /// before decoding, and so a mismatched backend response is detectable rather than surprising.
    pub task: CloudBoostTaskKind,
    /// The worker's payload, verbatim: a [`Transcript`] for [`CloudBoostTaskKind::Transcribe`] and
    /// [`CloudBoostTaskKind::FixSubtitles`], a `Vec<RedactionTrack>` for
    /// [`CloudBoostTaskKind::DetectPrivacy`].
    pub result: Value,
}

impl CloudBoostJobResult {
    /// Builds the published envelope around a stored payload.
    pub fn new(job_id: Uuid, task: CloudBoostTaskKind, result: Value) -> Self {
        Self {
            job_id,
            task,
            result,
        }
    }

    /// `true` when [`Self::result`] carries the payload shape [`Self::task`] publishes.
    ///
    /// A cheap sanity check for a backend that echoed the wrong `task`, or a proxy that answered a
    /// privacy job with someone's transcript: both decode as *some* JSON, and without this check the
    /// mismatch would surface much later as an empty timeline.
    pub fn matches_task_payload(&self) -> bool {
        match self.task {
            CloudBoostTaskKind::Transcribe | CloudBoostTaskKind::FixSubtitles => {
                serde_json::from_value::<Transcript>(self.result.clone()).is_ok()
            }
            CloudBoostTaskKind::DetectPrivacy => {
                serde_json::from_value::<Vec<RedactionTrack>>(self.result.clone()).is_ok()
            }
        }
    }

    /// Decodes the stored payload into the type the caller expects for [`Self::task`].
    ///
    /// The error names both the job and the task, because "the payload did not fit" is otherwise a
    /// dead end: the two realistic causes are a backend serving a shape this build predates, and a
    /// caller asking for a [`Transcript`] out of a `detect_privacy` job.
    pub fn payload<T>(&self) -> Result<T, String>
    where
        T: serde::de::DeserializeOwned,
    {
        serde_json::from_value(self.result.clone()).map_err(|e| {
            format!(
                "cloud boost job {} ({}) returned a payload this client cannot decode as {}: {e}",
                self.job_id,
                self.task.as_str(),
                std::any::type_name::<T>()
            )
        })
    }
}

/// Receipt for `DELETE /v1/jobs/{job_id}`: what a backend actually stopped for one Cloud Boost job.
///
/// This is the missing verb of the job lifecycle. `POST /v1/jobs/cloud-boost` reserves work, the
/// stream and the [`CloudBoostJobStatus`] snapshot report it, and [`CloudBoostJobResult`] reads back
/// what it produced — but until now a client had **no** way to stop work it no longer wants. The
/// only cancellation the `/v1` contract offered was `DELETE /v1/telemetry/me`, which is the wrong
/// tool for the ordinary case: it erases *every* telemetry row for the identity and retires the id,
/// so a user who abandoned one job could not cancel just that job without destroying their opt-in
/// history. The consequences of the missing verb are concrete rather than theoretical:
///
/// * the job stays in the dispatch queue, so a GPU worker still claims it and infers on the proxy
///   the user gave up on — real GPU spend for output nobody will read;
/// * the ephemeral smart proxy stays in the service's temp bucket until the retention failsafe
///   fires, which is longer than the user expects their media to have been deleted;
/// * a Studio that started the job has nothing to point "cancel" at, so the only stop it can offer
///   is "close the app and hope".
///
/// The endpoint is therefore a *narrow* counterpart to erasure: it names one job, leaves telemetry
/// untouched, and reports what it did instead of answering a bare `204`.
///
/// # Authorization
///
/// `GET /v1/jobs/{job_id}` and the stream treat the unguessable UUIDv4 `job_id` as the whole
/// capability, which is right for a *read*. Cancelling is destructive, and a `job_id` leaks far
/// more easily than a secret — it is logged, it rides inside `stream_path`, and it appears in SSE
/// frames and error envelopes — so a compatible backend additionally proves ownership whenever it
/// recorded one: when the job was created with [`ANONYMOUS_CLIENT_ID_HEADER`] (the normal case,
/// since a Cloud Boost client attaches it whenever the caller's identity is known), the cancel must
/// present the **same** id or it earns `anonymous_client_id_mismatch`, and presenting none at all
/// earns `missing_anonymous_client_id`. A capability-only job — created without the header, so no
/// owner was ever recorded — keeps the historical rule and stays cancellable by its `job_id` alone,
/// because there is no identity to contradict.
///
/// # Refusals
///
/// All in the shared failure envelope: a malformed id is `validation_failed` (`400`, the same rule
/// the stream and the result endpoint apply), a well-formed but unknown or purged id is
/// `job_not_found` (`404`, [`golden::ERROR_JOB_NOT_FOUND`]), an identity that does not own the job
/// is `anonymous_client_id_mismatch` / `missing_anonymous_client_id` (`400`), and a job that has
/// already finished is `conflict` (`409`) with `details.status` naming the state it actually reached
/// ([`golden::ERROR_JOB_CANCEL_ALREADY_FINISHED`]) — cancelling a succeeded job would discard a
/// payload the caller may still want, and cancelling a failed one has nothing left to stop.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct CloudBoostJobCancellation {
    /// The job this receipt is about — the same id the handshake and the status snapshot use.
    pub job_id: Uuid,
    /// The state the job is left in. A cancelled job ends as [`CloudBoostJobState::Failed`], which
    /// is exactly what a client still reading the stream sees: the failure update closes that SSE
    /// feed with its terminal `error` frame rather than leaving it open against work that will never
    /// arrive.
    pub status: CloudBoostJobState,
    /// `true` when the job's ephemeral smart proxy was deleted together with the job.
    ///
    /// Read `false` as *unknown*, never as *the media is still there*: the field is
    /// `#[serde(default)]` so a backend answering only `{ "job_id", "status" }` — or one that cannot
    /// yet report the purge — stays compatible with this client instead of failing the whole
    /// receipt, the same tolerance [`TelemetryErasureResponse::objects_purged`] asks for. A backend
    /// that *can* answer it should, because "your uploaded proxy is gone" is the one fact a user
    /// cancelling out of privacy concern actually wants confirmed.
    #[serde(default)]
    pub proxy_purged: bool,
}

impl CloudBoostJobCancellation {
    /// Builds the receipt directly, for a backend rendering it by hand and for tests.
    pub fn new(job_id: Uuid, status: CloudBoostJobState, proxy_purged: bool) -> Self {
        Self {
            job_id,
            status,
            proxy_purged,
        }
    }

    /// `true` when the job is left in a state no further progress can arrive from.
    ///
    /// Lets a caller assert the cancel actually terminated the job instead of trusting a `2xx`: a
    /// backend that answered success while leaving the job `processing` is a bug this check names,
    /// rather than a Studio that keeps spinning on a job the server never stopped.
    pub fn is_terminal(&self) -> bool {
        self.status.is_terminal()
    }
}

/// Response wrapper for `GET /v1/models/manifest`.
pub type ModelManifestResponse = ModelManifest;

/// The model release registry's tier vocabulary, as the served catalog understands it.
///
/// A backend keeps promoted model checkpoints in a release registry keyed by
/// `(model_type, tier, version)`, and only a *promoted* row is ever served. The registry's `tier`
/// answers **who the weights are for**, which is not the question the client's [`DeviceTier`
/// answers: the registry knows nothing about mobile or desktop device classes, only whether a
/// checkpoint is published for on-device download or backs the GPU workers.
///
/// The two vocabularies therefore do not map one-to-one, and the rule that resolves them belongs
/// in the published contract rather than in either side's private code:
///
/// * [`ModelReleaseTier::Local`] weights are published for on-device download, so a promoted local
///   release **may** appear in the manifest a backend serves;
/// * [`ModelReleaseTier::Cloud`] weights back GPU workers and are **never** served to a client, which
///   has no way to run them and no business learning their URLs.
///
/// Publishing the vocabulary lets a backend map a promoted row onto the catalog with
/// [`merge_model_releases`] instead of guessing, and lets a self-hosted backend's catalog be
/// checked against the same rule as the official one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ModelReleaseTier {
    /// Published for on-device download: eligible to appear in a served manifest.
    Local,
    /// Backs the GPU workers: never served to a client.
    Cloud,
}

impl ModelReleaseTier {
    /// Every variant, in registry order.
    pub const ALL: [Self; 2] = [Self::Local, Self::Cloud];

    /// Wire spelling, e.g. `"local"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Cloud => "cloud",
        }
    }

    /// Parses a wire spelling. Unknown values are `None` rather than a silent fallback, so a tier
    /// this build has never heard of is never served by accident.
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|tier| tier.as_str() == raw.trim())
    }

    /// `true` when a release of this tier is published for on-device download and may therefore
    /// appear in the [`ModelManifest`] a backend serves.
    pub fn is_on_device(self) -> bool {
        matches!(self, Self::Local)
    }
}

/// The model release registry's `model_type` vocabulary, mapped onto the client's [`ModelType`].
///
/// The registry names a checkpoint by its *training task* (`subtitle_fixer_llm`); the catalog names
/// it by the *client slot* it fills (`text_fixer`). Both spellings are on the wire — the registry's
/// in its own admin surface, the catalog's in every served manifest — so the translation between
/// them is contract, not implementation detail. A backend that promoted a `subtitle_fixer_llm`
/// checkpoint must serve it under `text_fixer`: the open client's catalog merge matches on the
/// catalog spelling, so a release served under the registry spelling would be ignored and the
/// promotion would never reach a single device while the registry reported success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ModelReleaseTask {
    /// Speech-to-text weights: fills the client's `asr` slot.
    Asr,
    /// The local bilingual subtitle fixer LLM: fills the client's `text_fixer` slot.
    SubtitleFixerLlm,
    /// The legacy aggregate vision-shield bundle tag.
    VisionShield,
}

impl ModelReleaseTask {
    /// Every variant, in registry order.
    pub const ALL: [Self; 3] = [Self::Asr, Self::SubtitleFixerLlm, Self::VisionShield];

    /// Wire spelling, e.g. `"subtitle_fixer_llm"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Asr => "asr",
            Self::SubtitleFixerLlm => "subtitle_fixer_llm",
            Self::VisionShield => "vision_shield",
        }
    }

    /// Parses a wire spelling. Unknown values are `None`, never a fallback to another task: serving
    /// one checkpoint under another task's slot would ship the wrong weights to a device.
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|task| task.as_str() == raw.trim())
    }

    /// The catalog slot ([`ModelType`]) a promoted release of this task fills.
    ///
    /// This is the mapping the registry's own `model_type` cannot express: `subtitle_fixer_llm` is
    /// the training task, [`ModelType::TextFixer`] is the slot the on-device subtitle fixer loads.
    pub fn catalog_slot(self) -> ModelType {
        match self {
            Self::Asr => ModelType::Asr,
            Self::SubtitleFixerLlm => ModelType::TextFixer,
            Self::VisionShield => ModelType::VisionShield,
        }
    }
}

/// Merges promoted release artifacts into the catalog a backend serves.
///
/// `GET /v1/models/manifest` answers with the pinned default catalog ([`default_model_manifest`],
/// mirrored in every open client build) *plus* whatever an operator has promoted since. This is the
/// one place the two meet, and its rules are what make a promotion reach a device:
///
/// 1. **A release replaces the catalog entry for its `model_type`, in place.** Position matters:
///    the open client's own merge (`ModelManager::merge_manifest_specs` in `tinycut-model-hub`)
///    takes the *first* artifact matching a slot, so a promoted release appended *after* the
///    built-in entry would be skipped and every device would keep the built-in weights — while the
///    registry reported the promotion as live.
/// 2. **An empty or zero field never clobbers the entry it replaces** — the same rule the client's
///    merge applies to an override. A release row with a blank `sha256` must not switch digest
///    verification off for its slot, and a `size_bytes` of `0` (the registry stores no blob size)
///    must not erase the pinned size the client shows as a download estimate.
/// 3. **The device tier comes from the catalog, never from the release.** The registry's tier says
///    *who the weights are for* ([`ModelReleaseTier`]); only the catalog knows whether a slot is
///    [`DeviceTier::Mobile`] or [`DeviceTier::Desktop`]. A release therefore cannot move a model
///    between device classes. A release for a slot the catalog does not carry is appended, carrying
///    the tier it names, since there is no entry to inherit one from.
/// 4. **Later releases win**, so a caller may hand over a registry's rows in any order.
///
/// `generated_at_unix` is the caller's: it timestamps the served catalog, not the releases.
pub fn merge_model_releases(base: &ModelManifest, releases: &[ModelArtifact]) -> ModelManifest {
    let mut models = base.models.clone();
    for release in releases {
        match models
            .iter_mut()
            .find(|entry| entry.model_type == release.model_type)
        {
            Some(entry) => {
                // Replace the content the registry owns, keep the tier the catalog owns.
                if !release.version.trim().is_empty() {
                    entry.version = release.version.clone();
                }
                if !release.download_url.trim().is_empty() {
                    entry.download_url = release.download_url.clone();
                }
                if !release.sha256.trim().is_empty() {
                    entry.sha256 = release.sha256.clone();
                }
                if release.size_bytes > 0 {
                    entry.size_bytes = release.size_bytes;
                }
            }
            // A slot the pinned catalog has never carried: append it, tier and all.
            None => models.push(release.clone()),
        }
    }
    ModelManifest {
        generated_at_unix: base.generated_at_unix,
        models,
    }
}

/// Wire name of the [`ModelArtifact`] field an unsafe download URL is reported under.
///
/// Published for the same reason [`SHIELD_FIELD_DETECTORS`] is: a backend that refuses a candidate
/// release URL — or that discovers one already sitting in its registry — must name the field a
/// client would have refused it on, so an operator debugging a promotion and a client reporting a
/// rejected manifest point at the same thing instead of at two spellings of one problem.
pub const MODEL_FIELD_DOWNLOAD_URL: &str = "models[].download_url";

/// Which published [`ModelArtifact`] download-URL rule a URL breaks.
///
/// [`is_safe_model_download_url`] answers the only question most callers have — may this URL be
/// fetched? — and that is the right answer for a fetch path, which must simply refuse. It is the
/// wrong answer at the door that *writes* the URL, though: a backend validating a candidate model
/// release, or an operator reading why a promotion never reached a device, needs to know **which**
/// rule broke, or the only feedback available is a boolean they have to reverse-engineer.
///
/// The variants exist so a backend can enforce this rule and report it in the contract's own words
/// instead of approximating it with a private predicate. That is not pedantry: an approximated rule
/// fails in both directions at once. A private check that forgets the userinfo case accepts a URL
/// every client then refuses — and because [`validate_model_manifest`] refuses the *whole* catalog
/// over one bad artifact, one such row takes the model catalog down for every device while the
/// registry still reports the promotion live. A private check that demands more than the contract
/// (an https-only rule, say) turns a contract-legal self-hosted model server into a dead end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelArtifactUrlViolation {
    /// The URL is empty, or nothing but whitespace.
    Empty,
    /// Whitespace or a control character survives trimming, so the URL could smuggle a separator
    /// or a terminal escape into a log or a shell.
    Whitespace,
    /// No `scheme://` at all — a bare host or a relative path.
    MissingScheme,
    /// `user:pass@host` userinfo, refused on every scheme: it hides the host the weights really
    /// come from and smuggles credentials into a download URL.
    Userinfo,
    /// A scheme was present but named no host.
    MissingHost,
    /// A scheme other than `https` / loopback `http` (`file:`, `ftp:`, `data:`, …).
    SchemeNotAllowed,
    /// `http://` to a non-loopback host: plaintext weights from across the network, which a client
    /// would fetch only from the caller's own machine.
    InsecureHttpHost,
}

impl ModelArtifactUrlViolation {
    /// Every variant, in the order [`model_artifact_url_violation`] tests them.
    ///
    /// Published so a backend — or this crate's own tests — can enumerate the rule instead of
    /// hand-listing it, which is what keeps a newly added variant from shipping without a wire
    /// `reason()`. [`Self::reason`] identifiers are wire contract, so the check that every variant
    /// owns a distinct one belongs next to the enum rather than in one repo's test module.
    pub const ALL: [Self; 7] = [
        Self::Empty,
        Self::Whitespace,
        Self::MissingScheme,
        Self::Userinfo,
        Self::MissingHost,
        Self::SchemeNotAllowed,
        Self::InsecureHttpHost,
    ];

    /// The wire path this violation belongs to, for a refusal's `details.field`.
    pub fn field(self) -> &'static str {
        MODEL_FIELD_DOWNLOAD_URL
    }

    /// The stable `details.reason` identifier this violation is reported under, for a refusal that
    /// carries a machine-readable reason alongside the prose.
    ///
    /// These identifiers **are** the variant names in `snake_case`, and they are part of the wire
    /// contract: a backend puts one in `details.reason`, so a client, an operator's alert rule, or a
    /// dashboard grouping can key on it and a rename here would be a breaking change. `description()`
    /// is the prose for a human and is *not* an identifier — rewording it must stay safe.
    pub fn reason(self) -> &'static str {
        match self {
            Self::Empty => "download_url_empty",
            Self::Whitespace => "download_url_whitespace_or_control",
            Self::MissingScheme => "download_url_missing_scheme",
            Self::Userinfo => "download_url_userinfo",
            Self::MissingHost => "download_url_missing_host",
            Self::SchemeNotAllowed => "download_url_scheme_not_allowed",
            Self::InsecureHttpHost => "download_url_insecure_http_host",
        }
    }

    /// A short human-readable statement naming the broken rule, for a refusal `message`.
    pub fn description(self) -> &'static str {
        match self {
            Self::Empty => "download_url must not be empty",
            Self::Whitespace => {
                "download_url must not contain whitespace or control characters anywhere"
            }
            Self::MissingScheme => "download_url must be an absolute scheme:// URL",
            Self::Userinfo => "download_url must not carry userinfo (user:pass@host) on any scheme",
            Self::MissingHost => "download_url must name a host",
            Self::SchemeNotAllowed => {
                "download_url must be https://, or http:// to a loopback host only"
            }
            Self::InsecureHttpHost => {
                "http:// download_url is allowed only to a loopback host (127.0.0.1, localhost, [::1])"
            }
        }
    }
}

/// The one published rule for a [`ModelArtifact`] download URL, as a **named** violation.
///
/// `None` is the answer that matters: the URL obeys every published rule, so a backend may serve it
/// and a client may fetch it. A `Some` names the first rule it breaks, so a backend refusing a
/// candidate release and a client refusing a served manifest refuse for the same reason and report
/// it under the same [`ModelArtifactUrlViolation::field`].
///
/// [`is_safe_model_download_url`] is this predicate's boolean face, and the two can never disagree:
/// the boolean *is* `is_none()`. Anything enforcing the rule with its own private predicate — which
/// is how a registry ends up accepting a URL no client will load — is a divergence waiting to ship.
pub fn model_artifact_url_violation(raw: &str) -> Option<ModelArtifactUrlViolation> {
    let url = raw.trim();
    if url.is_empty() {
        return Some(ModelArtifactUrlViolation::Empty);
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Some(ModelArtifactUrlViolation::Whitespace);
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return Some(ModelArtifactUrlViolation::MissingScheme);
    };
    let scheme = scheme.to_ascii_lowercase();
    // The authority runs to the first path/query/fragment delimiter.
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // Userinfo is judged before the host, so `https://user:pass@host` is named for the credential
    // smuggle rather than for a host that is in fact present.
    if authority.contains('@') {
        return Some(ModelArtifactUrlViolation::Userinfo);
    }
    // Host = the authority minus an optional `:port`; an IPv6 literal keeps its brackets. An empty
    // authority (`https://`, `file:///etc/passwd`) yields an empty host too.
    let host = match authority.find(']') {
        Some(end) => &authority[..=end],
        None => authority
            .rsplit_once(':')
            .map_or(authority, |(host, _port)| host),
    };
    if host.is_empty() {
        // No host at all. A known scheme that simply has none is the caller's typo; an unknown one
        // is the scheme's problem, and naming that is the more useful refusal.
        return Some(if matches!(scheme.as_str(), "https" | "http") {
            ModelArtifactUrlViolation::MissingHost
        } else {
            ModelArtifactUrlViolation::SchemeNotAllowed
        });
    }
    match scheme.as_str() {
        "https" => None,
        "http"
            if matches!(
                host.to_ascii_lowercase().as_str(),
                "127.0.0.1" | "localhost" | "[::1]"
            ) =>
        {
            None
        }
        "http" => Some(ModelArtifactUrlViolation::InsecureHttpHost),
        _ => Some(ModelArtifactUrlViolation::SchemeNotAllowed),
    }
}

/// The boolean face of the one published safety rule for a model download URL, shared by **every**
/// path that fetches or applies a model catalog or OTA manifest (`/v1/models/manifest`, the locally
/// cached `manifest.json`, and the pinned built-in catalog), so no fetch path can be the one that
/// skips the check.
///
/// The rule, stated structurally (no URL-crate dependency, so `tinycut-core-domain` stays
/// WASM-clean):
///
/// - `https://` to any non-empty host is allowed — the CDN and model-host cases.
/// - `http://` is allowed **only** to a loopback host (`127.0.0.1`, `localhost`, `[::1]`, any
///   port), for a model server on the developer's own machine.
/// - Any other scheme (`file:`, `ftp:`, `data:`, …) is refused.
/// - Userinfo (`user:pass@host`) is refused on **every** scheme: it hides the real host the
///   weights come from and smuggles credentials into a download URL.
/// - Whitespace or control characters anywhere in the URL are refused, so a URL can never carry
///   a smuggled separator or terminal escape into a log or a shell.
///
/// A fetch path wants exactly this boolean — refuse, and move on. A door that *writes* a URL wants
/// [`model_artifact_url_violation`], which answers the same question and names the rule that broke,
/// because the only feedback a boolean gives an operator is one they have to guess at.
pub fn is_safe_model_download_url(raw: &str) -> bool {
    model_artifact_url_violation(raw).is_none()
}

/// The one published validation rule for a [`ModelManifest`] — pinned catalog or OTA update —
/// applied before any of its artifact URLs is fetched or its digests trusted.
///
/// Every fetch path (the `/v1/models/manifest` client, the cached `manifest.json`, and the OTA
/// merge) runs a manifest through this rule, so an artifact can never reach the downloader with
/// a non-HTTPS/non-loopback URL ([`is_safe_model_download_url`]) or a malformed `sha256` field:
/// a digest that is neither empty nor exactly 64 ASCII hex characters could never match a real
/// file, and accepting it would silently switch digest verification off for that model.
/// An empty `sha256` stays legal — it means "unpinned", reported as such by the integrity
/// sweep — while every other malformed digest is refused with the whole manifest.
pub fn validate_model_manifest(manifest: &ModelManifest) -> DomainResult<()> {
    for artifact in &manifest.models {
        // Reported by the published rule rather than by a restated one, so the refusal names the
        // rule that broke — the difference between "fix this URL" and "this URL is bad".
        if let Some(violation) = model_artifact_url_violation(&artifact.download_url) {
            return Err(crate::DomainError::Storage(format!(
                "manifest artifact {:?} has an unsafe {}: {} ({})",
                artifact.model_type,
                violation.field(),
                violation.description(),
                artifact.download_url
            )));
        }
        let sha = artifact.sha256.trim();
        if !sha.is_empty() && (sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit())) {
            return Err(crate::DomainError::Storage(format!(
                "manifest artifact {:?} has invalid sha256 digest length/format",
                artifact.model_type
            )));
        }
    }
    Ok(())
}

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

/// Longest anonymous client id a compatible backend accepts, in characters.
///
/// The anonymous id is the *only* identity the open `/v1` contract carries: it keys every
/// telemetry row, scopes `DELETE /v1/telemetry/me`, and owns a Cloud Boost job so erasure can
/// cancel in-flight work. Any compatible backend therefore bounds the id's shape — and the bound
/// is published here rather than kept private, because a bound a client cannot see is a bound the
/// client only ever discovers by being refused, on **every** identity-carrying endpoint at once:
/// an id one character over this limit — or carrying one character the published charset refuses
/// — earns a non-retryable `validation_failed` that says nothing about which of the client's own
/// calls, queues, or jobs it just poisoned.
///
/// The consequence of guessing the bound wrong lands hardest on the id's one unusual property:
/// it is a credential the client must *persist*. An id corrupted locally — truncated in storage,
/// re-encoded, hand-edited — would otherwise fail every sync cycle forever, with the refusal
/// indistinguishable from a server fault. A published bound lets the client validate the id it is
/// about to present ([`anonymous_client_id_violation`]) and explain, or regenerate, a corrupted
/// one before any request leaves the device.
///
/// Counted in **characters**, after trimming surrounding whitespace — a compatible backend trims
/// before it measures, so padding is removed, not refused — and judged before the charset, so an
/// id breaking both rules is named for its length. The official control plane enforces exactly
/// this number by re-exporting it, and `tinycut-cloud`'s parity tests fail if either side
/// restates a private literal instead.
pub const MAX_ANONYMOUS_CLIENT_ID_CHARS: usize = 128;

/// Which published anonymous-client-id rule an identifier breaks.
///
/// [`anonymous_client_id_violation`] answers `Option` of this because most callers only need the
/// boolean — `None` means the id obeys every published rule, so a compatible backend must accept
/// it and a client may present it. The named variants serve the callers that need to know
/// **which** rule broke: a client whose persisted id fails the check can tell its user the local
/// identity is corrupted (and regenerate it) instead of surfacing an opaque `validation_failed`,
/// and a backend can enforce the published rule and report it in the contract's own words rather
/// than approximating it with a private predicate — an approximated rule fails in both directions
/// at once, accepting ids every compatible client then mishandles, or refusing ids the contract
/// plainly allows.
///
/// The wire form of a refusal is a `validation_failed` envelope whose `message` is the violation's
/// own [`description`](Self::description); `golden::ERROR_ANONYMOUS_ID_TOO_LONG` and
/// `golden::ERROR_ANONYMOUS_ID_ILLEGAL_CHARACTER` pin those bodies byte-for-byte. The one
/// exception is [`Empty`](Self::Empty), which the wire answers with the distinct
/// [`missing_anonymous_client_id`](crate::ERROR_CODE_MISSING_ANONYMOUS_CLIENT_ID) code rather
/// than a validation failure — "present no identity at all" is a different client fault from
/// "present one the contract refuses".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnonymousClientIdViolation {
    /// Empty — or nothing but whitespace, once trimmed. There is no identity to attribute
    /// anything to, so the request is refused before its payload is even read.
    Empty,
    /// Longer than [`MAX_ANONYMOUS_CLIENT_ID_CHARS`] characters once trimmed.
    TooLong,
    /// Carries a character outside the published charset: ASCII letters, digits, and `'-'`,
    /// `'_'`, `'.'`, `':'`. The charset exists so an id can never smuggle a separator, a quote,
    /// or someone's e-mail address into a backend's logs, queries, and object keys — it is a
    /// credential, not free text.
    IllegalCharacter,
}

impl AnonymousClientIdViolation {
    /// Every variant, in the order [`anonymous_client_id_violation`] tests them.
    pub const ALL: [Self; 3] = [Self::Empty, Self::TooLong, Self::IllegalCharacter];

    /// The stable identifier this violation is reported under — snake_case, unique across
    /// everything the contract reports, so a backend, a client, and an issue tracker can all
    /// point at the same thing without quoting prose that is free to improve.
    ///
    /// The official control plane answers these refusals with the prose `message` pinned by the
    /// golden bodies and no `details.reason`; the identifiers are published so a backend that
    /// *does* report a named reason, and any client reading one, branches on a machine-matchable
    /// value instead of string-matching a sentence.
    pub fn reason(self) -> &'static str {
        match self {
            Self::Empty => "anonymous_client_id_empty",
            Self::TooLong => "anonymous_client_id_too_long",
            Self::IllegalCharacter => "anonymous_client_id_illegal_character",
        }
    }

    /// A short human-readable statement of the broken rule, for a refusal `message`.
    ///
    /// For [`TooLong`](Self::TooLong) and [`IllegalCharacter`](Self::IllegalCharacter) this is
    /// exactly the `message` the official control plane's `validation_failed` envelope carries,
    /// pinned byte-for-byte by `golden::ERROR_ANONYMOUS_ID_TOO_LONG` and
    /// `golden::ERROR_ANONYMOUS_ID_ILLEGAL_CHARACTER`. [`Empty`](Self::Empty) has no wire
    /// `message` of its own — the wire answers it with the `missing_anonymous_client_id` code
    /// and its own sentence — so this variant's description is for a client explaining the fault
    /// locally.
    pub fn description(self) -> String {
        match self {
            Self::Empty => "anonymous client id must not be empty".to_string(),
            Self::TooLong => {
                format!("anonymous client id exceeds {MAX_ANONYMOUS_CLIENT_ID_CHARS} characters")
            }
            Self::IllegalCharacter => {
                "anonymous client id may only contain letters, digits, '-', '_', '.', ':'"
                    .to_string()
            }
        }
    }
}

/// The published anonymous-client-id rule, as a **named** violation.
///
/// `None` is the answer that matters: the id obeys every published rule, so a compatible backend
/// must accept it. Otherwise the variant names the **first** published rule the id breaks, in the
/// order [`AnonymousClientIdViolation::ALL`] declares — trim, emptiness, length, then charset —
/// so a client, the official control plane, and this crate's tests can never disagree about which
/// refusal an id earns.
///
/// Checks run on the id **after trimming** surrounding whitespace, and length counts
/// **characters**, matching the rule every compatible backend enforces: a padded id is accepted
/// with its padding removed, and a multi-byte id is judged by characters, not bytes.
pub fn anonymous_client_id_violation(raw: &str) -> Option<AnonymousClientIdViolation> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(AnonymousClientIdViolation::Empty);
    }
    if trimmed.chars().count() > MAX_ANONYMOUS_CLIENT_ID_CHARS {
        return Some(AnonymousClientIdViolation::TooLong);
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return Some(AnonymousClientIdViolation::IllegalCharacter);
    }
    None
}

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
    use crate::{
        CorrectionKind, DeviceTier, EditDiff, EditType, FeatureArea, LabelCorrectionFeedback,
        RedactionKind,
    };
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
    const GOLDEN_NO_DETAILS: &str = crate::golden::ERROR_VALIDATION_NO_DETAILS;
    /// Sourced from the published golden body rather than re-typed: the cloud's parity suite pins
    /// `crate::golden::ERROR_CLOUD_BOOST_LOCALE_BLANK` byte-for-byte, so this fixture and the
    /// server's refusal cannot drift apart without failing one of the two suites.
    const GOLDEN_WITH_FIELD: &str = crate::golden::ERROR_CLOUD_BOOST_LOCALE_BLANK;
    /// Sourced from the published golden body, not re-typed: this fixture used to quote a 25 MiB
    /// limit that no compatible backend served while the control plane enforced 32 MiB, so the two
    /// suites agreed with each other and with neither server.
    const GOLDEN_WITH_DETAILS: &str = crate::golden::ERROR_REQUEST_BODY_TOO_LARGE;
    /// Sourced from the published golden body, not re-typed: the control plane's parity suite pins
    /// its live unknown-job `404` to `crate::golden::ERROR_JOB_NOT_FOUND` byte-for-byte, so this
    /// fixture and the server's refusal cannot drift apart on the message or the `details.job_id`
    /// key without failing one of the two suites.
    const GOLDEN_JOB_NOT_FOUND: &str = crate::golden::ERROR_JOB_NOT_FOUND;
    const GOLDEN_UNAVAILABLE: &str = crate::golden::ERROR_SERVICE_UNAVAILABLE;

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

    /// The published identity bound is pinned: widening or narrowing it changes what every
    /// compatible backend accepts, so it moves only as a deliberate contract change — and the
    /// golden bodies that quote it (`golden::ERROR_ANONYMOUS_ID_TOO_LONG`) move with it, by the
    /// drift test in `golden`.
    #[test]
    fn the_published_anonymous_id_bound_is_stable() {
        assert_eq!(MAX_ANONYMOUS_CLIENT_ID_CHARS, 128);
    }

    /// The metadata and label bounds move only as a deliberate contract change, and the golden body
    /// that quotes them (`golden::ERROR_TELEMETRY_METADATA_TOO_LONG`) moves with them.
    #[test]
    fn the_published_telemetry_size_bounds_are_stable() {
        assert_eq!(MAX_TELEMETRY_METADATA_CHARS, 128);
        assert_eq!(MAX_TELEMETRY_LABEL_CHARS, 128);
        assert_eq!(MAX_AUDIO_CLIP_REF_CHARS, 256);
    }

    #[test]
    fn telemetry_field_violation_is_inclusive_and_counts_characters() {
        let at_bound = "\u{00e9}".repeat(MAX_TELEMETRY_METADATA_CHARS);
        assert_eq!(
            telemetry_field_violation(
                TELEMETRY_FIELD_APP_VERSION,
                MAX_TELEMETRY_METADATA_CHARS,
                &at_bound,
                None,
            ),
            None,
            "exactly the bound must fit"
        );

        // The same string one character longer, still multi-byte: the bound counts characters, so
        // UTF-8 byte length is not the measure.
        let over = format!("{at_bound}\u{00e9}");
        let violation = telemetry_field_violation(
            TELEMETRY_FIELD_APP_VERSION,
            MAX_TELEMETRY_METADATA_CHARS,
            &over,
            Some(3),
        )
        .expect("one character over the bound must be refused");
        assert_eq!(violation.field(), TELEMETRY_FIELD_APP_VERSION);
        assert_eq!(violation.limit(), MAX_TELEMETRY_METADATA_CHARS);
        assert_eq!(violation.chars(), MAX_TELEMETRY_METADATA_CHARS + 1);
        assert_eq!(violation.index(), Some(3));
        assert_eq!(
            violation.description(),
            "app_version exceeds 128 characters"
        );
        assert!(
            over.len() > over.chars().count(),
            "this test must use a multi-byte script"
        );
    }

    #[test]
    fn telemetry_violation_details_render_the_published_keys() {
        let none = telemetry_field_violation(
            TELEMETRY_FIELD_APP_VERSION,
            MAX_TELEMETRY_METADATA_CHARS,
            &"v".repeat(MAX_TELEMETRY_METADATA_CHARS + 1),
            None,
        )
        .expect("over the bound");
        assert_eq!(
            serde_json::to_value(none.details()).unwrap(),
            serde_json::json!({ "field": "app_version", "limit": 128 }),
            "a batch-level field carries no index"
        );

        let row = telemetry_field_violation(
            TELEMETRY_FIELD_AUDIO_CLIP_REF,
            MAX_AUDIO_CLIP_REF_CHARS,
            &"r".repeat(MAX_AUDIO_CLIP_REF_CHARS + 1),
            Some(7),
        )
        .expect("over the bound");
        assert_eq!(
            serde_json::to_value(row.details()).unwrap(),
            serde_json::json!({
                "field": "audio_clip_ref",
                "limit": 256,
                "index": 7,
            }),
        );
    }

    /// A batch is refused whole over one oversized metadata string, so the walkers must find it in
    /// both the batch's own fields and every correction's — a row field the walker skips is a
    /// refusal the client cannot pre-check, which is the entire point of publishing the rule.
    #[test]
    fn metadata_violations_walk_the_batch_and_every_row() {
        let mut batch = text_diff_batch(vec![text_diff("a", None, "a"), text_diff("b", None, "b")]);
        batch.app_version = "v".repeat(MAX_TELEMETRY_METADATA_CHARS + 1);
        let found = text_diff_metadata_violations(&batch);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].field(), TELEMETRY_FIELD_APP_VERSION);
        assert_eq!(found[0].index(), None);

        batch.app_version = "1.0.0".to_string();
        batch.llm_model_version = Some("l".repeat(MAX_TELEMETRY_METADATA_CHARS + 1));
        let found = text_diff_metadata_violations(&batch);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].field(), TELEMETRY_FIELD_LLM_MODEL_VERSION);

        // The row's own handle, on the second row: `index` is what a drain would act on.
        batch.llm_model_version = None;
        batch.corrections[1].audio_clip_ref = Some("r".repeat(MAX_AUDIO_CLIP_REF_CHARS + 1));
        let found = text_diff_metadata_violations(&batch);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].field(), TELEMETRY_FIELD_AUDIO_CLIP_REF);
        assert_eq!(found[0].index(), Some(1));

        // A clean batch finds nothing, so the pre-check never blocks a drain on its own.
        let clean = text_diff_batch(vec![text_diff("a", None, "a")]);
        assert!(text_diff_metadata_violations(&clean).is_empty());
    }

    #[test]
    fn label_correction_violations_are_found_and_cleared() {
        let mut batch = label_correction_batch(vec![
            label_correction(Some("a"), 1_700_000_000),
            label_correction(Some("b"), 1_700_000_000),
        ]);
        batch.app_version = "v".repeat(MAX_TELEMETRY_METADATA_CHARS + 1);
        batch.corrections[0].machine_label = Some("m".repeat(MAX_TELEMETRY_LABEL_CHARS + 1));
        batch.corrections[1].user_label = Some("u".repeat(MAX_TELEMETRY_LABEL_CHARS + 1));
        batch.corrections[1].model_version = Some("w".repeat(MAX_TELEMETRY_METADATA_CHARS + 1));

        let found = label_correction_metadata_violations(&batch);
        let fields: Vec<(&str, Option<usize>)> =
            found.iter().map(|v| (v.field(), v.index())).collect();
        assert_eq!(
            fields,
            vec![
                (TELEMETRY_FIELD_APP_VERSION, None),
                (TELEMETRY_FIELD_MACHINE_LABEL, Some(0)),
                (TELEMETRY_FIELD_USER_LABEL, Some(1)),
                (TELEMETRY_FIELD_MODEL_VERSION, Some(1)),
            ],
            "every broken field must be reported, batch metadata before the rows"
        );

        let clean = label_correction_batch(vec![label_correction(Some("a"), 1_700_000_000)]);
        assert!(label_correction_metadata_violations(&clean).is_empty());

        // The single-request endpoint has no rows, so nothing it reports carries an `index`.
        let mut negative = VisionHardNegativeRequest {
            anonymous_client_id: "anon-1".to_string(),
            app_version: "1.0.0".to_string(),
            model_version: "yolo-v1".to_string(),
            rejected_label: "person".to_string(),
            crop_width: 256,
            crop_height: 256,
        };
        assert!(vision_hard_negative_metadata_violations(&negative).is_empty());
        negative.rejected_label = "r".repeat(MAX_TELEMETRY_LABEL_CHARS + 1);
        negative.model_version = "m".repeat(MAX_TELEMETRY_METADATA_CHARS + 1);
        let found = vision_hard_negative_metadata_violations(&negative);
        assert_eq!(found.len(), 2);
        assert!(
            found.iter().all(|v| v.index().is_none()),
            "a single request has no rows to index"
        );
    }

    #[test]
    fn anonymous_id_violation_reasons_are_stable_and_distinct() {
        let mut seen: Vec<&str> = Vec::new();
        for violation in AnonymousClientIdViolation::ALL {
            let reason = violation.reason();
            assert!(
                !reason.is_empty()
                    && reason
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit()),
                "unstable violation reason: {reason:?}"
            );
            assert!(
                !seen.contains(&reason),
                "violation reasons must be distinct: {reason:?}"
            );
            seen.push(reason);
        }
    }

    /// The id shapes the contract accepts, and the ones it refuses by name. UUIDs first: the
    /// anonymous id the Tauri shell persists (`Uuid::new_v4()`) must be legal under any backend
    /// that honours this contract — a rule that refused the reference client's own id would be a
    /// rule against itself.
    #[test]
    fn the_published_identity_rule_accepts_uuids_and_refuses_by_name() {
        for legal in [
            "5f2b1c9e-3a4d-4c8b-9f1a-2d7e6b5c4a3b",
            "6f1e0d9c-8b7a-4c6d-9e5f-3a2b1c0d9e8f",
            "anon-42",
            "anon.client_1:prod",
            "  anon-42  ", // trimmed before it is measured, never refused for its padding
        ] {
            assert_eq!(
                anonymous_client_id_violation(legal),
                None,
                "{legal:?} must be legal under the published rule"
            );
        }

        // The bound is inclusive: exactly MAX_ANONYMOUS_CLIENT_ID_CHARS characters fits, one more
        // does not.
        let exactly = "a".repeat(MAX_ANONYMOUS_CLIENT_ID_CHARS);
        assert_eq!(anonymous_client_id_violation(&exactly), None);
        assert_eq!(
            anonymous_client_id_violation(&format!("{exactly}a")),
            Some(AnonymousClientIdViolation::TooLong)
        );

        // Emptiness is judged after trimming, so whitespace-only is "no identity", not a charset
        // violation.
        assert_eq!(
            anonymous_client_id_violation(""),
            Some(AnonymousClientIdViolation::Empty)
        );
        assert_eq!(
            anonymous_client_id_violation("   "),
            Some(AnonymousClientIdViolation::Empty)
        );

        // Length is judged before charset, so an oversized id carrying an illegal character is
        // named for its length — the order the enforced rule runs in, pinned so a backend, this
        // crate, and tinycut-cloud can never disagree about which refusal an id earns.
        let oversized_junk = "a".repeat(MAX_ANONYMOUS_CLIENT_ID_CHARS - 1) + "@a";
        assert_eq!(
            anonymous_client_id_violation(&oversized_junk),
            Some(AnonymousClientIdViolation::TooLong)
        );

        // Separators, quotes, injection attempts, and PII carriers are refused outright.
        for illegal in [
            "anon id",
            "user@example.com",
            "anon/id",
            "anon\\id",
            "anon'; DROP TABLE jobs--",
            "anon+plus",
            "anon=eq",
            "anon%pct",
        ] {
            assert_eq!(
                anonymous_client_id_violation(illegal),
                Some(AnonymousClientIdViolation::IllegalCharacter),
                "{illegal:?} must be refused by the published charset"
            );
        }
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
        let golden = crate::golden::VERSION_PROBE;
        let info: ServerVersionInfo =
            serde_json::from_str(golden).expect("golden probe must decode");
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
        let forward: ServerVersionInfo =
            serde_json::from_str(r#"{"protocol_version":"v1","build":"2026.1","region":"local"}"#)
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
    fn a_connection_report_turns_the_probe_answer_into_a_verdict() {
        // A compatible answer keeps the backend's own version string and names the tag this
        // client implements beside it.
        let ok = BackendConnectionReport::from_version_info(&ServerVersionInfo::new("v1"), 42);
        assert!(ok.compatible);
        assert_eq!(ok.protocol_version, "v1");
        assert_eq!(ok.expected_protocol_version, PROTOCOL_VERSION);
        assert_eq!(ok.latency_ms, 42);

        // A foreign tag is a successful probe with `compatible: false`, never a lost report.
        let foreign = BackendConnectionReport::from_version_info(&ServerVersionInfo::new("v2"), 7);
        assert!(!foreign.compatible);
        assert_eq!(foreign.protocol_version, "v2");

        // And the verdict round-trips as JSON so the UI receives it through the typed bindings.
        let json = serde_json::to_string(&ok).unwrap();
        let back: BackendConnectionReport = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ok);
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
            Some(MAX_REQUEST_BODY_BYTES),
            "the 413 body must name the published request-body ceiling, not a figure of its own"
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

        let failed: CloudBoostJobStatus = serde_json::from_str(GOLDEN_JOB_STATUS_FAILED).unwrap();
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
        let ok: CloudBoostJobStatus = serde_json::from_str(GOLDEN_JOB_STATUS_PROCESSING).unwrap();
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

    /// The exact bodies `tinycut-cloud`'s `DELETE /v1/jobs/{job_id}` handler renders, transcribed
    /// as golden fixtures. The first is the shape this change publishes; the second is what a
    /// backend that cannot yet report the purge answers, and must stay compatible.
    const GOLDEN_JOB_CANCELLATION: &str = r#"{"job_id":"9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e","status":"failed","proxy_purged":true}"#;
    const GOLDEN_JOB_CANCELLATION_NO_PURGE: &str =
        r#"{"job_id":"9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e","status":"failed"}"#;

    /// The published cancellation receipt decodes, and re-encodes to exactly the bytes a compatible
    /// backend was told to render.
    #[test]
    fn golden_job_cancellation_round_trips() {
        let receipt: CloudBoostJobCancellation =
            serde_json::from_str(GOLDEN_JOB_CANCELLATION).expect("golden receipt must decode");
        assert_eq!(
            receipt.job_id.to_string(),
            "9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e"
        );
        assert_eq!(receipt.status, CloudBoostJobState::Failed);
        assert!(receipt.proxy_purged);
        assert!(
            receipt.is_terminal(),
            "a cancelled job is terminal, so a client can assert the stop actually happened"
        );
        assert_eq!(
            serde_json::to_string(&receipt).expect("encodes"),
            GOLDEN_JOB_CANCELLATION,
            "the published receipt must equal CloudBoostJobCancellation's canonical encoding"
        );
    }

    /// `proxy_purged` is optional on the read side: a backend that answers only `{job_id, status}`
    /// — the shape a deploy that has not caught up with this change renders — still parses, rather
    /// than turning a successful cancel into a client-visible decode failure.
    #[test]
    fn golden_job_cancellation_tolerates_a_missing_purge_flag() {
        let receipt: CloudBoostJobCancellation =
            serde_json::from_str(GOLDEN_JOB_CANCELLATION_NO_PURGE).expect("decodes");
        assert_eq!(receipt.status, CloudBoostJobState::Failed);
        assert!(
            !receipt.proxy_purged,
            "an absent flag reads as `false` — unknown, never as proof the media survives"
        );
    }

    /// The wire field set of the receipt, pinned exactly. This is a brand-new type, so nothing
    /// already-deployed can break on it — the point of pinning is the opposite direction: a later
    /// rename of `job_id`, `status`, or `proxy_purged` breaks here instead of quietly breaking every
    /// backend that started rendering these keys.
    #[test]
    fn the_job_cancellation_wire_shape_is_pinned() {
        let receipt = CloudBoostJobCancellation::new(
            Uuid::parse_str("9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e").unwrap(),
            CloudBoostJobState::Failed,
            true,
        );
        let wire = serde_json::to_value(&receipt).expect("serializes");
        let object = wire.as_object().expect("an object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["job_id", "proxy_purged", "status"],
            "the published receipt is exactly these three keys"
        );
        // The `status` is the same snake_case code the snapshot and the SSE frames use, so a client
        // branching on one string works for all three.
        assert_eq!(object["status"], json!("failed"));
    }

    /// The `202 Accepted` body `tinycut-cloud`'s telemetry handlers render, transcribed as golden
    /// fixtures. `GOLDEN_INGEST_PARTIAL` is the interesting one: a backend that stored less than it
    /// was sent, which is exactly the case a caller must not read as "all queued".
    const GOLDEN_INGEST_ALL: &str = crate::golden::TELEMETRY_INGEST_RECEIPT;
    const GOLDEN_INGEST_PARTIAL: &str = r#"{"accepted":1}"#;
    /// A backend that answers a bare `202` with no body shape at all.
    const GOLDEN_INGEST_EMPTY_OBJECT: &str = r#"{}"#;
    /// The exact envelope `tinycut-cloud`'s correction validators render for an over-limit batch.
    /// Transcribed in the order the control plane actually emits — `details` is a `serde_json::Map`,
    /// which serializes its keys sorted — so comparing these bytes literally also holds. The `limit`
    /// inside `details` must equal [`MAX_CORRECTIONS_PER_BATCH`], which the test below asserts, so
    /// widening the server's bound without republishing it fails this suite.
    const GOLDEN_BATCH_TOO_LARGE: &str = crate::golden::ERROR_BATCH_TOO_LARGE;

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
    fn the_request_body_ceiling_is_pinned() {
        // The body ceiling is the bound the `413` envelope quotes back at the caller, so it is an
        // identifier like every other published limit rather than one deployment's tuning knob:
        // moving it here means the control plane, the client's splitter and both repos' golden
        // fixtures move together or not at all. Pinning the number is what makes that reviewable.
        assert_eq!(
            MAX_REQUEST_BODY_BYTES,
            32 * 1024 * 1024,
            "the /v1 request-body ceiling is published; changing it is a contract change"
        );
        // A body ceiling is a *byte* bound and the batch bound above is a *row* bound. Neither
        // implies the other, and a client that checked only rows could still send a body the
        // server refuses whole and non-retryably — which is why both are published.
        assert!(
            MAX_REQUEST_BODY_BYTES > MAX_CORRECTIONS_PER_BATCH as u64,
            "the two bounds are independent; this only guards against an absurd pairing"
        );
    }

    #[test]
    fn the_hard_negative_crop_bound_is_pinned() {
        // The privacy bound is a property of the shared contract, so it is published once and every
        // enforcing layer sources it from here: the client's on-device scrubber, the control-plane
        // validator, and the GPU worker's safety pass. Pinning the number means a widened or narrowed
        // bound fails here rather than silently letting a crop past (or over-refusing) one layer.
        assert_eq!(
            MAX_HARD_NEGATIVE_CROP_PX, 256,
            "the hard-negative privacy bound is published; changing it is a contract change"
        );

        // A request sized exactly to the bound is well-formed and survives a serde round trip
        // unchanged, so the published ceiling describes a real, encodable upload rather than a dead
        // limit no client can actually reach.
        let req = VisionHardNegativeRequest {
            anonymous_client_id: "77777777-7777-7777-7777-777777777777".into(),
            app_version: "0.1.0".into(),
            model_version: "rtdetrv2-r18-plate".into(),
            rejected_label: "license_plate".into(),
            crop_width: MAX_HARD_NEGATIVE_CROP_PX,
            crop_height: MAX_HARD_NEGATIVE_CROP_PX,
        };
        let json = serde_json::to_string(&req).unwrap();
        let back: VisionHardNegativeRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);
        assert_eq!(back.crop_width, MAX_HARD_NEGATIVE_CROP_PX);
        assert_eq!(back.crop_height, MAX_HARD_NEGATIVE_CROP_PX);
    }

    /// The `201 Created` slot body `POST /v1/telemetry/vision-negatives` answers with, pinned the
    /// same way every other per-response shape is. [`VisionHardNegativeUploadResponse`] mints a
    /// fresh `upload_id` and a fresh presigned `upload_url` per call, so — like the Cloud Boost
    /// create response, the job-status snapshot, the job-result envelope and the SSE progress
    /// frame — it is pinned by a **typed round trip that asserts the exact key set** rather than a
    /// frozen literal: a literal could only ever test against an `upload_id` no real server would
    /// emit. The client reads this shape in `tinycut-sync-client`'s hard-negative upload path and
    /// `tinycut-cloud` renders it from the very same DTO, so a key renamed, added, or dropped
    /// fails this suite instead of surfacing later as a slot the client cannot read — the same
    /// silent-divergence door the published constants and golden bodies exist to close.
    #[test]
    fn the_hard_negative_upload_slot_wire_shape_is_pinned() {
        let upload_id = Uuid::parse_str("9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e").unwrap();
        let slot = VisionHardNegativeUploadResponse {
            upload_id,
            upload_url: "https://tinycut-flywheel.r2.tinycut-cloud.internal/staging/hard-negatives/9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e?x-tinycut-slot=token"
                .into(),
            // A representative slot lifetime; the value itself is per-deployment, the *key* and
            // its numeric type are what the contract publishes.
            expires_in_secs: 300,
        };

        // The published slot is exactly these three keys — no more, no fewer. A backend that starts
        // sending a fourth key, or drops one of these, fails here rather than silently changing
        // what the client reads back.
        let wire = serde_json::to_value(&slot).expect("serializes");
        let object = wire.as_object().expect("an object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["expires_in_secs", "upload_id", "upload_url"],
            "the published slot is exactly these three keys"
        );

        // `upload_id` rides the wire as the hyphenated UUID *string*, not an array of bytes or a
        // bare integer, so a client parsing it as a string keeps working across serde/uuid versions.
        assert_eq!(object["upload_id"], json!(upload_id.to_string()));

        // A decode into the published DTO and back is byte-stable: the shape the client reads is
        // exactly the shape a compatible backend writes, with no key reordering or type drift.
        let canonical = serde_json::to_string(&slot).unwrap();
        let decoded: VisionHardNegativeUploadResponse =
            serde_json::from_str(&canonical).expect("canonical slot decodes");
        assert_eq!(decoded, slot);
        assert_eq!(
            serde_json::to_string(&decoded).unwrap(),
            canonical,
            "re-encoding a decoded slot must reproduce the canonical bytes"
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
        let bare: TelemetryIngestReceipt =
            serde_json::from_str(GOLDEN_INGEST_EMPTY_OBJECT).unwrap();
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
        for golden in [
            GOLDEN_INGEST_ALL,
            GOLDEN_INGEST_PARTIAL,
            GOLDEN_INGEST_EMPTY_OBJECT,
        ] {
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
    const GOLDEN_ERASURE_ROWS: &str = crate::golden::TELEMETRY_ERASURE_RECEIPT;
    const GOLDEN_ERASURE_WITH_OBJECTS: &str =
        r#"{"erased":true,"records_deleted":1,"objects_purged":1}"#;
    const GOLDEN_ERASURE_NOTHING: &str = crate::golden::TELEMETRY_ERASURE_RECEIPT_NOTHING;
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

    /// The Cloud Boost job handshake, transcribed as golden fixtures shared with `tinycut-cloud`.
    ///
    /// A job is created with `CreateCloudBoostJobRequest`, acknowledged with
    /// `CreateCloudBoostJobResponse`, and progressed with `JobProgressEvent` SSE frames — the three
    /// DTOs whose wire shape the open client and the control plane must agree on, because the client
    /// *parses* the response and the frames into these very types at runtime
    /// (`CloudBoostBackend::run_job_with_progress`). A field renamed, added, or dropped on either
    /// side would keep both crates compiling (they share these types) while breaking a deployed
    /// client's parse, so each body is pinned here and mirrored in
    /// `tinycut-cloud/control-plane/tests/v1_wire_parity.rs`, which asserts the served bodies decode
    /// into these exact shapes.
    ///
    /// The `job_id` and presigned `upload_url` are minted per request, so the response and progress
    /// fixtures pin the field set, types, and a representative value rather than a real one; the
    /// request is wholly the client's to send, so it is pinned as the exact POST body.
    /// Sourced from the shared golden so the open client and `tinycut-cloud` pin one copy of the
    /// create-request body rather than two that a human keeps identical. See
    /// [`crate::golden::CLOUD_BOOST_CREATE_REQUEST`].
    const GOLDEN_CREATE_REQUEST: &str = crate::golden::CLOUD_BOOST_CREATE_REQUEST;
    const GOLDEN_CREATE_RESPONSE: &str = r#"{"job_id":"9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e","upload_url":"https://tinycut-cloud-temp.r2.dev/cloud-boost/proxies/9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e?X-Amz-Algorithm=AWS4-HMAC-SHA256","upload_expires_in_secs":300,"stream_path":"/v1/jobs/9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e/stream"}"#;
    const GOLDEN_PROGRESS_FRAME: &str = r#"{"job_id":"9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e","stage":"transcribing","percent":60,"message":"whisper-base"}"#;

    /// The exact body the client POSTs to `/v1/jobs/cloud-boost` decodes into the published DTO and
    /// re-renders unchanged, so a field the control plane does not know about cannot slip in or out.
    #[test]
    fn golden_create_request_round_trips_through_json() {
        let request: CreateCloudBoostJobRequest =
            serde_json::from_str(GOLDEN_CREATE_REQUEST).expect("golden create request must decode");
        assert_eq!(request.task, CloudBoostTaskKind::Transcribe);
        assert_eq!(request.locale, "vi-VN");
        assert_eq!(request.media_duration_ms, 600_000);
        assert_eq!(request.glossary_terms, vec!["TinyCut".to_string()]);
        assert!(
            request.shield_config.is_none(),
            "a transcribe job carries no privacy config"
        );

        // Re-rendering reproduces the golden key for key (values and key set), so a renamed, added,
        // or dropped field fails here rather than shipping a body the server rejects.
        let rendered = serde_json::to_value(&request).unwrap();
        let expected: serde_json::Value = serde_json::from_str(GOLDEN_CREATE_REQUEST).unwrap();
        assert_eq!(
            rendered, expected,
            "the wire shape drifted from {GOLDEN_CREATE_REQUEST}"
        );

        // And a serialize/parse cycle is stable, so an upgrade cannot quietly reshape the body.
        // (`CreateCloudBoostJobRequest` deliberately does not implement `PartialEq`, so the cycle is
        // pinned through the rendered JSON rather than the struct.)
        let rendered_str = serde_json::to_string(&request).unwrap();
        let again: CreateCloudBoostJobRequest = serde_json::from_str(&rendered_str).unwrap();
        assert_eq!(rendered_str, serde_json::to_string(&again).unwrap());
    }

    /// A `detect_privacy` job carries a nested `ShieldConfig`, and a job that omits the key entirely
    /// still decodes — `shield_config` and `glossary_terms` are `#[serde(default)]`, so an older
    /// client's body stays readable by a newer server.
    #[test]
    fn a_create_request_carries_a_shield_config_only_when_a_task_needs_one() {
        let privacy: CreateCloudBoostJobRequest = serde_json::from_str(
            r#"{"task":"detect_privacy","locale":"vi-VN","media_duration_ms":12000,"proxy_content_type":"video/mp4","proxy_size_bytes":84000000,"glossary_terms":[],"shield_config":{"detect_plates":true,"detect_faces":true,"detect_screen_pii":false,"detect_qr":true,"blur_style":"gaussian","spatial_padding_ratio":0.1,"temporal_padding_frames":3}}"#,
        )
        .expect("a detect_privacy request decodes");
        assert_eq!(privacy.task, CloudBoostTaskKind::DetectPrivacy);
        let shield = privacy
            .shield_config
            .expect("a privacy job carries its config");
        assert!(shield.detect_plates && shield.detect_faces && shield.detect_qr);
        assert!(!shield.detect_screen_pii);
        assert_eq!(shield.temporal_padding_frames, 3);
        assert_eq!(shield.spatial_padding_ratio, 0.1);

        // The same DTO reads a body with neither optional key present.
        let bare: CreateCloudBoostJobRequest = serde_json::from_str(
            r#"{"task":"transcribe","locale":"en-US","media_duration_ms":1000,"proxy_content_type":"audio/ogg","proxy_size_bytes":16}"#,
        )
        .expect("a body without the optional keys still decodes");
        assert!(bare.shield_config.is_none());
        assert!(bare.glossary_terms.is_empty());
    }

    /// The `201 Created` body the control plane answers is the very `CreateCloudBoostJobResponse`
    /// the client parses in `run_job_with_progress`: exactly these four keys, no more.
    #[test]
    fn golden_create_response_decodes_into_the_published_dto() {
        let response: CreateCloudBoostJobResponse = serde_json::from_str(GOLDEN_CREATE_RESPONSE)
            .expect("golden create response must decode");
        assert_eq!(
            response.job_id.to_string(),
            "9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e"
        );
        assert_eq!(response.upload_expires_in_secs, 300);
        assert_eq!(
            response.stream_path,
            "/v1/jobs/9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e/stream"
        );

        let rendered = serde_json::to_value(&response).unwrap();
        let expected: serde_json::Value = serde_json::from_str(GOLDEN_CREATE_RESPONSE).unwrap();
        assert_eq!(
            rendered, expected,
            "the wire shape drifted from {GOLDEN_CREATE_RESPONSE}"
        );

        // Exactly the four published keys: a server-internal field must not leak into the handshake,
        // and a renamed one must not go unnoticed (the value comparison above already fails on that).
        let mut keys: Vec<&String> = rendered.as_object().expect("object").keys().collect();
        keys.sort();
        let mut expected_keys = vec![
            "job_id",
            "stream_path",
            "upload_expires_in_secs",
            "upload_url",
        ];
        expected_keys.sort();
        assert_eq!(
            keys, expected_keys,
            "the handshake exposed an unexpected key set"
        );
    }

    /// One SSE `progress` frame's `data:` payload is the `JobProgressEvent` the client's SSE parser
    /// reads on every update, with `percent` a `u8` and all four keys present.
    #[test]
    fn golden_progress_frame_decodes_into_the_published_dto() {
        let event: JobProgressEvent =
            serde_json::from_str(GOLDEN_PROGRESS_FRAME).expect("golden progress frame must decode");
        assert_eq!(
            event.job_id.to_string(),
            "9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e"
        );
        assert_eq!(event.stage, "transcribing");
        assert_eq!(event.percent, 60);
        assert_eq!(event.message, "whisper-base");

        let rendered = serde_json::to_value(&event).unwrap();
        let expected: serde_json::Value = serde_json::from_str(GOLDEN_PROGRESS_FRAME).unwrap();
        assert_eq!(
            rendered, expected,
            "the wire shape drifted from {GOLDEN_PROGRESS_FRAME}"
        );
    }

    /// The result-retrieval endpoint, transcribed as golden fixtures shared with `tinycut-cloud`.
    ///
    /// `GET /v1/jobs/{job_id}/result` is the only way to read a finished job's payload *without*
    /// reopening the SSE stream, so its envelope is pinned exactly like the handshake DTOs above:
    /// the client parses it into this type and the control plane renders it, and a key renamed on
    /// either side would keep both crates compiling while breaking a deployed client's parse.
    ///
    /// `result` is the worker's payload verbatim — the very `Transcript` / `Vec<RedactionTrack>` the
    /// stream's `result` frame carries — so these fixtures double as the pinned shape of both
    /// payloads. The `job_id` is the one the other handshake fixtures use, keeping one job's whole
    /// wire history in a single readable id.
    const GOLDEN_JOB_ID: &str = "9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e";
    const GOLDEN_RESULT_TRANSCRIPT: &str = r#"{"job_id":"9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e","task":"transcribe","result":{"locale":"vi-VN","asr_model_version":"whisper-base-q5_1","llm_model_version":"qwen2.5-0.5b-instruct-q4_k_m","segments":[{"id":"3c8f6a1b-7d2e-4c9a-b1f0-2e5d8a4c6b71","start_ms":1200,"end_ms":3400,"raw_asr":"xin chào","llm_draft":"Xin chào","text":"Xin chào","speaker":"S1","words":[{"word":"Xin","start_ms":1200,"end_ms":1800,"confidence":0.97},{"word":"chào","start_ms":1800,"end_ms":3400,"confidence":0.95}]}]}}"#;
    const GOLDEN_RESULT_REDACTIONS: &str = r#"{"job_id":"9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e","task":"detect_privacy","result":[{"track_id":1,"kind":"license_plate","enabled":true,"whitelisted":false,"keyframes":[{"frame_index":0,"bbox":{"x":0.42,"y":0.61,"w":0.18,"h":0.09},"confidence":0.93}]}]}"#;
    const GOLDEN_RESULT_FIX_SUBTITLES: &str = r#"{"job_id":"9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e","task":"fix_subtitles","result":{"locale":"vi-VN","asr_model_version":"whisper-base-q5_1","llm_model_version":null,"segments":[]}}"#;

    /// Both published payload shapes decode out of the envelope, and the envelope round-trips
    /// unchanged, so a renamed key fails here rather than in a deployed client.
    #[test]
    fn golden_job_results_decode_into_the_published_dto() {
        let transcript: CloudBoostJobResult = serde_json::from_str(GOLDEN_RESULT_TRANSCRIPT)
            .expect("golden transcript result must decode");
        assert_eq!(transcript.job_id.to_string(), GOLDEN_JOB_ID);
        assert_eq!(transcript.task, CloudBoostTaskKind::Transcribe);
        assert!(
            transcript.matches_task_payload(),
            "a transcribe result must carry a Transcript"
        );

        // The opaque payload narrows to the type the task publishes, and the decoded transcript is
        // the real one — not merely *some* JSON that happens to parse.
        let decoded: Transcript = transcript.payload().expect("transcript payload decodes");
        assert_eq!(decoded.locale, "vi-VN");
        assert_eq!(decoded.segments.len(), 1);
        assert_eq!(decoded.segments[0].text, "Xin chào");
        assert_eq!(decoded.segments[0].words.len(), 2);

        let redactions: CloudBoostJobResult = serde_json::from_str(GOLDEN_RESULT_REDACTIONS)
            .expect("golden redaction result must decode");
        assert_eq!(redactions.task, CloudBoostTaskKind::DetectPrivacy);
        assert!(
            redactions.matches_task_payload(),
            "a detect_privacy result must carry a track list"
        );
        let tracks: Vec<RedactionTrack> = redactions.payload().expect("track list decodes");
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].kind, RedactionKind::LicensePlate);
        assert_eq!(tracks[0].keyframes[0].frame_index, 0);

        for golden in [GOLDEN_RESULT_TRANSCRIPT, GOLDEN_RESULT_REDACTIONS] {
            let parsed: CloudBoostJobResult =
                serde_json::from_str(golden).expect("golden result must decode");
            let rendered = serde_json::to_value(&parsed).unwrap();
            let expected: serde_json::Value = serde_json::from_str(golden).unwrap();
            assert_eq!(rendered, expected, "the wire shape drifted from {golden}");
        }
    }

    /// The envelope carries exactly three keys. `result` is nested rather than the body being the
    /// bare payload, because a client must be able to tell *which task* a payload belongs to before
    /// decoding it — a transcript and a track list are both arrays-of-objects at a glance, and a
    /// misrouted one would otherwise decode into an empty timeline instead of an error.
    #[test]
    fn a_job_result_exposes_exactly_the_published_key_set() {
        let parsed: CloudBoostJobResult =
            serde_json::from_str(GOLDEN_RESULT_FIX_SUBTITLES).expect("golden result must decode");
        assert_eq!(parsed.task, CloudBoostTaskKind::FixSubtitles);

        let rendered = serde_json::to_value(&parsed).unwrap();
        let mut keys: Vec<&String> = rendered.as_object().expect("object").keys().collect();
        keys.sort();
        let mut expected_keys = vec!["job_id", "result", "task"];
        expected_keys.sort();
        assert_eq!(
            keys, expected_keys,
            "the result exposed an unexpected key set"
        );
    }

    /// A backend that answers with a payload the task does not publish is caught by the check rather
    /// than surfacing later as an empty timeline, and a decode into the wrong type is an error that
    /// names both the job and the task instead of a bare serde message.
    #[test]
    fn a_result_whose_payload_does_not_match_its_task_is_detectable() {
        let mismatched: CloudBoostJobResult =
            serde_json::from_str(GOLDEN_RESULT_REDACTIONS).unwrap();
        // Right envelope, wrong task: the payload is a track list, not the Transcript `transcribe`
        // publishes.
        let relabelled = CloudBoostJobResult::new(
            mismatched.job_id,
            CloudBoostTaskKind::Transcribe,
            mismatched.result.clone(),
        );
        assert!(
            !relabelled.matches_task_payload(),
            "a track list is not a Transcript"
        );
        let err = relabelled
            .payload::<Transcript>()
            .expect_err("the wrong payload type must not decode silently");
        assert!(
            err.contains(GOLDEN_JOB_ID) && err.contains("transcribe"),
            "the decode error must name the job and the task, got: {err}"
        );

        // An empty segment list is still a valid `fix_subtitles` transcript, so a job that polished
        // nothing must not read as a shape mismatch.
        let empty: CloudBoostJobResult = serde_json::from_str(GOLDEN_RESULT_FIX_SUBTITLES).unwrap();
        assert!(empty.matches_task_payload());
        assert!(empty.payload::<Transcript>().is_ok());
    }

    /// The task vocabulary is stable snake_case on the wire, and the published path builder agrees
    /// with the URLs both sides route.
    #[test]
    fn the_task_vocabulary_and_result_path_are_pinned() {
        for task in [
            CloudBoostTaskKind::Transcribe,
            CloudBoostTaskKind::FixSubtitles,
            CloudBoostTaskKind::DetectPrivacy,
        ] {
            let spelling = task.as_str();
            assert_eq!(
                CloudBoostTaskKind::parse(spelling),
                Some(task),
                "{spelling} must round-trip through parse"
            );
            assert!(
                spelling.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "unstable task spelling: {spelling:?}"
            );
            // The wire spelling and serde's spelling must not drift apart.
            assert_eq!(
                serde_json::to_string(&task).unwrap(),
                format!("\"{spelling}\""),
                "as_str drifted from the serde spelling of {task:?}"
            );
        }
        assert_eq!(CloudBoostTaskKind::parse("subtitle_fixer"), None);

        assert_eq!(
            cloud_boost_result_path(Uuid::parse_str(GOLDEN_JOB_ID).unwrap()),
            "/v1/jobs/9f1b0c2e-54a4-4a5b-8f2f-6a3d0f0c1d2e/result",
            "the result path is part of the published /v1 contract"
        );
    }

    /// The published Cloud Boost handshake bounds, pinned to the numbers every deployment
    /// enforces today. `tinycut-cloud`'s control plane re-exports these constants instead of
    /// restating literals, and its `test_contract_parity.py` fails if either side grows a private
    /// copy — so editing a value here is a contract change that must be mirrored server-side,
    /// not a silent drift.
    #[test]
    fn the_published_cloud_boost_bounds_pin_the_enforced_numbers() {
        assert_eq!(MAX_PROXY_BYTES, 512 * 1024 * 1024);
        assert_eq!(MAX_MEDIA_DURATION_MS, 6 * 60 * 60 * 1000);
        assert_eq!(MAX_GLOSSARY_TERMS, 64);
        assert_eq!(MAX_GLOSSARY_TERM_CHARS, 64);
        assert_eq!(MAX_SPATIAL_PADDING_RATIO, 1.0);
        assert_eq!(MAX_TEMPORAL_PADDING_FRAMES, 30);
    }

    /// The `shield_config` envelope: ceiling-only, and never a floor.
    ///
    /// Both halves matter. The ceiling is what the contract existed to publish — a
    /// `spatial_padding_ratio` of `1e30` reaches the wire from an imported project file, not from a
    /// deliberate keystroke, and no backend can have meant it. The absence of a floor is equally a
    /// decision: `0.0` is what the Studio's own stepper allows, and refusing it would take away a
    /// creator's choice to run tight boxes rather than protect them more.
    #[test]
    fn the_shield_padding_ceiling_is_a_ceiling_and_never_a_floor() {
        use crate::{ShieldConfig, ShieldConfigViolation};

        let tight = ShieldConfig {
            spatial_padding_ratio: 0.0,
            temporal_padding_frames: 0,
            ..ShieldConfig::default()
        };
        assert!(
            shield_config_within_bound(&tight),
            "zero padding is a deliberate creator choice, not a violation"
        );
        // The Studio's own steppers span 0.00-0.30 and 0-15, so every value the settings UI can
        // produce is inside the published envelope. A bound the official client cannot generate is
        // a bound that only ever refuses compliant clients.
        let studio_widest = ShieldConfig {
            spatial_padding_ratio: 0.3,
            temporal_padding_frames: 15,
            ..ShieldConfig::default()
        };
        assert!(shield_config_within_bound(&studio_widest));

        let wide_ratio = ShieldConfig {
            spatial_padding_ratio: MAX_SPATIAL_PADDING_RATIO,
            ..ShieldConfig::default()
        };
        assert!(
            shield_config_within_bound(&wide_ratio),
            "exactly the ceiling is inclusive, like every other bound here"
        );
        assert_eq!(
            shield_config_violation(&ShieldConfig {
                spatial_padding_ratio: MAX_SPATIAL_PADDING_RATIO * 2.0,
                ..ShieldConfig::default()
            }),
            Some(ShieldConfigViolation::SpatialPaddingRatio)
        );

        // A hand-edited project file can carry these, and `f32` decodes them happily.
        for absurd in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.05] {
            assert_eq!(
                shield_config_violation(&ShieldConfig {
                    spatial_padding_ratio: absurd,
                    ..ShieldConfig::default()
                }),
                Some(ShieldConfigViolation::SpatialPaddingRatio),
                "{absurd} must not reach a backend as a padding ratio"
            );
        }

        assert_eq!(
            shield_config_violation(&ShieldConfig {
                temporal_padding_frames: MAX_TEMPORAL_PADDING_FRAMES + 1,
                ..ShieldConfig::default()
            }),
            Some(ShieldConfigViolation::TemporalPaddingFrames)
        );
    }

    /// A config that asks for no detection at all is the one `shield_config` value that turns a
    /// `detect_privacy` job into a no-op, and it is reported by a published reason rather than by
    /// prose a client has to match.
    ///
    /// The detector switches are judged by their own predicate rather than inside
    /// [`shield_config_violation`]: whether an all-off config is meaningful depends on the task,
    /// which the padding rule has no business reading. A `transcribe` job carrying the same config
    /// is nobody's business and stays legal.
    #[test]
    fn an_all_detectors_off_config_is_recognized_separately_from_the_padding_bounds() {
        use crate::ShieldConfig;

        let nothing_on = ShieldConfig {
            detect_plates: false,
            detect_faces: false,
            detect_screen_pii: false,
            detect_qr: false,
            ..ShieldConfig::default()
        };
        assert!(shield_config_detects_nothing(&nothing_on));
        // Its padding is still perfectly legal, which is exactly why the two checks are separate.
        assert!(shield_config_within_bound(&nothing_on));

        for detector in [
            "detect_plates",
            "detect_faces",
            "detect_screen_pii",
            "detect_qr",
        ] {
            let mut cfg = nothing_on.clone();
            match detector {
                "detect_plates" => cfg.detect_plates = true,
                "detect_faces" => cfg.detect_faces = true,
                "detect_screen_pii" => cfg.detect_screen_pii = true,
                _ => cfg.detect_qr = true,
            }
            assert!(
                !shield_config_detects_nothing(&cfg),
                "{detector} alone is a detector the job can honour"
            );
        }

        // The default config detects three things and is the shape every Cloud Boost job ships.
        assert!(!shield_config_detects_nothing(&ShieldConfig::default()));
    }

    /// A catalog as a backend serves it before any promotion, transcribed as a golden fixture:
    /// the two slots a release registry can fill, in the order [`default_model_manifest`] emits
    /// them. Key order and whitespace are the decoder's problem, not this test's — what is pinned
    /// is the field set and the two spellings each side reads.
    const GOLDEN_CATALOG: &str = r#"{"generated_at_unix":1765411200,"models":[{"model_type":"asr","tier":"mobile","version":"whisper-base-q5_1","download_url":"https://cdn.tinycut.test/asr/ggml-base-q5_1.bin","sha256":"422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898","size_bytes":59707625},{"model_type":"text_fixer","tier":"mobile","version":"qwen2.5-0.5b-instruct-q4_k_m","download_url":"https://cdn.tinycut.test/fixer/Qwen2.5-0.5B-Instruct-Q4_K_M.gguf","sha256":"6eb923e7d26e9cea28811e1a8e852009b21242fb157b26149d3b188f3a8c8653","size_bytes":397808192}]}"#;

    /// A promoted release as the registry stores it: `tier` is the *registry's* vocabulary
    /// (`local` = published for on-device download), and `size_bytes` is absent because the
    /// registry stores no blob size.
    const GOLDEN_PROMOTED_RELEASE: &str = r#"{"model_type":"asr","tier":"mobile","version":"whisper-large-v3-q5_1","download_url":"https://models.tinycut.app/asr/1.4.0/model.bin","sha256":"ab71830b10d8c793e21e716ff2e1dcd0fb47af0f7b16305b3b17197fe15e55bc","size_bytes":0}"#;

    const GOLDEN_CATALOG_SHA_TEXT_FIXER: &str =
        "6eb923e7d26e9cea28811e1a8e852009b21242fb157b26149d3b188f3a8c8653";

    fn golden_catalog() -> ModelManifest {
        serde_json::from_str(GOLDEN_CATALOG).expect("golden catalog must decode")
    }

    fn golden_release() -> ModelArtifact {
        serde_json::from_str(GOLDEN_PROMOTED_RELEASE).expect("golden release must decode")
    }

    #[test]
    fn manifest_download_urls_allow_https_and_loopback_http_only() {
        // HTTPS to any host: the CDN and model-host cases.
        assert!(is_safe_model_download_url(
            "https://cdn.tinycut.test/asr/model.bin"
        ));
        assert!(is_safe_model_download_url(
            "https://huggingface.co/org/repo/resolve/abc/weights.gguf?download=1"
        ));
        assert!(is_safe_model_download_url("HTTPS://Example.COM/model.bin"));
        // HTTP only to a loopback host, any port — the local dev model server.
        assert!(is_safe_model_download_url(
            "http://127.0.0.1:8080/model.bin"
        ));
        assert!(is_safe_model_download_url("http://localhost/model.bin"));
        assert!(is_safe_model_download_url("http://[::1]:9000/model.bin"));
        assert!(is_safe_model_download_url("  http://LOCALHOST/model.bin  "));

        // HTTP to anything else is refused, including look-alike hosts.
        assert!(!is_safe_model_download_url(
            "http://127.0.0.1.evil.test/model.bin"
        ));
        assert!(!is_safe_model_download_url("http://evil.test/model.bin"));
        // Any other scheme is refused.
        assert!(!is_safe_model_download_url("file:///etc/passwd"));
        assert!(!is_safe_model_download_url(
            "ftp://cdn.tinycut.test/model.bin"
        ));
        assert!(!is_safe_model_download_url(
            "data:application/octet-stream,xx"
        ));
        assert!(!is_safe_model_download_url("cdn.tinycut.test/model.bin"));
        assert!(!is_safe_model_download_url(""));
        // Userinfo hides the real host and smuggles credentials: refused on every scheme.
        assert!(!is_safe_model_download_url(
            "http://user:pass@localhost/model.bin"
        ));
        assert!(!is_safe_model_download_url(
            "https://user@cdn.tinycut.test/model.bin"
        ));
        // Whitespace or control characters anywhere are refused.
        assert!(!is_safe_model_download_url(
            "https://cdn.tinycut.test/mod el.bin"
        ));
        assert!(!is_safe_model_download_url(
            "https://cdn.tinycut.test/mod\u{7}el.bin"
        ));
    }

    /// The boolean face and the named face are one rule, so they can never disagree — which is the
    /// whole point of publishing the violation: a backend enforcing *this* predicate cannot drift
    /// from a client enforcing it, while a backend enforcing a private look-alike can.
    #[test]
    fn the_named_violation_and_the_boolean_are_the_same_rule() {
        let safe = [
            "https://cdn.tinycut.test/asr/model.bin",
            "HTTPS://Example.COM/model.bin",
            "http://127.0.0.1:8080/model.bin",
            "http://localhost/model.bin",
            "http://[::1]:9000/model.bin",
            "  http://LOCALHOST/model.bin  ",
            "https://huggingface.co/org/repo/resolve/abc/weights.gguf?download=1",
        ];
        let unsafe_with_reason = [
            ("", ModelArtifactUrlViolation::Empty),
            ("   ", ModelArtifactUrlViolation::Empty),
            (
                "cdn.tinycut.test/model.bin",
                ModelArtifactUrlViolation::MissingScheme,
            ),
            (
                "data:application/octet-stream,xx",
                ModelArtifactUrlViolation::MissingScheme,
            ),
            (
                "https://cdn.tinycut.test/mod el.bin",
                ModelArtifactUrlViolation::Whitespace,
            ),
            (
                "https://cdn.tinycut.test/mod\u{7}el.bin",
                ModelArtifactUrlViolation::Whitespace,
            ),
            (
                "https://user@cdn.tinycut.test/model.bin",
                ModelArtifactUrlViolation::Userinfo,
            ),
            (
                "http://user:pass@localhost/model.bin",
                ModelArtifactUrlViolation::Userinfo,
            ),
            ("https://", ModelArtifactUrlViolation::MissingHost),
            (
                "https://:8080/model.bin",
                ModelArtifactUrlViolation::MissingHost,
            ),
            (
                "ftp://cdn.tinycut.test/model.bin",
                ModelArtifactUrlViolation::SchemeNotAllowed,
            ),
            (
                "file:///etc/passwd",
                ModelArtifactUrlViolation::SchemeNotAllowed,
            ),
            (
                "http://evil.test/model.bin",
                ModelArtifactUrlViolation::InsecureHttpHost,
            ),
            (
                "http://127.0.0.1.evil.test/model.bin",
                ModelArtifactUrlViolation::InsecureHttpHost,
            ),
        ];

        for url in safe {
            assert_eq!(
                model_artifact_url_violation(url),
                None,
                "{url:?} must be safe under both faces of the rule"
            );
            assert!(is_safe_model_download_url(url), "{url:?} must be safe");
        }
        for (url, violation) in unsafe_with_reason {
            assert_eq!(
                model_artifact_url_violation(url),
                Some(violation),
                "{url:?} must be refused by the published rule it breaks"
            );
            assert!(
                !is_safe_model_download_url(url),
                "{url:?} must be refused by both faces of the rule"
            );
        }

        // Every variant names a wire path and a reason, and no two reasons are the same sentence —
        // an operator reading `description()` has to be able to tell the variants apart.
        assert_eq!(MODEL_FIELD_DOWNLOAD_URL, "models[].download_url");
        let mut descriptions: Vec<&str> = Vec::new();
        let mut reasons: Vec<&str> = Vec::new();
        for violation in [
            ModelArtifactUrlViolation::Empty,
            ModelArtifactUrlViolation::Whitespace,
            ModelArtifactUrlViolation::MissingScheme,
            ModelArtifactUrlViolation::Userinfo,
            ModelArtifactUrlViolation::MissingHost,
            ModelArtifactUrlViolation::SchemeNotAllowed,
            ModelArtifactUrlViolation::InsecureHttpHost,
        ] {
            assert_eq!(violation.field(), MODEL_FIELD_DOWNLOAD_URL);
            assert!(!violation.description().is_empty());
            descriptions.push(violation.description());
            reasons.push(violation.reason());
        }
        descriptions.sort_unstable();
        descriptions.dedup();
        assert_eq!(
            descriptions.len(),
            7,
            "every variant must carry a distinct description"
        );
        reasons.sort_unstable();
        reasons.dedup();
        assert_eq!(
            reasons.len(),
            7,
            "every variant must carry a distinct reason"
        );
    }

    /// `details.reason` is an identifier, so its spelling is pinned the way every other wire literal
    /// is: a backend emits these into a refusal a client may branch on, and rewording one here would
    /// silently change what that refusal says.
    #[test]
    fn the_violation_reason_spellings_are_pinned() {
        assert_eq!(
            ModelArtifactUrlViolation::Empty.reason(),
            "download_url_empty"
        );
        assert_eq!(
            ModelArtifactUrlViolation::Whitespace.reason(),
            "download_url_whitespace_or_control"
        );
        assert_eq!(
            ModelArtifactUrlViolation::MissingScheme.reason(),
            "download_url_missing_scheme"
        );
        assert_eq!(
            ModelArtifactUrlViolation::Userinfo.reason(),
            "download_url_userinfo"
        );
        assert_eq!(
            ModelArtifactUrlViolation::MissingHost.reason(),
            "download_url_missing_host"
        );
        assert_eq!(
            ModelArtifactUrlViolation::SchemeNotAllowed.reason(),
            "download_url_scheme_not_allowed"
        );
        assert_eq!(
            ModelArtifactUrlViolation::InsecureHttpHost.reason(),
            "download_url_insecure_http_host"
        );

        // Every identifier is snake_case ASCII, so it stays usable as a log field value, a URL
        // query parameter, or a dashboard group key without quoting.
        let all = [
            ModelArtifactUrlViolation::Empty,
            ModelArtifactUrlViolation::Whitespace,
            ModelArtifactUrlViolation::MissingScheme,
            ModelArtifactUrlViolation::Userinfo,
            ModelArtifactUrlViolation::MissingHost,
            ModelArtifactUrlViolation::SchemeNotAllowed,
            ModelArtifactUrlViolation::InsecureHttpHost,
        ]
        .map(ModelArtifactUrlViolation::reason);
        for reason in all {
            assert!(
                reason
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "`{reason}` is not a plain snake_case identifier"
            );
            assert!(
                !reason.starts_with('_') && !reason.ends_with('_'),
                "`{reason}` has an empty segment"
            );
        }
    }

    #[test]
    fn manifest_validation_refuses_unsafe_urls_and_malformed_digests() {
        // The golden catalog validates as served.
        validate_model_manifest(&golden_catalog()).expect("golden catalog must validate");

        let with_url = |url: &str| ModelManifest {
            generated_at_unix: 1_765_411_200,
            models: vec![ModelArtifact {
                model_type: ModelType::Asr,
                tier: DeviceTier::Mobile,
                version: "1.0.0".into(),
                download_url: url.into(),
                sha256: "a".repeat(64),
                size_bytes: 1,
            }],
        };
        assert!(validate_model_manifest(&with_url("http://evil.test/m.bin")).is_err());
        assert!(validate_model_manifest(&with_url("file:///m.bin")).is_err());
        assert!(
            validate_model_manifest(&with_url("http://127.0.0.1:8080/m.bin")).is_ok(),
            "loopback HTTP stays legal for local dev"
        );

        // One bad artifact refuses the whole catalog, so the refusal has to say which rule broke —
        // "fix this URL" rather than "this URL is bad" — naming both the field and the reason.
        let refusal = validate_model_manifest(&with_url("https://user:pass@cdn/m.bin"))
            .expect_err("a userinfo URL must refuse the whole manifest");
        let text = refusal.to_string();
        assert!(text.contains(MODEL_FIELD_DOWNLOAD_URL), "{text}");
        assert!(
            text.contains(ModelArtifactUrlViolation::Userinfo.description()),
            "{text}"
        );

        // A malformed digest can never match a real file; refusing the whole manifest is the
        // only way digest verification cannot be silently switched off for one model.
        let mut bad_sha = with_url("https://cdn.tinycut.test/m.bin");
        bad_sha.models[0].sha256 = "DEADBEEF".into(); // not 64 chars
        assert!(validate_model_manifest(&bad_sha).is_err());
        let mut bad_sha = with_url("https://cdn.tinycut.test/m.bin");
        bad_sha.models[0].sha256 = "z".repeat(64); // 64 chars, not hex
        assert!(validate_model_manifest(&bad_sha).is_err());
        // An empty digest means "unpinned" and stays legal.
        let mut unpinned = with_url("https://cdn.tinycut.test/m.bin");
        unpinned.models[0].sha256 = String::new();
        assert!(validate_model_manifest(&unpinned).is_ok());
    }

    #[test]
    fn the_release_vocabulary_spellings_are_pinned() {
        // Both vocabularies are on the wire — the registry's in its admin surface, the catalog's in
        // every served manifest — so each spelling is an identifier, not prose.
        let tiers = ["local", "cloud"];
        assert_eq!(
            ModelReleaseTier::ALL
                .iter()
                .map(|tier| tier.as_str())
                .collect::<Vec<_>>(),
            tiers
        );
        for tier in ModelReleaseTier::ALL {
            assert_eq!(ModelReleaseTier::parse(tier.as_str()), Some(tier));
            assert_eq!(
                serde_json::from_str::<ModelReleaseTier>(&format!("\"{}\"", tier.as_str())).ok(),
                Some(tier),
                "the serde spelling must equal as_str()"
            );
        }

        let tasks = ["asr", "subtitle_fixer_llm", "vision_shield"];
        assert_eq!(
            ModelReleaseTask::ALL
                .iter()
                .map(|task| task.as_str())
                .collect::<Vec<_>>(),
            tasks
        );
        for task in ModelReleaseTask::ALL {
            assert_eq!(ModelReleaseTask::parse(task.as_str()), Some(task));
            assert_eq!(
                serde_json::from_str::<ModelReleaseTask>(&format!("\"{}\"", task.as_str())).ok(),
                Some(task),
                "the serde spelling must equal as_str()"
            );
        }

        // A vocabulary this build has never heard of is refused, never rounded onto a known value.
        for unknown in ["Local", "LOCAL ", "gpu", "edge", "", "asr-v2"] {
            assert_eq!(ModelReleaseTier::parse(unknown), None, "{unknown:?}");
            assert_eq!(ModelReleaseTask::parse(unknown), None, "{unknown:?}");
        }
        // Surrounding whitespace is not part of a wire spelling, but it is not an error either.
        assert_eq!(
            ModelReleaseTier::parse("  local "),
            Some(ModelReleaseTier::Local)
        );
    }

    #[test]
    fn only_local_releases_are_published_for_on_device_download() {
        // The whole reason the tier vocabulary is published: GPU-worker weights must never reach a
        // device that cannot run them, and the rule lives here rather than in a backend's private
        // guess.
        assert!(ModelReleaseTier::Local.is_on_device());
        assert!(
            !ModelReleaseTier::Cloud.is_on_device(),
            "a cloud-tier release backs the GPU workers, not the client"
        );
    }

    #[test]
    fn every_registry_task_maps_onto_its_own_catalog_slot() {
        // The translation the registry cannot express: training task vs the slot a device loads.
        assert_eq!(
            ModelReleaseTask::Asr.catalog_slot(),
            ModelType::Asr,
            "asr keeps its spelling"
        );
        assert_eq!(
            ModelReleaseTask::SubtitleFixerLlm.catalog_slot(),
            ModelType::TextFixer,
            "the subtitle fixer LLM fills the text_fixer slot"
        );
        assert_eq!(
            ModelReleaseTask::VisionShield.catalog_slot(),
            ModelType::VisionShield
        );

        // Two tasks sharing one slot would make one promotion silently displace another, so the
        // mapping is injective over the registry vocabulary.
        let mut slots: Vec<String> = ModelReleaseTask::ALL
            .iter()
            .map(|task| format!("{:?}", task.catalog_slot()))
            .collect();
        let unique = slots.len();
        slots.sort_unstable();
        slots.dedup();
        assert_eq!(
            slots.len(),
            unique,
            "two registry tasks share a catalog slot"
        );
    }

    #[test]
    fn golden_catalog_and_release_decode_into_the_published_dto() {
        let catalog = golden_catalog();
        assert_eq!(catalog.models.len(), 2);
        assert_eq!(catalog.models[0].model_type, ModelType::Asr);
        assert_eq!(catalog.models[0].tier, DeviceTier::Mobile);
        assert_eq!(catalog.models[0].version, "whisper-base-q5_1");

        let release = golden_release();
        assert_eq!(release.model_type, ModelType::Asr);
        assert_eq!(release.size_bytes, 0, "the registry stores no blob size");

        // Re-rendering each golden body must reproduce it key for key: the fixtures pin the exact
        // wire shape, so a field added to either DTO without a contract change fails here rather
        // than surprising a deployed peer.
        for (golden, rendered) in [
            (GOLDEN_CATALOG, serde_json::to_value(&catalog).unwrap()),
            (
                GOLDEN_PROMOTED_RELEASE,
                serde_json::to_value(&release).unwrap(),
            ),
        ] {
            let expected: serde_json::Value = serde_json::from_str(golden).unwrap();
            assert_eq!(rendered, expected, "the wire shape drifted from {golden}");
        }
    }

    #[test]
    fn a_promoted_release_replaces_its_catalog_entry_in_place() {
        let merged = merge_model_releases(&golden_catalog(), &[golden_release()]);

        // Position is load-bearing: the open client's merge takes the *first* artifact for a slot,
        // so a release appended behind the built-in entry would never be read.
        assert_eq!(
            merged.models.len(),
            2,
            "a release replaces, it does not add a row"
        );
        assert_eq!(merged.models[0].model_type, ModelType::Asr);
        assert_eq!(merged.models[0].version, "whisper-large-v3-q5_1");
        assert_eq!(
            merged.models[0].download_url,
            "https://models.tinycut.app/asr/1.4.0/model.bin"
        );
        assert_eq!(
            merged.models[0].sha256,
            "ab71830b10d8c793e21e716ff2e1dcd0fb47af0f7b16305b3b17197fe15e55bc"
        );

        // The untouched slot keeps everything the pinned catalog said about it.
        assert_eq!(merged.models[1].version, "qwen2.5-0.5b-instruct-q4_k_m");
        assert_eq!(merged.models[1].sha256, GOLDEN_CATALOG_SHA_TEXT_FIXER);
        assert_eq!(
            merged.generated_at_unix,
            golden_catalog().generated_at_unix,
            "the served catalog's timestamp is the caller's, not the release's"
        );
    }

    #[test]
    fn an_empty_release_field_never_clobbers_the_pinned_default() {
        // The registry may hold no blob size and a backend may hand over a half-filled row. The
        // client's own merge treats an empty override as "keep the built-in value", so the served
        // manifest must not pre-empt that by blanking a pinned digest: digest verification is the
        // one thing a promotion must never switch off.
        let mut release = golden_release();
        release.sha256 = "   ".into();
        release.download_url = String::new();
        release.version = String::new();
        release.size_bytes = 0;

        let merged = merge_model_releases(&golden_catalog(), &[release]);
        let base = golden_catalog();
        assert_eq!(merged.models[0].sha256, base.models[0].sha256);
        assert_eq!(merged.models[0].download_url, base.models[0].download_url);
        assert_eq!(merged.models[0].version, base.models[0].version);
        assert_eq!(
            merged.models[0].size_bytes, base.models[0].size_bytes,
            "a zero blob size means `unknown`, not `empty`"
        );
    }

    #[test]
    fn a_release_carries_a_size_only_when_the_registry_has_one() {
        let mut release = golden_release();
        release.size_bytes = 3_100_000_000;
        let merged = merge_model_releases(&golden_catalog(), &[release]);
        assert_eq!(merged.models[0].size_bytes, 3_100_000_000);
    }

    #[test]
    fn a_release_keeps_the_catalog_device_tier() {
        // The registry's tier says who the weights are for; only the catalog knows the device class.
        // A `local` release whose own tier disagrees must not move a model between device classes.
        let mut release = golden_release();
        release.tier = DeviceTier::Desktop;
        let merged = merge_model_releases(&golden_catalog(), &[release]);
        assert_eq!(
            merged.models[0].tier,
            DeviceTier::Mobile,
            "a promotion must not re-class a slot between mobile and desktop"
        );
    }

    #[test]
    fn a_release_for_an_unlisted_slot_is_appended_with_its_own_tier() {
        // A task the pinned catalog has never carried has no entry to inherit a tier from, so the
        // release stands on its own rather than being dropped.
        let mut release = golden_release();
        release.model_type = ModelType::PlateDetector;
        release.tier = DeviceTier::Desktop;

        let merged = merge_model_releases(&golden_catalog(), std::slice::from_ref(&release));
        assert_eq!(merged.models.len(), 3);
        assert_eq!(merged.models[2].model_type, ModelType::PlateDetector);
        assert_eq!(merged.models[2].tier, DeviceTier::Desktop);

        // ... and merging is stable: a second pass over the same release changes nothing.
        let twice = merge_model_releases(&merged, std::slice::from_ref(&release));
        assert_eq!(twice.models.len(), 3);
        assert_eq!(twice, merged);
    }

    #[test]
    fn merging_nothing_serves_the_pinned_catalog_unchanged() {
        // The overwhelmingly common case: no promotion yet, so the served manifest is exactly the
        // catalog every open client build already pins.
        let base = golden_catalog();
        let merged = merge_model_releases(&base, &[]);
        assert_eq!(merged, base);
        assert_eq!(merged.models.len(), base.models.len());
    }

    #[test]
    fn the_served_manifest_with_a_promotion_still_decodes_as_the_published_shape() {
        // End to end on the wire: a merged catalog is still a `ModelManifest`, keys and all, so an
        // open client build that predates releases decodes it without a sniff test.
        let merged = merge_model_releases(&golden_catalog(), &[golden_release()]);
        let rendered = serde_json::to_string(&merged).unwrap();
        let decoded: ModelManifestResponse =
            serde_json::from_str(&rendered).expect("served manifest decodes");
        assert_eq!(decoded, merged);

        let value = serde_json::from_str::<serde_json::Value>(&rendered).unwrap();
        assert_eq!(value["generated_at_unix"], 1_765_411_200);
        assert_eq!(value["models"].as_array().map(|rows| rows.len()), Some(2));
        assert_eq!(value["models"][0]["version"], "whisper-large-v3-q5_1");
    }

    // ---------------------------------------------------------------------------
    // The published per-row telemetry bounds: the last of the three that a client had to guess.
    // ---------------------------------------------------------------------------

    fn text_diff(raw_asr: &str, llm_draft: Option<&str>, user_final: &str) -> EditDiff {
        EditDiff {
            raw_asr: raw_asr.to_string(),
            llm_draft: llm_draft.map(str::to_string),
            user_final: user_final.to_string(),
            edit_type: crate::EditType::WordFix,
            audio_clip_ref: None,
            // A fixed, in-window stamp: this helper exists to exercise the text-length and
            // `user_final` rules, so the clock rule must not fire alongside them.
            created_at_unix: 1_700_000_000,
        }
    }

    fn text_diff_batch(corrections: Vec<EditDiff>) -> TextDiffTelemetryBatch {
        TextDiffTelemetryBatch {
            anonymous_client_id: "anon-1".to_string(),
            app_version: "1.0.0".to_string(),
            asr_model_version: "whisper-base".to_string(),
            llm_model_version: None,
            locale: "en-US".to_string(),
            content_domain: None,
            corrections,
        }
    }

    fn label_correction(user_text: Option<&str>, created_at_unix: u64) -> LabelCorrectionFeedback {
        LabelCorrectionFeedback {
            id: Uuid::nil(),
            feature: FeatureArea::Subtitles,
            correction: CorrectionKind::TextFix,
            machine_label: None,
            user_label: None,
            machine_text: None,
            user_text: user_text.map(str::to_string),
            machine_bbox: None,
            user_bbox: None,
            machine_start_ms: None,
            machine_end_ms: None,
            user_start_ms: None,
            user_end_ms: None,
            model_version: None,
            machine_confidence: None,
            locale: "en-US".to_string(),
            content_domain: None,
            created_at_unix,
        }
    }

    fn label_correction_batch(
        corrections: Vec<LabelCorrectionFeedback>,
    ) -> LabelCorrectionTelemetryBatch {
        LabelCorrectionTelemetryBatch {
            anonymous_client_id: "anon-1".to_string(),
            app_version: "1.0.0".to_string(),
            locale: "en-US".to_string(),
            content_domain: None,
            corrections,
        }
    }

    /// The bound is inclusive and counted in **characters**, not bytes.
    ///
    /// Both halves matter and they pull in opposite directions, which is why the check is published
    /// rather than left to each side: a byte-counting client refuses legal Vietnamese or emoji
    /// text, and a character-counting one that is off by one gets its whole batch refused.
    #[test]
    fn the_text_bound_is_inclusive_and_counted_in_characters() {
        assert!(telemetry_text_within_bound(""));
        assert!(telemetry_text_within_bound(
            &"x".repeat(MAX_TELEMETRY_TEXT_CHARS)
        ));
        assert!(!telemetry_text_within_bound(
            &"x".repeat(MAX_TELEMETRY_TEXT_CHARS + 1)
        ));

        // 4,000 two-byte characters are 8,000 UTF-8 bytes and still legal; a byte-counting check
        // would refuse them, and a client that did would silently drop real transcripts.
        let multibyte = "ế".repeat(MAX_TELEMETRY_TEXT_CHARS);
        assert!(multibyte.len() > MAX_TELEMETRY_TEXT_CHARS * 2);
        assert!(
            telemetry_text_within_bound(&multibyte),
            "the bound counts characters, not UTF-8 bytes"
        );
        assert!(!telemetry_text_within_bound(&format!("{multibyte}x")));
    }

    /// The clock-skew window is closed at both ends, and an unstamped row never passes.
    #[test]
    fn the_clock_skew_window_is_inclusive_at_both_ends() {
        let now = 1_765_411_200;
        assert!(telemetry_timestamp_within_bound(now, now));
        assert!(telemetry_timestamp_within_bound(
            now - CLOCK_SKEW_TOLERANCE_SECS,
            now
        ));
        assert!(telemetry_timestamp_within_bound(
            now + CLOCK_SKEW_TOLERANCE_SECS,
            now
        ));
        assert!(!telemetry_timestamp_within_bound(
            now - CLOCK_SKEW_TOLERANCE_SECS - 1,
            now
        ));
        assert!(!telemetry_timestamp_within_bound(
            now + CLOCK_SKEW_TOLERANCE_SECS + 1,
            now
        ));
        // A freshly built row that was never stamped reads `0`; it is "implausibly old" to a
        // backend, and saying so here is what stops it poisoning a whole queue.
        assert!(!telemetry_timestamp_within_bound(0, now));
        // A saturated floor (a `now` near the epoch) must not wrap into accepting ancient stamps.
        assert!(!telemetry_timestamp_within_bound(
            u64::MAX,
            u64::MAX.saturating_sub(CLOCK_SKEW_TOLERANCE_SECS * 2)
        ));
    }

    /// A clean batch has nothing to hold back — the answer that lets a drain send it as-is.
    #[test]
    fn a_batch_inside_every_published_bound_has_no_unsendable_rows() {
        let diffs = text_diff_batch(vec![
            text_diff("hello there", None, "Hello there."),
            text_diff("general kenobi", Some("General Kenobi."), "General Kenobi!"),
        ]);
        assert!(text_diff_unsendable_rows(&diffs).is_empty());

        let now = 1_765_411_200;
        let labels = label_correction_batch(vec![
            label_correction(Some("Hello there."), now),
            label_correction(Some("General Kenobi!"), now - CLOCK_SKEW_TOLERANCE_SECS),
        ]);
        assert!(label_correction_unsendable_rows(&labels, now).is_empty());
    }

    /// Every free-text field of a text diff is checked, and the offender is named by index.
    #[test]
    fn an_over_long_text_diff_field_is_named_by_index() {
        let wide = "x".repeat(MAX_TELEMETRY_TEXT_CHARS + 1);

        // `raw_asr` alone.
        let batch = text_diff_batch(vec![
            text_diff("fine", None, "Fine."),
            text_diff(&wide, None, "Fine."),
            text_diff("fine", None, "Fine."),
        ]);
        assert_eq!(text_diff_unsendable_rows(&batch), vec![1]);

        // `llm_draft` alone — an optional field is still a field a backend bounds.
        let batch = text_diff_batch(vec![text_diff("fine", Some(&wide), "Fine.")]);
        assert_eq!(text_diff_unsendable_rows(&batch), vec![0]);

        // `user_final` alone — the one a user retypes into an over-long cue.
        let batch = text_diff_batch(vec![text_diff("fine", None, &wide)]);
        assert_eq!(text_diff_unsendable_rows(&batch), vec![0]);

        // Several offenders keep their order, so a drain can hold back exactly those rows.
        let batch = text_diff_batch(vec![
            text_diff(&wide, None, "Fine."),
            text_diff("fine", None, "Fine."),
            text_diff("fine", None, &wide),
        ]);
        assert_eq!(text_diff_unsendable_rows(&batch), vec![0, 2]);
    }

    /// A row whose `user_final` is empty is unsendable for the same reason an over-long one is:
    /// the server refuses the whole batch (`golden::ERROR_USER_FINAL_EMPTY`), non-retryably, so a
    /// drain must hold it back before sending instead of poisoning its flush group with it.
    ///
    /// The rule is reachable from a real gesture — a creator who deletes every word of a cue
    /// produces an edit whose final text is empty — and whitespace-only counts as empty, because
    /// the refusal trims before deciding.
    #[test]
    fn an_empty_user_final_row_is_held_back_like_an_over_long_one() {
        // Deleted-every-word: `raw_asr` heard something, the creator's final is nothing.
        let batch = text_diff_batch(vec![
            text_diff("fine", None, "Fine."),
            text_diff("general kenobi", Some("General Kenobi."), ""),
        ]);
        assert_eq!(text_diff_unsendable_rows(&batch), vec![1]);

        // Whitespace-only is empty for the same rule — the refusal trims before deciding.
        let batch = text_diff_batch(vec![text_diff("fine", None, "   \t ")]);
        assert_eq!(text_diff_unsendable_rows(&batch), vec![0]);

        // The other fields may be empty without earning the refusal: `llm_draft` is optional, and
        // an empty `raw_asr` still says something true ("nothing was heard here").
        let batch = text_diff_batch(vec![text_diff("", None, "Fine.")]);
        assert!(text_diff_unsendable_rows(&batch).is_empty());

        // Order survives, so a drain holds back exactly the empty rows and only those.
        let batch = text_diff_batch(vec![
            text_diff("fine", None, ""),
            text_diff("fine", None, "Fine."),
            text_diff("fine", None, "  "),
        ]);
        assert_eq!(text_diff_unsendable_rows(&batch), vec![0, 2]);
    }

    /// The published empty-`user_final` rule and its golden refusal agree: the body a compatible
    /// backend answers an empty final with describes exactly the batch this pre-check holds back.
    #[test]
    fn the_empty_final_rule_and_its_golden_refusal_agree() {
        let envelope: ApiErrorEnvelope =
            serde_json::from_str(crate::golden::ERROR_USER_FINAL_EMPTY).expect("decodes");
        assert_eq!(envelope.error.code, ERROR_CODE_VALIDATION_FAILED);
        assert_eq!(
            envelope
                .error
                .detail("field")
                .and_then(serde_json::Value::as_str),
            Some("user_final")
        );
        assert!(
            envelope.error.detail("limit").is_none(),
            "an empty field breaks no numeric bound, so no limit is published"
        );

        // And a batch carrying an empty-final row is exactly the batch that refusal describes.
        let batch = text_diff_batch(vec![text_diff("fine", None, "")]);
        assert_eq!(text_diff_unsendable_rows(&batch), vec![0]);
    }

    /// A label correction is held back for an over-long text **or** a stamp outside the skew
    /// window, and the clock case condemns every row at once.
    #[test]
    fn a_label_correction_is_held_back_for_text_or_a_bad_stamp() {
        let now = 1_765_411_200;
        let wide = "x".repeat(MAX_TELEMETRY_TEXT_CHARS + 1);

        let batch = label_correction_batch(vec![
            label_correction(Some(&wide), now),
            label_correction(Some("Fine."), now),
        ]);
        assert_eq!(label_correction_unsendable_rows(&batch, now), vec![0]);

        // `machine_text` is bounded too: a correction quoting the machine side of a long line.
        let mut correction = label_correction(Some("Fine."), now);
        correction.machine_text = Some(wide.clone());
        let batch = label_correction_batch(vec![correction]);
        assert_eq!(label_correction_unsendable_rows(&batch, now), vec![0]);

        // The clock case: one device with a wrong clock condemns the whole queue, which is exactly
        // why the bound is published — retrying cannot help, and the rows must not block each other.
        let stale = now - CLOCK_SKEW_TOLERANCE_SECS - 1;
        let batch = label_correction_batch(vec![
            label_correction(Some("Fine."), stale),
            label_correction(Some("Fine."), now),
            label_correction(Some("Fine."), 0),
        ]);
        assert_eq!(
            label_correction_unsendable_rows(&batch, now),
            vec![0, 2],
            "a stale stamp and an unstamped row are both held back"
        );

        // A future stamp past the tolerance is held back just the same.
        let batch = label_correction_batch(vec![label_correction(
            Some("Fine."),
            now + CLOCK_SKEW_TOLERANCE_SECS + 1,
        )]);
        assert_eq!(label_correction_unsendable_rows(&batch, now), vec![0]);
    }

    /// The published bound is the one the golden refusal quotes, checked against the server's own
    /// wording rather than a copy of it — see `golden::ERROR_FIELD_TOO_LONG`.
    #[test]
    fn the_published_bound_and_the_golden_refusal_agree() {
        let envelope: ApiErrorEnvelope =
            serde_json::from_str(crate::golden::ERROR_FIELD_TOO_LONG).expect("decodes");
        let limit = envelope
            .error
            .detail("limit")
            .and_then(serde_json::Value::as_u64)
            .expect("limit is published");
        assert_eq!(limit as usize, MAX_TELEMETRY_TEXT_CHARS);

        // And a batch carrying a row that wide is exactly the batch that refusal describes.
        let batch = text_diff_batch(vec![text_diff(
            "fine",
            None,
            &"x".repeat(limit as usize + 1),
        )]);
        assert_eq!(text_diff_unsendable_rows(&batch), vec![0]);
    }

    /// A request that breaks several floors earns the **first** one the published order tests, so a
    /// client's pre-flight and a backend's validator report the same refusal for the same request.
    ///
    /// Order is the whole contract here: with five independent faults a request can hold at once, a
    /// predicate and a validator that disagree about precedence both "work" and still refuse
    /// differently, which is the mismatch that turns one bad field into two bug reports.
    #[test]
    fn the_published_floor_order_names_one_refusal_per_request() {
        use crate::{
            CloudBoostRequestViolation, CloudBoostTaskKind, cloud_boost_request_violation,
        };

        let request = || CreateCloudBoostJobRequest {
            task: CloudBoostTaskKind::Transcribe,
            locale: "en-US".to_string(),
            media_duration_ms: 600_000,
            proxy_content_type: "audio/ogg".to_string(),
            proxy_size_bytes: 3_600_000,
            glossary_terms: vec![],
            shield_config: None,
        };

        // The official control plane tests locale before duration, duration before proxy size, and
        // proxy size before content type, so a request carrying every fault is reported as the
        // blank locale — not as whichever field a match happens to arm first.
        let everything_wrong = CreateCloudBoostJobRequest {
            locale: "  ".to_string(),
            media_duration_ms: 0,
            proxy_size_bytes: 0,
            proxy_content_type: "  ".to_string(),
            glossary_terms: vec!["TinyCut".to_string(), "".to_string()],
            ..request()
        };
        assert_eq!(
            cloud_boost_request_violation(&everything_wrong),
            Some(CloudBoostRequestViolation::BlankLocale)
        );

        // Drop the locale and the next floor in line answers, and keep dropping to the last.
        assert_eq!(
            cloud_boost_request_violation(&CreateCloudBoostJobRequest {
                media_duration_ms: 0,
                proxy_size_bytes: 0,
                proxy_content_type: "".to_string(),
                glossary_terms: vec!["".to_string()],
                ..request()
            }),
            Some(CloudBoostRequestViolation::ZeroMediaDuration)
        );
        assert_eq!(
            cloud_boost_request_violation(&CreateCloudBoostJobRequest {
                proxy_size_bytes: 0,
                proxy_content_type: "".to_string(),
                glossary_terms: vec!["".to_string()],
                ..request()
            }),
            Some(CloudBoostRequestViolation::ZeroProxySize)
        );
        assert_eq!(
            cloud_boost_request_violation(&CreateCloudBoostJobRequest {
                proxy_content_type: "".to_string(),
                glossary_terms: vec!["".to_string()],
                ..request()
            }),
            Some(CloudBoostRequestViolation::BlankProxyContentType)
        );
        assert_eq!(
            cloud_boost_request_violation(&CreateCloudBoostJobRequest {
                glossary_terms: vec!["ok".to_string(), "".to_string(), " ".to_string()],
                ..request()
            }),
            Some(CloudBoostRequestViolation::BlankGlossaryTerm(1)),
            "the first blank entry is the one named, not every blank entry"
        );

        // An empty glossary is not a floor violation: `glossary_terms` is a list of optional hints,
        // and only an entry *inside* it that arrived blank is refused.
        assert_eq!(
            cloud_boost_request_violation(&request()),
            None,
            "a handshake with no glossary terms is well formed"
        );
        assert!(cloud_boost_request_within_bound(&request()));
    }

    /// One fully populated row of every telemetry ingest DTO, so a published field-name list is
    /// compared against serde's own output rather than against another hand-written copy of it. A
    /// sparse fixture would prove nothing: the whole point of the lists is that an `Option` the
    /// caller left `None` is still a key on the wire, and only a populated value says so.
    fn populated_edit_diff() -> EditDiff {
        EditDiff {
            raw_asr: "hello world".to_string(),
            llm_draft: Some("Hello, world.".to_string()),
            user_final: "hello world".to_string(),
            edit_type: EditType::WordFix,
            audio_clip_ref: Some("clip://abc".to_string()),
            created_at_unix: 1_700_000_000,
        }
    }

    fn populated_label_correction() -> LabelCorrectionFeedback {
        LabelCorrectionFeedback {
            id: Uuid::nil(),
            feature: FeatureArea::Subtitles,
            correction: CorrectionKind::MissingLabel,
            machine_label: Some("PERSON".to_string()),
            user_label: None,
            machine_text: Some("hello".to_string()),
            user_text: Some("hallo".to_string()),
            machine_bbox: None,
            user_bbox: None,
            machine_start_ms: Some(0),
            machine_end_ms: Some(1_000),
            user_start_ms: None,
            user_end_ms: None,
            model_version: Some("shield-1.0.0".to_string()),
            machine_confidence: Some(0.5),
            locale: "en-US".to_string(),
            content_domain: None,
            created_at_unix: 1_700_000_000,
        }
    }

    fn populated_text_diff_batch() -> TextDiffTelemetryBatch {
        TextDiffTelemetryBatch {
            anonymous_client_id: "anon".to_string(),
            app_version: "1.0.0".to_string(),
            asr_model_version: "asr-1.0.0".to_string(),
            llm_model_version: None,
            locale: "en-US".to_string(),
            content_domain: None,
            corrections: vec![populated_edit_diff()],
        }
    }

    fn populated_label_correction_batch() -> LabelCorrectionTelemetryBatch {
        LabelCorrectionTelemetryBatch {
            anonymous_client_id: "anon".to_string(),
            app_version: "1.0.0".to_string(),
            locale: "en-US".to_string(),
            content_domain: None,
            corrections: vec![populated_label_correction()],
        }
    }

    fn populated_vision_hard_negative() -> VisionHardNegativeRequest {
        VisionHardNegativeRequest {
            anonymous_client_id: "anon".to_string(),
            app_version: "1.0.0".to_string(),
            model_version: "shield-1.0.0".to_string(),
            rejected_label: "PERSON".to_string(),
            crop_width: 256,
            crop_height: 256,
        }
    }

    fn sorted(names: &[&str]) -> std::collections::BTreeSet<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    /// Each published field-name list is exactly what serde emits for a populated DTO.
    ///
    /// This is the guard that keeps the lists alive. They exist so a backend can bind its schema to
    /// the contract instead of guessing, which is only worth anything if adding a field to one of
    /// these structs fails here — otherwise the list quietly stops describing the contract and every
    /// backend bound to it is bound to a stale picture while both suites stay green.
    #[test]
    fn published_telemetry_wire_field_names_match_serde() {
        assert_eq!(
            sorted(TEXT_DIFF_BATCH_WIRE_FIELDS),
            serde_wire_field_names(&populated_text_diff_batch()),
            "the published text-diff batch field names are not the ones on the wire"
        );
        assert_eq!(
            sorted(TEXT_DIFF_ROW_WIRE_FIELDS),
            serde_wire_field_names(&populated_edit_diff()),
            "the published text-diff row field names are not the ones on the wire"
        );
        assert_eq!(
            sorted(LABEL_CORRECTION_BATCH_WIRE_FIELDS),
            serde_wire_field_names(&populated_label_correction_batch()),
            "the published label-correction batch field names are not the ones on the wire"
        );
        assert_eq!(
            sorted(LABEL_CORRECTION_ROW_WIRE_FIELDS),
            serde_wire_field_names(&populated_label_correction()),
            "the published label-correction row field names are not the ones on the wire"
        );
        assert_eq!(
            sorted(VISION_HARD_NEGATIVE_WIRE_FIELDS),
            serde_wire_field_names(&populated_vision_hard_negative()),
            "the published vision hard-negative field names are not the ones on the wire"
        );
    }

    /// Every field a DTO declares reaches the wire even when the caller left it empty.
    ///
    /// The lists above are flat and a backend maps one name to one column, so an absent `Option`
    /// has to still be a key: a DTO that `skip_serializing_if`'d its `None`s would put a hole in the
    /// middle of the batch and leave a backend's `NOT NULL` column with nothing to write. None of the
    /// five does today; this is the test that keeps it that way.
    #[test]
    fn absent_option_fields_are_still_keys_on_the_wire() {
        let row = serde_json::to_value(populated_edit_diff()).expect("EditDiff serializes");
        assert!(
            row.get("llm_draft").is_some(),
            "a `None` llm_draft must still serialize as null, not vanish"
        );
        assert!(
            row.get("audio_clip_ref").is_some(),
            "a `None` audio_clip_ref must still serialize as null, not vanish"
        );

        let correction = serde_json::to_value(populated_label_correction())
            .expect("LabelCorrectionFeedback serializes");
        for field in LABEL_CORRECTION_ROW_WIRE_FIELDS {
            assert!(
                correction.get(field).is_some(),
                "{field} must be a key even when the caller left it `None`"
            );
        }
    }
}
