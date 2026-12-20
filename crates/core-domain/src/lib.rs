use serde::{Deserialize, Serialize};
use thiserror::Error;

// Re-exported so consumers of the public DTOs (e.g. `CloudBoostJobStatus::job_id`,
// `CreateCloudBoostJobResponse::job_id`) can name the identifier type without taking their own
// `uuid` dependency. Additive: existing `use uuid::Uuid` callers are unaffected.
pub use uuid::Uuid;

pub mod golden;
pub mod protocol;
pub use protocol::{
    ANONYMOUS_CLIENT_ID_HEADER, AnonymousClientIdViolation, ApiErrorBody, ApiErrorEnvelope,
    AudioClipRefViolation, BackendConnectionReport, CLOCK_SKEW_TOLERANCE_SECS,
    CLOUD_BOOST_FIELD_GLOSSARY_TERMS, CLOUD_BOOST_FIELD_LOCALE, CLOUD_BOOST_FIELD_MEDIA_DURATION_MS,
    CLOUD_BOOST_FIELD_PROXY_CONTENT_TYPE, CLOUD_BOOST_FIELD_PROXY_SIZE_BYTES,
    CLOUD_BOOST_JOB_PARAMETERS_WIRE_FIELDS, CloudBoostJobCancellation, CloudBoostJobParameters,
    CloudBoostJobResult, CloudBoostJobState, CloudBoostJobStatus, CloudBoostRequestViolation,
    CloudBoostTaskKind, CreateCloudBoostJobRequest, CreateCloudBoostJobResponse,
    ERROR_CODE_ANONYMOUS_ID_MISMATCH, ERROR_CODE_CONFLICT, ERROR_CODE_INTERNAL,
    ERROR_CODE_JOB_NOT_FOUND, ERROR_CODE_MALFORMED_JSON, ERROR_CODE_MISSING_ANONYMOUS_CLIENT_ID,
    ERROR_CODE_NOT_FOUND, ERROR_CODE_PAYLOAD_TOO_LARGE, ERROR_CODE_SERVICE_UNAVAILABLE,
    ERROR_CODE_UNAUTHORIZED, ERROR_CODE_UNSUPPORTED_MEDIA_TYPE, ERROR_CODE_VALIDATION_FAILED,
    JobProgressEvent, LABEL_CORRECTION_BATCH_WIRE_FIELDS, LABEL_CORRECTION_ROW_WIRE_FIELDS,
    LabelCorrectionTelemetryBatch, MAX_ANONYMOUS_CLIENT_ID_CHARS, MAX_AUDIO_CLIP_REF_CHARS,
    MAX_CORRECTIONS_PER_BATCH, MAX_GLOSSARY_TERM_CHARS, MAX_GLOSSARY_TERMS,
    MAX_HARD_NEGATIVE_CROP_PX, MAX_MEDIA_DURATION_MS, MAX_PROXY_BYTES, MAX_REQUEST_BODY_BYTES,
    MAX_SPATIAL_PADDING_RATIO, MAX_TELEMETRY_LABEL_CHARS, MAX_TELEMETRY_METADATA_CHARS,
    MAX_TELEMETRY_TEXT_CHARS, MAX_TEMPORAL_PADDING_FRAMES, MODEL_FIELD_DOWNLOAD_URL,
    ModelArtifactUrlViolation, ModelManifestResponse, ModelReleaseTask, ModelReleaseTier,
    PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER, SHIELD_DETAIL_NO_DETECTOR, SHIELD_FIELD_DETECTORS,
    SHIELD_FIELD_SPATIAL_PADDING_RATIO, SHIELD_FIELD_TEMPORAL_PADDING_FRAMES, ServerVersionInfo,
    ShieldConfigViolation, TELEMETRY_DETAIL_BATCH_TOO_LARGE, TELEMETRY_FIELD_APP_VERSION,
    TELEMETRY_FIELD_ASR_MODEL_VERSION, TELEMETRY_FIELD_AUDIO_CLIP_REF,
    TELEMETRY_FIELD_CREATED_AT_UNIX, TELEMETRY_FIELD_LLM_MODEL_VERSION,
    TELEMETRY_FIELD_MACHINE_LABEL, TELEMETRY_FIELD_MODEL_VERSION, TELEMETRY_FIELD_REJECTED_LABEL,
    TELEMETRY_FIELD_USER_LABEL, TEXT_DIFF_BATCH_WIRE_FIELDS, TEXT_DIFF_ROW_WIRE_FIELDS,
    TelemetryErasureResponse, TelemetryFieldViolation, TelemetryIngestReceipt,
    TelemetryStampViolation, TextDiffTelemetryBatch, VISION_HARD_NEGATIVE_WIRE_FIELDS,
    VisionHardNegativeRequest, VisionHardNegativeUploadResponse, anonymous_client_id_violation,
    audio_clip_ref_violation, cloud_boost_request_violation, cloud_boost_request_within_bound,
    cloud_boost_result_path, is_safe_model_download_url, label_correction_metadata_violations,
    label_correction_unsendable_rows, merge_model_releases, model_artifact_url_violation,
    serde_wire_field_names, shield_config_detects_nothing, shield_config_violation,
    shield_config_within_bound, telemetry_field_violation, telemetry_stamp_violation,
    telemetry_text_within_bound, telemetry_timestamp_within_bound, text_diff_metadata_violations,
    text_diff_unsendable_rows, validate_model_manifest, vision_hard_negative_metadata_violations,
};

#[derive(Debug, Error)]
pub enum DomainError {
    #[error("project is locked in NDA/private mode; cloud and telemetry operations are blocked")]
    NdaPrivacyBlocked,
    #[error("inference failed: {0}")]
    Inference(String),
    #[error("media error: {0}")]
    Media(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("export error: {0}")]
    Export(String),
}

pub type DomainResult<T> = Result<T, DomainError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum InferenceMode {
    Local,
    CloudBoost,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct MediaRef {
    pub id: Uuid,
    pub path: String,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct Project {
    pub id: Uuid,
    pub title: String,
    pub media: MediaRef,
    pub is_nda_private: bool,
    pub inference_mode: InferenceMode,
    pub locale: String,
    pub content_domain: Option<String>,
}

impl Project {
    pub fn allow_cloud_or_telemetry(&self) -> DomainResult<()> {
        if self.is_nda_private {
            Err(DomainError::NdaPrivacyBlocked)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct WordTiming {
    pub word: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub confidence: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct TranscriptSegment {
    pub id: Uuid,
    pub start_ms: u64,
    pub end_ms: u64,
    pub raw_asr: String,
    pub llm_draft: Option<String>,
    pub text: String,
    pub speaker: Option<String>,
    pub words: Vec<WordTiming>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct Transcript {
    pub locale: String,
    pub asr_model_version: String,
    pub llm_model_version: Option<String>,
    pub segments: Vec<TranscriptSegment>,
}

/// Why a timeline span was marked for Smart Auto-Cut removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum CutReason {
    Silence,
    RepeatedTake,
    Manual,
}

/// A silence or bad-take span targeted by Smart Auto-Cut.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct CutSpan {
    pub start_ms: u64,
    pub end_ms: u64,
    pub reason: CutReason,
    pub enabled: bool,
}

/// Audio redaction behavior for Spoken PII Auto-Beep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum AudioRedactMode {
    Beep,
    Mute,
}

/// Time range in milliseconds to censor in exported audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct AudioRedactRange {
    pub start_ms: u64,
    pub end_ms: u64,
    pub mode: AudioRedactMode,
}

/// Summary metadata of a locally whitelisted creator face embedding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct WhitelistedFaceInfo {
    pub id: String,
    pub label: String,
    pub embedding_dim: u32,
}

/// Progress update emitted for long-running local jobs (downloads, scans, exports).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct JobProgressUpdate {
    pub job: String,
    pub stage: String,
    pub percent: u8,
    pub message: String,
}

/// User manual override for machine Spoken PII detection on a transcript segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct SpokenPiiOverride {
    pub segment_id: String,
    /// `Some(category)` marks a missed spoken PII; `None` dismisses a false machine PII flag.
    pub pii_kind: Option<String>,
}

/// Full editable Studio workspace state persisted per project in SQLite.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ProjectWorkspaceState {
    pub project_id: Uuid,
    pub transcript: Transcript,
    pub tracks: Vec<RedactionTrack>,
    pub shield_config: ShieldConfig,
    #[serde(default)]
    pub beeped_segment_ids: Vec<String>,
    #[serde(default)]
    pub cut_spans: Vec<CutSpan>,
    #[serde(default)]
    pub spoken_pii_overrides: Vec<SpokenPiiOverride>,
    #[serde(default)]
    pub manual_track_ids: Vec<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct GlossaryEntry {
    pub spoken_variant: String,
    pub preferred_term: String,
    pub hit_count: u32,
}

/// One Personal Glossary term a subtitle cleanup pass actually rewrote, and how
/// many times it matched. Produced by the glossary apply report so the UI can
/// tell the creator *which* of their terms the pass changed instead of claiming
/// a silent "Glossary applied".
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct GlossaryApplyHit {
    pub spoken_variant: String,
    pub preferred_term: String,
    pub hits: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum EditType {
    WordFix,
    Punctuation,
    LineSplit,
    Rewrite,
}

impl EditType {
    /// Every variant, in the order a test enumerates them.
    pub const ALL: [Self; 4] = [
        Self::WordFix,
        Self::Punctuation,
        Self::LineSplit,
        Self::Rewrite,
    ];

    /// The wire spelling serde gives this variant — the value that rides on an [`EditDiff`] row and
    /// the value a backend's `CHECK` constraint has to list.
    ///
    /// Published because the enum is `rename_all = "snake_case"`, so the spelling is a rule rather
    /// than something the source states: a backend writing a SQL `CHECK` against a variant name it
    /// guessed at stores rows the client can no longer read back, and does so only once the column
    /// is already full. `as_str` and [`Self::from_wire`] are the two halves of that binding, and
    /// the tests below pin both to serde's own output so the rule cannot drift from the derive.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WordFix => "word_fix",
            Self::Punctuation => "punctuation",
            Self::LineSplit => "line_split",
            Self::Rewrite => "rewrite",
        }
    }

    /// The variant a wire spelling names, or `None` for one this build has never heard of.
    ///
    /// A backend reading a stored row back meets exactly that case — a row written by a newer client
    /// whose `edit_type` this build predates — and a `None` it can act on beats a deserialization
    /// error that takes the whole read down with it.
    pub fn from_wire(wire: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|variant| variant.as_str() == wire)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct EditDiff {
    pub raw_asr: String,
    pub llm_draft: Option<String>,
    pub user_final: String,
    pub edit_type: EditType,
    /// Opaque pointer into the user's own library for the audio this cue came from — a client's
    /// handle format is its business, and the field is bounded by
    /// [`MAX_AUDIO_CLIP_REF_CHARS`](crate::MAX_AUDIO_CLIP_REF_CHARS) and judged for shape by
    /// [`audio_clip_ref_violation`](crate::audio_clip_ref_violation): an absolute `http://` or
    /// `https://` URL is refused by the whole batch, non-retryably. A drain runs the predicate
    /// per row (via [`text_diff_unsendable_rows`](crate::text_diff_unsendable_rows)) and
    /// quarantines a `Some`, exactly as `tinycut-sync-client` does.
    pub audio_clip_ref: Option<String>,
    /// When the creator actually made this edit, in Unix **seconds**.
    ///
    /// The stamp rides the row rather than the batch because a queued row's dwell time is its own:
    /// telemetry only leaves the device on an explicit "Sync now", so a batch can carry rows edited
    /// hours or days apart, and a backend that stamped them all at ingest would date a training row
    /// by the moment somebody happened to sync rather than by when the correction was made.
    ///
    /// A compatible backend keeps a stamped row inside
    /// [`CLOCK_SKEW_TOLERANCE_SECS`](crate::CLOCK_SKEW_TOLERANCE_SECS) of its own clock and refuses
    /// the whole batch otherwise, through [`telemetry_stamp_violation`](crate::telemetry_stamp_violation)
    /// — the same published rule the label-correction rows are judged by. A stamp of `0` means
    /// *unstamped*: a row written by a build that predates this field, or one built without a clock
    /// reading, and it stays legal so an older client's queue keeps syncing instead of being refused
    /// wholesale by the upgrade. Check a row you are about to send with
    /// [`telemetry_stamp_violation`](crate::telemetry_stamp_violation) and quarantine it on a
    /// `Some`, exactly as `tinycut-sync-client`'s drain does.
    #[serde(default)]
    pub created_at_unix: u64,
}

/// Feature area where a user manually corrected a machine-generated or missed label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum FeatureArea {
    Subtitles,
    SpokenPii,
    VisionShield,
    AutoCut,
    Glossary,
}

impl FeatureArea {
    /// Every variant, in the order a test enumerates them.
    pub const ALL: [Self; 5] = [
        Self::Subtitles,
        Self::SpokenPii,
        Self::VisionShield,
        Self::AutoCut,
        Self::Glossary,
    ];

    /// The wire spelling serde gives this variant, for the same reason and bound by the same tests
    /// as [`EditType::as_str`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Subtitles => "subtitles",
            Self::SpokenPii => "spoken_pii",
            Self::VisionShield => "vision_shield",
            Self::AutoCut => "auto_cut",
            Self::Glossary => "glossary",
        }
    }

    /// The variant a wire spelling names, or `None` for one this build has never heard of.
    pub fn from_wire(wire: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|variant| variant.as_str() == wire)
    }
}

/// Type of manual correction applied by the user to machine labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum CorrectionKind {
    /// Machine missed a label/span/object (false negative); user added it manually.
    MissingLabel,
    /// Machine created a spurious/false label (false positive); user dismissed or removed it.
    FalseLabel,
    /// Machine detected a span/object with the wrong category; user changed its label.
    ReclassifiedLabel,
    /// Machine box or start/end timing was inaccurate; user adjusted bounds.
    AdjustedBounds,
    /// User corrected subtitle text, speaker, or glossary mapping.
    TextFix,
}

impl CorrectionKind {
    /// Every variant, in the order a test enumerates them.
    pub const ALL: [Self; 5] = [
        Self::MissingLabel,
        Self::FalseLabel,
        Self::ReclassifiedLabel,
        Self::AdjustedBounds,
        Self::TextFix,
    ];

    /// The wire spelling serde gives this variant, for the same reason and bound by the same tests
    /// as [`EditType::as_str`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingLabel => "missing_label",
            Self::FalseLabel => "false_label",
            Self::ReclassifiedLabel => "reclassified_label",
            Self::AdjustedBounds => "adjusted_bounds",
            Self::TextFix => "text_fix",
        }
    }

    /// The variant a wire spelling names, or `None` for one this build has never heard of.
    pub fn from_wire(wire: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|variant| variant.as_str() == wire)
    }
}

/// Opt-in, PII-scrubbed manual label correction record used to improve future models.
/// Never collected when the user opts out or when the project is locked in NDA/private mode.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct LabelCorrectionFeedback {
    pub id: Uuid,
    pub feature: FeatureArea,
    pub correction: CorrectionKind,
    pub machine_label: Option<String>,
    pub user_label: Option<String>,
    pub machine_text: Option<String>,
    pub user_text: Option<String>,
    pub machine_bbox: Option<NormalizedBox>,
    pub user_bbox: Option<NormalizedBox>,
    pub machine_start_ms: Option<u64>,
    pub machine_end_ms: Option<u64>,
    pub user_start_ms: Option<u64>,
    pub user_end_ms: Option<u64>,
    pub model_version: Option<String>,
    pub machine_confidence: Option<f32>,
    pub locale: String,
    pub content_domain: Option<String>,
    pub created_at_unix: u64,
}

/// Local summary of opt-in model-improvement telemetry preference and queued items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct TelemetryStatus {
    pub opt_in: bool,
    pub pending_text_diffs: u32,
    pub pending_label_corrections: u32,
    pub total_pending: u32,
    /// Human-readable per-group failures from the most recent queue flush
    /// attempt (e.g. `"text diffs [en-US / vlog]: HTTP 500 …"`). Empty for
    /// every status read that did not just attempt a flush; absent on the
    /// wire decodes as empty so older servers and builds stay compatible.
    #[serde(default)]
    pub last_flush_failures: Vec<String>,
}

/// Whether the server-side half of a Right-to-Erasure (`DELETE /v1/telemetry/me`) ran.
///
/// The local wipe is unconditional; this only reports what happened with the copy a
/// configured `/v1` endpoint may be holding for the retired `anonymous_client_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ServerErasureOutcome {
    /// No `TINYCUT_API_BASE_URL` configured, so nothing was ever uploaded and there is
    /// nothing server-side to erase.
    NoEndpointConfigured,
    /// The endpoint accepted the erasure request.
    Confirmed,
    /// The endpoint was contacted but could not confirm erasure. The local wipe still happened.
    Failed,
}

/// Receipt for the one-click Right-to-Erasure control.
///
/// Local erasure always runs and always succeeds: every queued opt-in row is deleted, the
/// opt-in switch is turned off, and the anonymous client id is retired so a later opt-in
/// starts a brand-new identity. `server_erasure` is best-effort and never gates the above.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct TelemetryErasureReceipt {
    /// Queued text diffs + label corrections deleted from the local SQLite store.
    pub local_rows_erased: u32,
    /// Opt-in collection was live on this device beforehand; it is now off.
    pub opt_in_disabled: bool,
    /// An anonymous client id existed and was retired by this erasure.
    pub client_id_retired: bool,
    /// What happened with the copy held by a configured `/v1` endpoint.
    pub server_erasure: ServerErasureOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum RedactionKind {
    LicensePlate,
    Face,
    ScreenPii,
    QrCode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum BlurStyle {
    Gaussian,
    Pixelate,
    SolidMask,
}

/// Normalized bounding box in `[0.0, 1.0]` image coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct NormalizedBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl NormalizedBox {
    /// Expands the box around its center by `margin_ratio` (e.g. `0.10` for +10% zero-leak padding)
    /// and clamps to `[0.0, 1.0]`. Negative or non-finite `margin_ratio` values are clamped to `0.0`
    /// so privacy boxes can never shrink or become `NaN`.
    pub fn expand(&self, margin_ratio: f32) -> Self {
        let margin = if margin_ratio.is_finite() {
            margin_ratio.max(0.0)
        } else {
            0.0
        };
        let x = if self.x.is_finite() { self.x } else { 0.0 };
        let y = if self.y.is_finite() { self.y } else { 0.0 };
        let w = if self.w.is_finite() {
            self.w.max(0.0)
        } else {
            0.0
        };
        let h = if self.h.is_finite() {
            self.h.max(0.0)
        } else {
            0.0
        };
        let dw = w * margin;
        let dh = h * margin;
        let x1 = (x - dw * 0.5).clamp(0.0, 1.0);
        let y1 = (y - dh * 0.5).clamp(0.0, 1.0);
        let x2 = (x + w + dw * 0.5).clamp(0.0, 1.0);
        let y2 = (y + h + dh * 0.5).clamp(0.0, 1.0);
        Self {
            x: x1,
            y: y1,
            w: (x2 - x1).max(0.0),
            h: (y2 - y1).max(0.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct RedactionKeyframe {
    pub frame_index: u64,
    pub bbox: NormalizedBox,
    pub confidence: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct RedactionTrack {
    pub track_id: u64,
    pub kind: RedactionKind,
    pub enabled: bool,
    pub whitelisted: bool,
    pub keyframes: Vec<RedactionKeyframe>,
}

// `PartialEq` and not `Eq`: `spatial_padding_ratio` is an `f32`, and a config that compares equal
// only bitwise would make a caller's "did my settings change?" test depend on a round trip through
// a float that the wire renders as decimal text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ShieldConfig {
    pub detect_plates: bool,
    pub detect_faces: bool,
    pub detect_screen_pii: bool,
    pub detect_qr: bool,
    pub blur_style: BlurStyle,
    pub spatial_padding_ratio: f32,
    pub temporal_padding_frames: u32,
}

impl Default for ShieldConfig {
    fn default() -> Self {
        Self {
            detect_plates: true,
            detect_faces: true,
            detect_screen_pii: false,
            detect_qr: true,
            blur_style: BlurStyle::Gaussian,
            spatial_padding_ratio: 0.10,
            temporal_padding_frames: 3,
        }
    }
}

/// Creator-configurable subtitle typography for styled exports (ASS burn-in, preview).
///
/// Colors are plain `#RRGGBB` strings; exporters translate them into their
/// native formats (e.g. ASS `&HAABBGGRR`). Invalid values fall back to the
/// defaults below so exports never fail on a bad color picker value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct SubtitleStyle {
    /// Font family name used by the ASS `Style:` line (e.g. `Inter`).
    pub font_name: String,
    /// Font size in pixels at 1080p (`PlayResY: 1080`).
    pub font_size: u32,
    /// Primary (fill) text color as `#RRGGBB`.
    pub primary_color: String,
    /// Outline (stroke) color as `#RRGGBB`.
    pub outline_color: String,
    /// Bold weight.
    pub bold: bool,
    /// Outline stroke width.
    pub outline: u32,
    /// Drop shadow depth.
    pub shadow: u32,
    /// Bottom margin in pixels (`MarginV` at 1080p).
    pub margin_v: u32,
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self {
            font_name: "Inter".to_string(),
            font_size: 54,
            primary_color: "#FFFFFF".to_string(),
            outline_color: "#000000".to_string(),
            bold: false,
            outline: 2,
            shadow: 1,
            margin_v: 48,
        }
    }
}

impl SubtitleStyle {
    /// Returns a sanitized clone: clamps sizes, falls back to defaults for
    /// malformed colors, and strips control characters from the font name.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let font_name: String = self
            .font_name
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect();
        let font_name = if font_name.trim().is_empty() {
            Self::default().font_name
        } else {
            font_name.trim().to_string()
        };
        Self {
            font_name,
            font_size: self.font_size.clamp(12, 288),
            primary_color: normalize_hex_color(&self.primary_color)
                .unwrap_or_else(|| Self::default().primary_color),
            outline_color: normalize_hex_color(&self.outline_color)
                .unwrap_or_else(|| Self::default().outline_color),
            bold: self.bold,
            outline: self.outline.clamp(0, 16),
            shadow: self.shadow.clamp(0, 16),
            margin_v: self.margin_v.clamp(0, 1080),
        }
    }
}

/// Normalizes `#RGB` / `#RRGGBB` (case-insensitive, optional leading `#`) into
/// uppercase `#RRGGBB`, or `None` when the value is not a valid hex color.
fn normalize_hex_color(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#');
    let expanded = match trimmed.len() {
        3 => trimmed
            .chars()
            .flat_map(|c| [c, c])
            .collect::<String>()
            .to_uppercase(),
        6 => trimmed.to_uppercase(),
        _ => return None,
    };
    if expanded.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(format!("#{expanded}"))
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ModelType {
    /// Speech-to-text ASR (Whisper GGML).
    Asr,
    /// Neural voice activity detection (Silero-VAD ONNX).
    Vad,
    /// Local bilingual subtitle fixer LLM (Qwen2.5 GGUF).
    TextFixer,
    /// Tokenizer JSON paired with the local GGUF subtitle fixer LLM.
    TextFixerTokenizer,
    /// Face bounding-box detector (OpenCV Zoo YuNet ONNX).
    FaceDetector,
    /// Face identity embedder for Creator Whitelist Re-ID (OpenCV Zoo SFace ONNX).
    FaceEmbedder,
    /// License plate detector (Apache-2.0 RT-DETRv2 ONNX).
    PlateDetector,
    /// Screen PII text region detector (PP-OCRv4 mobile det ONNX).
    ScreenOcrDet,
    /// Screen PII text recognizer (PP-OCRv3 mobile rec ONNX).
    ScreenOcrRec,
    /// Legacy aggregate vision shield bundle tag (kept for manifest compatibility).
    VisionShield,
}

impl ModelType {
    /// All individual downloadable default lightweight model tasks in execution order.
    pub const ALL_DOWNLOADABLE: [ModelType; 9] = [
        Self::Asr,
        Self::Vad,
        Self::TextFixer,
        Self::TextFixerTokenizer,
        Self::FaceDetector,
        Self::FaceEmbedder,
        Self::PlateDetector,
        Self::ScreenOcrDet,
        Self::ScreenOcrRec,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum DeviceTier {
    Mobile,
    Desktop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct DefaultModelSpec {
    pub task: ModelType,
    pub id: String,
    pub display_name: String,
    pub task_label: String,
    pub filename: String,
    pub runtime: String,
    pub license: String,
    pub download_url: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub tier: DeviceTier,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ModelInstallStatus {
    pub spec: DefaultModelSpec,
    pub installed: bool,
    pub local_path: Option<String>,
    pub bytes_on_disk: u64,
}

/// Digest verdict for one model file already sitting in the local model cache.
///
/// A file can be present yet useless: a download killed by a full disk, a half-copied
/// cache folder, or a bit-rotted weights file all still look "installed" to a plain
/// existence check, and only surface later as an opaque ONNX/GGML load failure.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ModelIntegrityState {
    /// Nothing usable on disk yet (missing, or below the 1 KiB "installed" floor).
    #[default]
    Missing,
    /// Present and its SHA-256 matches the digest pinned by the catalog/manifest.
    Verified,
    /// Present but the SHA-256 differs from the pinned digest (or the file cannot be
    /// read/hash at all): re-download to repair.
    Corrupted,
    /// Present, but the catalog pins no digest for it, so there is nothing to check against.
    Unpinned,
}

/// One row of a local model cache integrity sweep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ModelIntegrityReport {
    pub task: ModelType,
    pub display_name: String,
    pub state: ModelIntegrityState,
    /// Digest the catalog (or OTA manifest) pins for this model, when it pins one.
    pub expected_sha256: Option<String>,
    /// Digest computed from the file on disk; `None` for `Missing`, `Unpinned`, or an
    /// unreadable file.
    pub actual_sha256: Option<String>,
    pub bytes_on_disk: u64,
}

/// Returns the verified default lightweight, commercial-safe (MIT / Apache-2.0) model
/// plugged into each TinyCut local AI task.
pub fn default_lightweight_models() -> Vec<DefaultModelSpec> {
    vec![
        DefaultModelSpec {
            task: ModelType::Asr,
            id: "whisper-base-q5_1".into(),
            display_name: "Whisper Base (Q5_1)".into(),
            task_label: "Speech-to-Text (ASR)".into(),
            filename: "ggml-base-q5_1.bin".into(),
            runtime: "whisper-rs (GGML)".into(),
            license: "MIT".into(),
            download_url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-base-q5_1.bin".into(),
            sha256: "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898".into(),
            size_bytes: 59_707_625,
            tier: DeviceTier::Mobile,
        },
        DefaultModelSpec {
            task: ModelType::Vad,
            id: "silero-vad-v5".into(),
            display_name: "Silero VAD v5".into(),
            task_label: "Voice Activity Detection".into(),
            filename: "silero_vad.onnx".into(),
            runtime: "ort (ONNX)".into(),
            license: "MIT".into(),
            download_url: "https://raw.githubusercontent.com/snakers4/silero-vad/446da2ad95fc90d67a3b12e12ea3f5410b9b3ec4/src/silero_vad/data/silero_vad.onnx".into(),
            sha256: "f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31".into(),
            size_bytes: 2_204_103,
            tier: DeviceTier::Mobile,
        },
        DefaultModelSpec {
            task: ModelType::TextFixer,
            id: "qwen2.5-0.5b-instruct-q4_k_m".into(),
            display_name: "Qwen2.5 0.5B Instruct (Q4_K_M)".into(),
            task_label: "Subtitle Fixer LLM".into(),
            filename: "Qwen2.5-0.5B-Instruct-Q4_K_M.gguf".into(),
            runtime: "ggml / glossary".into(),
            license: "Apache-2.0".into(),
            download_url: "https://huggingface.co/bartowski/Qwen2.5-0.5B-Instruct-GGUF/resolve/41ba88dbac95fed2528c92514c131d73eb5a174b/Qwen2.5-0.5B-Instruct-Q4_K_M.gguf".into(),
            sha256: "6eb923e7d26e9cea28811e1a8e852009b21242fb157b26149d3b188f3a8c8653".into(),
            size_bytes: 397_808_192,
            tier: DeviceTier::Mobile,
        },
        DefaultModelSpec {
            task: ModelType::TextFixerTokenizer,
            id: "qwen2.5-0.5b-tokenizer".into(),
            display_name: "Qwen2.5 0.5B Tokenizer".into(),
            task_label: "Subtitle Fixer Tokenizer".into(),
            filename: "qwen2.5-0.5b-tokenizer.json".into(),
            runtime: "tokenizers (JSON)".into(),
            license: "Apache-2.0".into(),
            download_url: "https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct/resolve/7ae557604adf67be50417f59c2c2f167def9a775/tokenizer.json".into(),
            sha256: "c0382117ea329cdf097041132f6d735924b697924d6f6fc3945713e96ce87539".into(),
            size_bytes: 7_031_645,
            tier: DeviceTier::Mobile,
        },
        DefaultModelSpec {
            task: ModelType::FaceDetector,
            id: "yunet-2023mar".into(),
            display_name: "YuNet 2023mar".into(),
            task_label: "Face Detection".into(),
            filename: "face_detection_yunet_2023mar.onnx".into(),
            runtime: "ort (ONNX)".into(),
            license: "MIT".into(),
            download_url: "https://media.githubusercontent.com/media/opencv/opencv_zoo/f12e12798e8314f7c074a6656816c048dcc95b7a/models/face_detection_yunet/face_detection_yunet_2023mar.onnx".into(),
            sha256: "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4".into(),
            size_bytes: 232_589,
            tier: DeviceTier::Mobile,
        },
        DefaultModelSpec {
            task: ModelType::FaceEmbedder,
            id: "sface-2021dec".into(),
            display_name: "SFace 2021dec".into(),
            task_label: "Creator Face Re-ID".into(),
            filename: "face_recognition_sface_2021dec.onnx".into(),
            runtime: "ort (ONNX)".into(),
            license: "Apache-2.0".into(),
            download_url: "https://media.githubusercontent.com/media/opencv/opencv_zoo/ba91a3b91d00d76e86540d4013f944bd6b514e39/models/face_recognition_sface/face_recognition_sface_2021dec.onnx".into(),
            sha256: "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79".into(),
            size_bytes: 38_696_353,
            tier: DeviceTier::Mobile,
        },
        DefaultModelSpec {
            task: ModelType::PlateDetector,
            id: "rtdetrv2-r18-plate".into(),
            display_name: "RT-DETRv2 R18 Plate".into(),
            task_label: "License Plate Detection".into(),
            filename: "plate_rtdetr.onnx".into(),
            runtime: "ort (ONNX)".into(),
            license: "Apache-2.0".into(),
            download_url: "https://huggingface.co/Topurrra/rtdetr-license-plate-detection-onnx/resolve/aecb24a78e31cea03f59b83156d55dde84f20d94/plate_rtdetr.onnx".into(),
            sha256: "50f9bf9d7eaa97ade59063ba608107203d0575a84c0fb27e0ebf3bab6f594366".into(),
            size_bytes: 80_671_879,
            tier: DeviceTier::Desktop,
        },
        DefaultModelSpec {
            task: ModelType::ScreenOcrDet,
            id: "ppocrv4-mobile-det".into(),
            display_name: "PP-OCRv4 Mobile Det".into(),
            task_label: "Screen PII Text Detect".into(),
            filename: "ch_PP-OCRv4_det_infer.onnx".into(),
            runtime: "ort (ONNX)".into(),
            license: "Apache-2.0".into(),
            download_url: "https://huggingface.co/SWHL/RapidOCR/resolve/1cfba2e90fc938db55889873735088de210cc173/PP-OCRv4/ch_PP-OCRv4_det_infer.onnx".into(),
            sha256: "d2a7720d45a54257208b1e13e36a8479894cb74155a5efe29462512d42f49da9".into(),
            size_bytes: 4_745_517,
            tier: DeviceTier::Mobile,
        },
        DefaultModelSpec {
            task: ModelType::ScreenOcrRec,
            id: "ppocrv3-mobile-en-rec".into(),
            display_name: "PP-OCRv3 Mobile Rec".into(),
            task_label: "Screen PII Text Read".into(),
            filename: "en_PP-OCRv3_rec_infer.onnx".into(),
            runtime: "ort (ONNX)".into(),
            license: "Apache-2.0".into(),
            download_url: "https://huggingface.co/SWHL/RapidOCR/resolve/1cfba2e90fc938db55889873735088de210cc173/PP-OCRv3/en_PP-OCRv3_rec_infer.onnx".into(),
            sha256: "ef7abd8bd3629ae57ea2c28b425c1bd258a871b93fd2fe7c433946ade9b5d9ea".into(),
            size_bytes: 8_967_018,
            tier: DeviceTier::Mobile,
        },
    ]
}

/// Look up the default lightweight model spec for a specific task.
pub fn default_model_spec(task: ModelType) -> Option<DefaultModelSpec> {
    default_lightweight_models()
        .into_iter()
        .find(|m| m.task == task)
}

/// Builds a `ModelManifest` populated with all default lightweight models.
pub fn default_model_manifest(generated_at_unix: u64) -> ModelManifest {
    let models = default_lightweight_models()
        .into_iter()
        .map(|spec| ModelArtifact {
            model_type: spec.task,
            tier: spec.tier,
            version: spec.id,
            download_url: spec.download_url,
            sha256: spec.sha256,
            size_bytes: spec.size_bytes,
        })
        .collect();
    ModelManifest {
        generated_at_unix,
        models,
    }
}

// `PartialEq`/`Eq` are additive here and load-bearing for the catalog contract:
// `merge_model_releases` is asserted by comparing served manifests, and a backend that re-renders a
// catalog must be able to prove it changed nothing but the promoted slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ModelArtifact {
    pub model_type: ModelType,
    pub tier: DeviceTier,
    pub version: String,
    pub download_url: String,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ModelManifest {
    pub generated_at_unix: u64,
    pub models: Vec<ModelArtifact>,
}

#[cfg(feature = "native")]
#[async_trait::async_trait]
pub trait InferenceBackend: Send + Sync {
    async fn transcribe(&self, media: &MediaRef, glossary: &[String]) -> DomainResult<Transcript>;
    async fn fix_subtitles(
        &self,
        raw: &Transcript,
        glossary: &[String],
    ) -> DomainResult<Transcript>;
    async fn detect_privacy(
        &self,
        media: &MediaRef,
        cfg: &ShieldConfig,
    ) -> DomainResult<Vec<RedactionTrack>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitle_style_sanitized_clamps_and_falls_back() {
        let weird = SubtitleStyle {
            font_name: "  \nMy,Font ".into(),
            font_size: 5,
            primary_color: "#abc".into(),
            outline_color: "zzz".into(),
            bold: true,
            outline: u32::MAX,
            shadow: 3,
            margin_v: u32::MAX,
        };
        let s = weird.sanitized();
        assert_eq!(s.font_name, "My,Font");
        assert_eq!(s.font_size, 12);
        assert_eq!(s.primary_color, "#AABBCC");
        assert_eq!(s.outline_color, "#000000"); // default fallback for invalid
        assert_eq!(s.outline, 16);
        assert_eq!(s.shadow, 3);
        assert_eq!(s.margin_v, 1080);
        assert!(s.bold);
    }

    #[test]
    fn subtitle_style_default_is_stable() {
        let d = SubtitleStyle::default();
        assert_eq!(d.font_name, "Inter");
        assert_eq!(d.font_size, 54);
        assert_eq!(d.primary_color, "#FFFFFF");
        assert_eq!(d.outline_color, "#000000");
        assert!(!d.bold);
        assert_eq!(d.outline, 2);
        assert_eq!(d.shadow, 1);
        assert_eq!(d.margin_v, 48);
    }

    #[test]
    fn normalized_box_expands_and_clamps() {
        let b = NormalizedBox {
            x: 0.02,
            y: 0.50,
            w: 0.20,
            h: 0.20,
        };
        let expanded = b.expand(0.10);
        assert!(expanded.x >= 0.0);
        assert!(expanded.w > b.w);
        assert!(expanded.h > b.h);

        // Negative or NaN margin must never shrink or corrupt a privacy box.
        let neg = b.expand(-0.5);
        assert!((neg.w - b.w).abs() < 1e-6);
        assert!((neg.h - b.h).abs() < 1e-6);
        let nan = b.expand(f32::NAN);
        assert!(nan.x.is_finite() && nan.y.is_finite() && nan.w.is_finite() && nan.h.is_finite());
        assert!((nan.w - b.w).abs() < 1e-6);
    }

    #[test]
    fn nda_project_blocks_cloud_and_telemetry() {
        let project = Project {
            id: Uuid::new_v4(),
            title: "Embargoed Review".into(),
            media: MediaRef {
                id: Uuid::new_v4(),
                path: "/tmp/video.mp4".into(),
                duration_ms: 10_000,
                width: 3840,
                height: 2160,
                fps: 60.0,
            },
            is_nda_private: true,
            inference_mode: InferenceMode::Local,
            locale: "vi-VN".into(),
            content_domain: Some("tech".into()),
        };
        assert!(matches!(
            project.allow_cloud_or_telemetry(),
            Err(DomainError::NdaPrivacyBlocked)
        ));
    }

    #[test]
    fn default_models_are_pinned_and_hashed() {
        let models = default_lightweight_models();
        assert!(!models.is_empty());
        for spec in &models {
            assert_eq!(
                spec.sha256.len(),
                64,
                "{} must have a 64-char sha256",
                spec.id
            );
            assert!(
                spec.sha256
                    .chars()
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
                "{} sha256 must be lowercase hex",
                spec.id
            );
            assert!(spec.size_bytes > 0, "{} must declare size_bytes", spec.id);
            let url = &spec.download_url;
            assert!(url.starts_with("https://"), "{} url must be https", spec.id);
            for moving in ["/main/", "/master/", "resolve/main"] {
                assert!(
                    !url.contains(moving),
                    "{} url must be pinned to an immutable revision, found {moving:?} in {url}",
                    spec.id
                );
            }
        }
        for artifact in default_model_manifest(0).models {
            assert_eq!(artifact.sha256.len(), 64);
        }
    }
    /// Each telemetry enum's wire vocabulary is exactly what serde emits for it.
    ///
    /// `EditType`, `FeatureArea` and `CorrectionKind` are `rename_all = "snake_case"`, so their wire
    /// spellings are a rule rather than something the source states — and a backend that writes a SQL
    /// `CHECK` from a guessed spelling stores rows the client can no longer read back, only noticing
    /// once the column is already full. `as_str` and `from_wire` are published so the vocabulary can
    /// be bound instead of guessed; this test binds them to serde, which is the part that can
    /// actually change.
    #[test]
    fn telemetry_enum_wire_vocabulary_matches_serde() {
        for variant in EditType::ALL {
            let serialized = serde_json::to_string(&variant).expect("EditType serializes");
            assert_eq!(
                serialized,
                format!("\"{}\"", variant.as_str()),
                "EditType::{variant:?} is spelled {} on the wire",
                variant.as_str()
            );
            assert_eq!(EditType::from_wire(variant.as_str()), Some(variant));
        }
        for variant in FeatureArea::ALL {
            let serialized = serde_json::to_string(&variant).expect("FeatureArea serializes");
            assert_eq!(
                serialized,
                format!("\"{}\"", variant.as_str()),
                "FeatureArea::{variant:?} is spelled {} on the wire",
                variant.as_str()
            );
            assert_eq!(FeatureArea::from_wire(variant.as_str()), Some(variant));
        }
        for variant in CorrectionKind::ALL {
            let serialized = serde_json::to_string(&variant).expect("CorrectionKind serializes");
            assert_eq!(
                serialized,
                format!("\"{}\"", variant.as_str()),
                "CorrectionKind::{variant:?} is spelled {} on the wire",
                variant.as_str()
            );
            assert_eq!(CorrectionKind::from_wire(variant.as_str()), Some(variant));
        }
    }

    /// A spelling no variant owns reads back as `None`, never as a different variant.
    ///
    /// This is the case a backend meets when it reads a stored row written by a newer client, so the
    /// answer has to be actionable rather than a parse error that takes the whole read down.
    #[test]
    fn unknown_wire_spellings_do_not_resolve_to_a_variant() {
        assert_eq!(EditType::from_wire("WordFix"), None);
        assert_eq!(EditType::from_wire("wordfix"), None);
        assert_eq!(EditType::from_wire(""), None);
        assert_eq!(FeatureArea::from_wire("SpokenPii"), None);
        assert_eq!(CorrectionKind::from_wire("textfix"), None);
        assert_eq!(EditType::ALL.len(), 4);
        assert_eq!(FeatureArea::ALL.len(), 5);
        assert_eq!(CorrectionKind::ALL.len(), 5);
    }
}
