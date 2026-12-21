use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tinycut_ai_audio::{
    LocalAudioEngine, compute_keep_ranges, detect_repeated_takes,
    glossary_apply_report_for_transcript, remap_transcript_for_cuts, source_frame_is_kept,
};
use tinycut_core_domain::{
    AudioRedactRange, BackendConnectionReport, CutSpan, EditDiff, GlossaryApplyHit, GlossaryEntry,
    InferenceMode, JobProgressUpdate, LabelCorrectionFeedback, LabelCorrectionTelemetryBatch,
    MediaRef, ModelIntegrityReport, ModelInstallStatus, ModelManifest, ModelType, NormalizedBox,
    Project, ProjectWorkspaceState, RedactionKind, RedactionTrack, ServerErasureOutcome,
    ShieldConfig, SubtitleStyle, TelemetryErasureReceipt, TelemetryIngestReceipt, TelemetryStatus,
    TextDiffTelemetryBatch,
    Transcript, VisionHardNegativeRequest, WhitelistedFaceInfo, default_model_spec,
};
use tinycut_export_engine::{
    export_ass_with_style, export_cut_edl, export_cut_fcpxml, export_edl, export_fcpxml,
    export_markdown_transcript, export_plain_text,
    export_pii_censor_report_with_cuts, export_premiere_xml,
    export_redaction_fcpxml, export_redaction_premiere_xml, export_csv, export_json, export_srt,
    export_webvtt,
    render_alpha_mask_frame_rgba,
};
use tinycut_gpu_compositor::{CompositorFrameTask, create_best_compositor};
use tinycut_local_store::{GlossaryStore, SqliteStore, WhitelistedFace};
use tinycut_media_engine::{
    FfmpegMediaExtractor, MediaExtractor, apply_keep_range_frame_floor,
    preview_cache_usage as media_preview_cache_usage, purge_preview_proxy_cache,
};
use tinycut_model_hub::ModelManager;
use tinycut_sync_client::{
    CLOCK_SKEW_TOLERANCE_SECS, MAX_TELEMETRY_TEXT_CHARS, CloudBoostBackend, QuarantineReason,
    ApiEndpointConfig, TelemetryClient, quarantine_label_correction_batch,
    quarantine_text_diff_batch, scrub_label_correction, scrub_pii,
    split_label_correction_batch, split_text_diff_batch,
};
use tinycut_vision_shield::{
    LocalVisionEngine, apply_zero_leak_padding, interpolate_boxes_for_frame,
};
use tinycut_vision_shield::image_ops::{
    cap_hard_negative_dims, crop_rgba, encode_png_rgba, resize_rgba_bilinear,
};
use uuid::Uuid;

pub const JOB_PROGRESS_EVENT: &str = "tinycut://job-progress";
const STUDIO_SETTINGS_PREF_KEY: &str = "studio_settings_v1";
const ANONYMOUS_CLIENT_ID_PREF_KEY: &str = "anonymous_client_id";
/// Upper bound on queued rows drained per queue during a single manual flush.
const TELEMETRY_FLUSH_BATCH_LIMIT: usize = 256;

/// Enqueue-time project context a telemetry batch is grouped by (one batch per locale/domain).
type TelemetryContextKey = (String, Option<String>);
type TextDiffGroup = (TelemetryContextKey, Vec<(i64, EditDiff)>);
type LabelCorrectionGroup = (TelemetryContextKey, Vec<(i64, LabelCorrectionFeedback)>);

/// Returns the stable anonymous client id for telemetry batches, generating and
/// persisting one on first use. Never contains identifying data.
fn anonymous_client_id(store: &SqliteStore) -> Result<String, String> {
    if let Some(existing) = store.get_preference(ANONYMOUS_CLIENT_ID_PREF_KEY).map_err(|e| e.to_string())?
        && !existing.trim().is_empty()
    {
        return Ok(existing);
    }
    let generated = Uuid::new_v4().to_string();
    store
        .set_preference(ANONYMOUS_CLIENT_ID_PREF_KEY, &generated)
        .map_err(|e| e.to_string())?;
    Ok(generated)
}

/// The current Unix time in seconds, falling back to `0` on a clock set before 1970: a clock read
/// must never turn a flush into a `panic`, and a stamp of `0` is already reported as implausible
/// by the quarantine rather than crashing the queue drain.
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Formats a queue-group label for a flush failure message: the queue kind plus
/// the group's locale and content domain (`text diffs [en-US / vlog]`).
fn flush_group_label(kind: &str, locale: &str, content_domain: Option<&str>) -> String {
    match content_domain {
        Some(domain) => format!("{kind} [{locale} / {domain}]"),
        None => format!("{kind} [{locale} / any domain]"),
    }
}

/// Reports a group's quarantined rows in `last_flush_failures`' existing vocabulary.
///
/// A quarantine is a *local* refusal, so nothing server-side ever names these rows: the batch
/// never leaves, and the server never gets to say which rule the rows broke. Reporting here is
/// what makes the situation diagnosable instead of silent — the queue id is named so a stuck row
/// can be found, and the cause is stated in terms the user can act on. `reasons` is the
/// quarantine's own diagnosis of what actually fired, so the report never blames the length
/// bound for a row held back for a different reason: a group where *every* row failed the
/// timestamp bound is a device clock problem rather than a telemetry problem, and saying so is
/// the difference between a user correcting their clock and a user watching the same flush fail
/// on every attempt forever; a row held back for an empty `user_final` is a deleted-cue edit the
/// server can never accept, and saying so is the difference between a user re-typing the cue and
/// a user watching the same row fail forever.
fn held_back_failure<T>(
    held_back: &[usize],
    rows: &[(i64, T)],
    label: &str,
    reasons: &[QuarantineReason],
    all_rows_held: bool,
) -> String {
    let cause = if reasons.contains(&QuarantineReason::ImplausibleTimestamp) && all_rows_held {
        format!(
            "every queued row is stamped more than {CLOCK_SKEW_TOLERANCE_SECS}s away from this device's clock — correct the system clock, then sync again"
        )
    } else if reasons.contains(&QuarantineReason::EmptyRequiredField) {
        "a queued row carries no final text — the server refuses a correction whose user_final is empty".to_string()
    } else if reasons.contains(&QuarantineReason::UrlShapedClipRef) {
        "a queued row's audio_clip_ref is a URL — the server refuses a telemetry handle that points at remote media".to_string()
    } else {
        format!("row(s) exceed the published {MAX_TELEMETRY_TEXT_CHARS}-character text bound")
    };
    let ids: Vec<String> = held_back
        .iter()
        .filter_map(|index| rows.get(*index).map(|(id, _)| id.to_string()))
        .collect();
    format!(
        "{label}: kept {} queued row(s), not sent — {cause} (queue ids: {})",
        held_back.len(),
        ids.join(", ")
    )
}

/// The queue row ids of the corrections a batch actually carries, i.e. every queued row a
/// quarantine did **not** hold back — exactly the set a successful upload may delete.
fn sendable_row_ids<T>(held_back: &[usize], rows: &[(i64, T)]) -> Vec<i64> {
    rows.iter()
        .enumerate()
        .filter(|(index, _)| !held_back.contains(index))
        .map(|(_, (id, _))| *id)
        .collect()
}

/// Splits the queue row ids of a quarantined group's sendable rows into the id lists each
/// wire-sized chunk covers, in send order.
///
/// [`split_text_diff_batch`] and [`split_label_correction_batch`] cut a group into contiguous,
/// order-preserving windows whose correction counts sum to the group's sendable total, so the
/// `i`-th window's rows are exactly the `i`-th slice of [`sendable_row_ids`]. Per-chunk deletion
/// then removes only what the server actually accepted: a group that drains partially keeps the
/// failed chunks' rows queued for the next sync instead of deleting rows that never arrived.
/// A chunk length that overshoots the sendable total yields an empty tail rather than a panic —
/// the split and this mapping are computed from the same batch, so the invariant holds in
/// production and the guard is defense in depth.
fn sendable_row_id_chunks<T>(
    held_back: &[usize],
    rows: &[(i64, T)],
    chunk_lens: &[usize],
) -> Vec<Vec<i64>> {
    let sendable = sendable_row_ids(held_back, rows);
    let mut chunks = Vec::with_capacity(chunk_lens.len());
    let mut next = 0usize;
    for &len in chunk_lens {
        let end = next.saturating_add(len).min(sendable.len());
        chunks.push(sendable[next..end].to_vec());
        next = end;
    }
    chunks
}

/// The subset of a chunk's queued row ids that a successful telemetry upload confirms the
/// server persisted — the only ids the drain may delete.
///
/// The published contract lets a backend persist **fewer** rows than the chunk carried (a
/// deduplicating or trimming backend says so through `TelemetryIngestReceipt::accepted`), and
/// the receipt API's documented drain rule is "delete exactly `accepted_of(sent)` rows, keep
/// the rest". Deleting on the 2xx alone would silently drop the unconfirmed rows, so:
///
/// * `Some(receipt)` — delete the first `receipt.accepted_of(sent)` ids, in send order; the
///   receipt clamps a poisoned or oversized count to `sent`, so the kept tail is exactly what
///   the server did not confirm and the next drain retries it.
/// * `None` — a bare success the server accepted without quantifying: the documented reading
///   is *accepted-but-unquantified, never `0`*, so the whole chunk may go.
fn confirmed_row_ids(
    ids: &[i64],
    sent: usize,
    receipt: Option<&TelemetryIngestReceipt>,
) -> Vec<i64> {
    match receipt {
        Some(receipt) => ids.iter().take(receipt.accepted_of(sent)).copied().collect(),
        None => ids.to_vec(),
    }
}

/// Flushes the offline opt-in telemetry queues to a compatible `/v1` server:
/// queued PII-scrubbed text diffs and label corrections are grouped by their
/// enqueue-time project context, uploaded, and only then deleted from SQLite.
/// Rows survive any transport or HTTP failure so nothing is silently lost.
///
/// Groups are flushed **independently**: one group the server rejects (or an
/// unreachable endpoint for that request) no longer aborts the flush, so a
/// single poisoned locale group can never block healthy groups from draining.
/// Per-group failures are reported in `TelemetryStatus::last_flush_failures`
/// and their rows stay queued for the next attempt; the command only returns
/// `Err` when the flush could not start at all (opt-in off, no endpoint, or a
/// local store error).
///
/// Within a group, rows a **published** per-row bound would refuse are quarantined before the
/// batch is built ([`quarantine_text_diff_batch`] / [`quarantine_label_correction_batch`]), so one
/// over-wide row or one wrong device clock costs its own rows rather than the whole group — and
/// never costs it on every subsequent sync either, which is what an all-or-nothing refusal that
/// the client keeps resubmitting amounts to.
///
/// What is left is then split into **wire-sized** batches
/// ([`split_text_diff_batch`] / [`split_label_correction_batch`]) — the pairing the sync-client's
/// own drain rule prescribes — because the `/v1` endpoints bound a request twice (row count **and**
/// serialized bytes) and refuse an over-limit batch **whole** with a non-retryable code. Sending a
/// group as one oversized request would therefore wedge that group on every sync cycle for the
/// life of the queue; draining it in windows means each accepted window deletes only its own rows.
///
/// Within an accepted window the server's [`TelemetryIngestReceipt`] decides what may be deleted:
/// the published contract lets a backend persist **fewer** rows than the window carried, so the
/// drain deletes exactly the confirmed rows and keeps the unconfirmed tail queued (reported in
/// `last_flush_failures`) instead of losing it on the strength of the status code alone.
async fn flush_telemetry_queue_impl(
    store: &SqliteStore,
    endpoint: Option<ApiEndpointConfig>,
) -> Result<TelemetryStatus, String> {
    if !store.get_telemetry_opt_in().map_err(|e| e.to_string())? {
        return Err("telemetry opt-in is disabled — nothing to sync".into());
    }
    let Some(endpoint) = endpoint else {
        return Err(
            "no API base URL configured — set TINYCUT_API_BASE_URL to sync the queue".into(),
        );
    };
    let client = TelemetryClient::new(endpoint);
    let client_id = anonymous_client_id(store)?;
    let app_version = env!("CARGO_PKG_VERSION").to_string();
    let asr_model_version = default_model_spec(ModelType::Asr)
        .map(|s| s.id.clone())
        .unwrap_or_else(|| "unknown".into());
    let llm_model_version = default_model_spec(ModelType::TextFixer).map(|s| s.id.clone());

    // Text diffs: group by (locale, content_domain) so each batch matches the v1 DTO shape.
    let queued = store
        .list_pending_telemetry(TELEMETRY_FLUSH_BATCH_LIMIT)
        .map_err(|e| e.to_string())?;
    let mut groups: Vec<TextDiffGroup> = Vec::new();
    for item in queued {
        let key = (item.locale.clone(), item.content_domain.clone());
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, rows)) => rows.push((item.id, item.diff)),
            None => groups.push((key, vec![(item.id, item.diff)])),
        }
    }
    let mut failures: Vec<String> = Vec::new();
    // One reading of the clock for the whole flush, so every group is quarantined against the
    // same instant and the reported "your clock is off" verdict cannot differ between groups. Both
    // queue kinds are judged against this one instant: a device whose clock is wrong is wrong for
    // its text diffs and its label corrections alike.
    let now = now_unix();
    for ((locale, content_domain), rows) in groups {
        let batch = TextDiffTelemetryBatch {
            anonymous_client_id: client_id.clone(),
            app_version: app_version.clone(),
            asr_model_version: asr_model_version.clone(),
            llm_model_version: llm_model_version.clone(),
            locale: locale.clone(),
            content_domain: content_domain.clone(),
            corrections: rows
                .iter()
                .map(|(_, diff)| EditDiff {
                    // Defense in depth: rows were scrubbed at enqueue time, scrub again
                    // in case older builds queued un-scrubbed payloads.
                    raw_asr: scrub_pii(&diff.raw_asr),
                    llm_draft: diff.llm_draft.as_deref().map(scrub_pii),
                    user_final: scrub_pii(&diff.user_final),
                    edit_type: diff.edit_type,
                    audio_clip_ref: None,
                    // Carry the row's own stamp. Re-stamping here would be the one mistake that
                    // defeats the field: telemetry only leaves the device on an explicit "Sync now",
                    // so a fresh stamp dates every queued row by the flush instead of by the edit.
                    // A row genuinely too old for the skew window is quarantined below rather than
                    // re-dated, which is the honest answer.
                    created_at_unix: diff.created_at_unix,
                })
                .collect(),
        };
        let quarantined = quarantine_text_diff_batch(&batch, now);
        let group_label = flush_group_label("text diffs", &locale, content_domain.as_deref());
        if !quarantined.nothing_held_back() {
            failures.push(held_back_failure(
                &quarantined.held_back,
                &rows,
                &group_label,
                &quarantined.reasons,
                // Was hardcoded `false`, which made the clock cause unreachable for this queue: a
                // device whose clock is off holds every row of its group, and the report said
                // "exceed the 4000-character text bound" about rows whose text was fine. Same
                // computation the label-correction group below has always made.
                quarantined.held_back.len() == rows.len(),
            ));
        }
        // Every row of this group is unsendable: no request, and no ids to delete.
        if quarantined.sendable.corrections.is_empty() {
            continue;
        }
        // Wire-sized drain: the batch-level bounds (row count and serialized bytes) refuse an
        // over-limit request whole and non-retryably, so a group that outgrew them must leave in
        // windows instead of one poisoned request. Each window is its own POST; a window the
        // server accepts deletes only its own rows, and a failed window stays queued while the
        // rest of the group keeps draining.
        let chunks = split_text_diff_batch(&quarantined.sendable);
        let id_chunks = sendable_row_id_chunks(
            &quarantined.held_back,
            &rows,
            &chunks.iter().map(|c| c.corrections.len()).collect::<Vec<_>>(),
        );
        for (chunk, ids) in chunks.into_iter().zip(id_chunks) {
            match client.submit_text_diff_batch_receipt(&chunk).await {
                Ok(receipt) => {
                    // A 2xx alone does not mean the server stored every row: the receipt
                    // names how many it kept, and the unconfirmed tail stays queued instead
                    // of being deleted on the strength of the status code alone.
                    let confirmed =
                        confirmed_row_ids(&ids, chunk.corrections.len(), receipt.as_ref());
                    if confirmed.len() < ids.len() {
                        failures.push(format!(
                            "{group_label}: the server confirmed {} of {} uploaded row(s); {} row(s) stay queued for the next sync",
                            confirmed.len(),
                            ids.len(),
                            ids.len() - confirmed.len(),
                        ));
                    }
                    if !confirmed.is_empty() {
                        store.delete_telemetry_ids(&confirmed).map_err(|e| e.to_string())?;
                    }
                }
                Err(e) => {
                    failures.push(format!("{group_label}: {e}"));
                }
            }
        }
    }

    // Label corrections carry their own locale/content-domain inside each payload;
    // group by that context so one batch never mixes locales.
    let queued_labels = store
        .list_pending_label_corrections(TELEMETRY_FLUSH_BATCH_LIMIT)
        .map_err(|e| e.to_string())?;
    let mut label_groups: Vec<LabelCorrectionGroup> = Vec::new();
    for (id, feedback) in queued_labels {
        let key = (feedback.locale.clone(), feedback.content_domain.clone());
        match label_groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, rows)) => rows.push((id, feedback)),
            None => label_groups.push((key, vec![(id, feedback)])),
        }
    }
    for ((locale, content_domain), rows) in label_groups {
        let batch = LabelCorrectionTelemetryBatch {
            anonymous_client_id: client_id.clone(),
            app_version: app_version.clone(),
            locale: locale.clone(),
            content_domain: content_domain.clone(),
            corrections: rows.iter().map(|(_, fb)| scrub_label_correction(fb)).collect(),
        };
        let quarantined = quarantine_label_correction_batch(&batch, now);
        let group_label =
            flush_group_label("label corrections", &locale, content_domain.as_deref());
        if !quarantined.nothing_held_back() {
            failures.push(held_back_failure(
                &quarantined.held_back,
                &rows,
                &group_label,
                &quarantined.reasons,
                quarantined.held_back.len() == rows.len(),
            ));
        }
        if quarantined.sendable.corrections.is_empty() {
            continue;
        }
        // Same wire-sized drain as the text-diff group above, per chunk.
        let chunks = split_label_correction_batch(&quarantined.sendable);
        let id_chunks = sendable_row_id_chunks(
            &quarantined.held_back,
            &rows,
            &chunks.iter().map(|c| c.corrections.len()).collect::<Vec<_>>(),
        );
        for (chunk, ids) in chunks.into_iter().zip(id_chunks) {
            match client.submit_label_correction_batch_receipt(&chunk).await {
                Ok(receipt) => {
                    // Same partial-ingest rule as the text-diff drain: delete exactly what
                    // the receipt confirms, keep the rest queued.
                    let confirmed =
                        confirmed_row_ids(&ids, chunk.corrections.len(), receipt.as_ref());
                    if confirmed.len() < ids.len() {
                        failures.push(format!(
                            "{group_label}: the server confirmed {} of {} uploaded row(s); {} row(s) stay queued for the next sync",
                            confirmed.len(),
                            ids.len(),
                            ids.len() - confirmed.len(),
                        ));
                    }
                    if !confirmed.is_empty() {
                        store
                            .delete_label_correction_ids(&confirmed)
                            .map_err(|e| e.to_string())?;
                    }
                }
                Err(e) => {
                    failures.push(format!("{group_label}: {e}"));
                }
            }
        }
    }

    let mut status = build_telemetry_status(store)?;
    status.last_flush_failures = failures;
    Ok(status)
}

#[tauri::command]
#[specta::specta]
async fn flush_telemetry_queue(
    state: State<'_, AppState>,
) -> Result<TelemetryStatus, String> {
    let endpoint = ApiEndpointConfig::from_env(std::env::var("TINYCUT_API_TOKEN").ok());
    flush_telemetry_queue_impl(&state.store, endpoint).await
}

/// One-click Right-to-Erasure of opt-in model-improvement telemetry.
///
/// The local half always runs and never depends on the network: every queued text diff and
/// label correction is deleted, the opt-in switch is turned off, and the stored anonymous
/// client id is retired so a later opt-in starts a brand-new identity instead of quietly
/// re-linking to the retired one. The id is read *before* it is retired so the server can
/// erase exactly the rows that were sent under it.
///
/// The server half is best-effort: when a `TINYCUT_API_BASE_URL` is configured the retired
/// id is erased via `DELETE /v1/telemetry/me`, and a transport or HTTP failure is reported
/// as `ServerErasureOutcome::Failed` rather than aborting the local wipe — a user asking to
/// be forgotten must never be left with data on disk because a server was unreachable.
async fn erase_my_telemetry_impl(
    store: &SqliteStore,
    endpoint: Option<ApiEndpointConfig>,
) -> Result<TelemetryErasureReceipt, String> {
    let stored_client_id = store
        .get_preference(ANONYMOUS_CLIENT_ID_PREF_KEY)
        .map_err(|e| e.to_string())?
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty());

    // Local wipe first, so no network failure can leave opt-in rows on disk.
    let text_cleared = store.clear_telemetry_queue().map_err(|e| e.to_string())? as u32;
    let label_cleared = store.clear_label_correction_queue().map_err(|e| e.to_string())? as u32;
    let local_rows_erased = text_cleared.saturating_add(label_cleared);

    // Report whether collection was actually live, so the UI can say "stopped collecting"
    // instead of implying a change that never happened.
    let was_opted_in = store.get_telemetry_opt_in().map_err(|e| e.to_string())?;
    store.set_telemetry_opt_in(false).map_err(|e| e.to_string())?;

    // Retire the anonymous id: `anonymous_client_id` regenerates an empty value on next use.
    let client_id_retired = stored_client_id.is_some();
    if client_id_retired {
        store
            .set_preference(ANONYMOUS_CLIENT_ID_PREF_KEY, "")
            .map_err(|e| e.to_string())?;
    }

    let server_erasure = match (endpoint, stored_client_id) {
        (Some(endpoint), Some(client_id)) => {
            match TelemetryClient::new(endpoint).erase_my_telemetry(&client_id).await {
                Ok(()) => ServerErasureOutcome::Confirmed,
                Err(e) => {
                    // Deliberately not surfaced as an error: the local rows are already gone.
                    tracing::warn!(error = %e, "server-side telemetry erasure could not be confirmed");
                    ServerErasureOutcome::Failed
                }
            }
        }
        _ => ServerErasureOutcome::NoEndpointConfigured,
    };

    Ok(TelemetryErasureReceipt {
        local_rows_erased,
        opt_in_disabled: was_opted_in,
        client_id_retired,
        server_erasure,
    })
}

#[tauri::command]
#[specta::specta]
async fn erase_my_telemetry(
    state: State<'_, AppState>,
) -> Result<TelemetryErasureReceipt, String> {
    let endpoint = ApiEndpointConfig::from_env(std::env::var("TINYCUT_API_TOKEN").ok());
    erase_my_telemetry_impl(&state.store, endpoint).await
}

fn read_studio_setting_bool(store: &SqliteStore, field: &str, default: bool) -> bool {
    let Ok(Some(raw)) = store.get_preference(STUDIO_SETTINGS_PREF_KEY) else {
        return default;
    };
    serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.get(field).and_then(|b| b.as_bool()))
        .unwrap_or(default)
}

pub struct AppState {
    pub store: SqliteStore,
    pub media: FfmpegMediaExtractor,
    pub models: ModelManager,
    pub proxy_cache_dir: PathBuf,
    pub cached_track_embeddings: Mutex<HashMap<(Uuid, u64), Vec<f32>>>,
}

impl AppState {
    fn new(data_dir: Option<PathBuf>) -> Self {
        let base_dir = resolve_app_data_dir(data_dir);
        let store = open_store_in(&base_dir).unwrap_or_else(|_| {
            SqliteStore::open_in_memory().expect("in-memory sqlite fallback must open")
        });
        let models = if std::env::var("TINYCUT_MODELS_DIR")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            ModelManager::default()
        } else {
            ModelManager::with_dir(base_dir.join("models"))
        };
        let proxy_cache_dir = base_dir.join("proxies");
        Self {
            store,
            media: FfmpegMediaExtractor::default(),
            models,
            proxy_cache_dir,
            cached_track_embeddings: Mutex::new(HashMap::new()),
        }
    }

    fn audio_engine(&self) -> LocalAudioEngine {
        LocalAudioEngine::from_model_manager(&self.models)
    }

    fn vision_engine(&self) -> LocalVisionEngine {
        LocalVisionEngine::from_model_manager(&self.models)
    }
}

fn emit_progress(
    app: &tauri::AppHandle,
    job: &str,
    stage: &str,
    percent: u8,
    message: impl Into<String>,
) {
    let payload = JobProgressUpdate {
        job: job.to_string(),
        stage: stage.to_string(),
        percent: percent.min(100),
        message: message.into(),
    };
    let _ = app.emit(JOB_PROGRESS_EVENT, payload);
}

fn resolve_app_data_dir(tauri_data_dir: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = tauri_data_dir {
        return dir;
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".tinycut")
}

/// Grants the WebView asset protocol read access to exactly one media file.
/// The static `assetProtocol.scope` in `tauri.conf.json` is empty, so the WebView can only
/// stream files the user explicitly opened (or the app's own proxy cache).
fn allow_asset_file(app: &tauri::AppHandle, path: &Path) {
    if path.is_file() {
        let _ = app.asset_protocol_scope().allow_file(path);
    }
}

fn open_store_in(base_dir: &Path) -> Result<SqliteStore, String> {
    std::fs::create_dir_all(base_dir).map_err(|e| e.to_string())?;
    SqliteStore::open(base_dir.join("tinycut.sqlite")).map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
async fn pick_media_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(move || {
        let picked = app
            .dialog()
            .file()
            .set_title("Open Video or Audio")
            .add_filter(
                "Media Files",
                &[
                    "mp4", "mov", "mkv", "webm", "m4v", "avi", "wav", "mp3", "m4a", "flac", "ogg",
                ],
            )
            .blocking_pick_file();
        Ok(picked.and_then(|fp| fp.into_path().ok().map(|p| p.display().to_string())))
    })
    .await
    .map_err(|e| format!("file picker failed: {e}"))?
}

#[tauri::command]
#[specta::specta]
async fn pick_save_path(
    app: tauri::AppHandle,
    default_name: String,
    extension: String,
) -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(move || {
        let ext = extension.trim().trim_start_matches('.').to_string();
        let mut dialog = app
            .dialog()
            .file()
            .set_title("Save Export")
            .set_file_name(default_name);
        if !ext.is_empty() {
            let label = format!("{} files", ext.to_uppercase());
            dialog = dialog.add_filter(label, &[ext.as_str()]);
        }
        let picked = dialog.blocking_save_file();
        Ok(picked.and_then(|fp| fp.into_path().ok().map(|p| p.display().to_string())))
    })
    .await
    .map_err(|e| format!("save dialog failed: {e}"))?
}

#[tauri::command]
#[specta::specta]
fn get_bundled_demo_path(app: tauri::AppHandle) -> Option<String> {
    let found = find_demo_path(app.path().resource_dir().ok());
    if let Some(p) = found.as_deref() {
        allow_asset_file(&app, Path::new(p));
    }
    found
}

fn find_demo_path(resource_dir: Option<PathBuf>) -> Option<String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    // Packaged app: bundled via `bundle.resources` in tauri.conf.json.
    if let Some(dir) = resource_dir {
        candidates.push(dir.join("demo/tinycut_demo.mp4"));
    }
    // Development repo layout: apps/ui-shell/src-tauri/../../../demo/tinycut_demo.mp4
    let manifest_demo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../demo/tinycut_demo.mp4");
    candidates.push(manifest_demo);
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("demo/tinycut_demo.mp4"));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("demo/tinycut_demo.mp4"));
        candidates.push(dir.join("../Resources/demo/tinycut_demo.mp4"));
    }
    for cand in candidates {
        if cand.is_file() {
            let resolved = cand.canonicalize().unwrap_or(cand);
            return Some(resolved.display().to_string());
        }
    }
    None
}

#[tauri::command]
#[specta::specta]
fn probe_media(state: State<'_, AppState>, path: String) -> Result<MediaRef, String> {
    state
        .media
        .probe_media(Path::new(&path))
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
fn open_project_from_path(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    path: String,
    is_nda_private: bool,
) -> Result<Project, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("media path cannot be empty".into());
    }
    let path_obj = Path::new(trimmed);
    if !path_obj.is_file() {
        return Err(format!("media file not found: {trimmed}"));
    }
    let canonical = path_obj
        .canonicalize()
        .unwrap_or_else(|_| path_obj.to_path_buf());
    let canonical_str = canonical.display().to_string();
    allow_asset_file(&app, &canonical);

    let mut media = state
        .media
        .probe_media(&canonical)
        .map_err(|e| format!("failed to probe media file {canonical_str}: {e}"))?;
    media.path = canonical_str.clone();

    // Reuse existing project entry (and its saved workspace) if this exact file is already in SQLite.
    if let Ok(existing_projects) = state.store.list_projects()
        && let Some(mut existing) = existing_projects.into_iter().find(|p| {
            p.media.path == canonical_str
                || Path::new(&p.media.path)
                    .canonicalize()
                    .ok()
                    .is_some_and(|c| c == canonical)
        })
    {
        media.id = existing.media.id;
        existing.media = media;
        existing.is_nda_private = is_nda_private;
        state
            .store
            .save_project(&existing)
            .map_err(|e| e.to_string())?;
        return Ok(existing);
    }

    let title = canonical
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Untitled Project")
        .to_string();
    let project = Project {
        id: Uuid::new_v4(),
        title,
        media,
        is_nda_private,
        inference_mode: InferenceMode::Local,
        locale: "en-US".into(),
        content_domain: Some("creator".into()),
    };
    state
        .store
        .save_project(&project)
        .map_err(|e| e.to_string())?;
    Ok(project)
}

#[tauri::command]
#[specta::specta]
fn list_recent_projects(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<Project>, String> {
    let projects = state.store.list_projects().map_err(|e| e.to_string())?;
    for project in &projects {
        allow_asset_file(&app, Path::new(&project.media.path));
    }
    Ok(projects)
}

#[tauri::command]
#[specta::specta]
fn save_project(state: State<'_, AppState>, project: Project) -> Result<(), String> {
    state
        .store
        .save_project(&project)
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
fn delete_project(state: State<'_, AppState>, project_id: Uuid) -> Result<Vec<Project>, String> {
    state
        .store
        .delete_project(project_id)
        .map_err(|e| e.to_string())?;
    state.store.list_projects().map_err(|e| e.to_string())
}

/// Duplicates a project (row + saved workspace) under a fresh id with a unique
/// `"<title> (copy)"` name, returning the new project. The Studio lists the copy
/// right below its source, so an edited take can be compared or re-cut without
/// losing the original.
#[tauri::command]
#[specta::specta]
fn duplicate_project(
    state: State<'_, AppState>,
    project_id: Uuid,
) -> Result<Project, String> {
    state
        .store
        .duplicate_project(project_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("project {project_id} not found"))
}

#[tauri::command]
#[specta::specta]
fn save_workspace_state(
    state: State<'_, AppState>,
    workspace: ProjectWorkspaceState,
) -> Result<(), String> {
    state
        .store
        .save_workspace_state(&workspace)
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
fn load_workspace_state(
    state: State<'_, AppState>,
    project_id: Uuid,
) -> Result<Option<ProjectWorkspaceState>, String> {
    state
        .store
        .load_workspace_state(project_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
async fn prepare_preview_proxy(
    state: State<'_, AppState>,
    media: MediaRef,
) -> Result<String, String> {
    let extractor = state.media.clone();
    let cache_dir = state.proxy_cache_dir.clone();
    tokio::task::spawn_blocking(move || {
        extractor
            .build_preview_proxy(&media, &cache_dir)
            .map(|p| p.display().to_string())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("preview proxy worker failed: {e}"))?
}

#[tauri::command]
#[specta::specta]
async fn extract_waveform(
    state: State<'_, AppState>,
    media: MediaRef,
    buckets: u32,
) -> Result<Vec<f32>, String> {
    let extractor = state.media.clone();
    let cache_dir = state.proxy_cache_dir.clone();
    let count = (buckets as usize).clamp(16, 2048);
    tokio::task::spawn_blocking(move || {
        // Disk-cached: reopening a project no longer re-decodes the audio track;
        // a replaced file or a new bucket count invalidates the row automatically.
        extractor
            .extract_waveform_peaks_cached(&media, count, &cache_dir)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("waveform worker failed: {e}"))?
}

/// Disk footprint of the on-device preview proxy cache, for the Studio's
/// "free up space" action. Finished waveform rows are not counted (they are a
/// few KB each and the purge keeps them).
#[derive(serde::Serialize, specta::Type)]
struct PreviewCacheUsageInfo {
    proxy_files: usize,
    proxy_bytes: u64,
    temp_files: usize,
    temp_bytes: u64,
}

/// Outcome of a user-triggered preview cache purge.
#[derive(serde::Serialize, specta::Type)]
struct PreviewCacheClearResult {
    freed_bytes: u64,
    removed_proxies: usize,
    removed_temp_files: usize,
    remaining_files: usize,
    remaining_bytes: u64,
}

#[tauri::command]
#[specta::specta]
async fn preview_cache_usage(state: State<'_, AppState>) -> Result<PreviewCacheUsageInfo, String> {
    let cache_dir = state.proxy_cache_dir.clone();
    tokio::task::spawn_blocking(move || {
        media_preview_cache_usage(&cache_dir)
            .map(|u| PreviewCacheUsageInfo {
                proxy_files: u.proxy_files,
                proxy_bytes: u.proxy_bytes,
                temp_files: u.temp_files,
                temp_bytes: u.temp_bytes,
            })
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("preview cache worker failed: {e}"))?
}

/// Deletes every cached preview proxy and temp file (the user-facing "free up
/// space" purge); the tiny finished waveform rows survive. Cached proxies are
/// rebuilt on next open, so nothing is lost but disk space.
#[tauri::command]
#[specta::specta]
async fn clear_preview_cache(state: State<'_, AppState>) -> Result<PreviewCacheClearResult, String> {
    let cache_dir = state.proxy_cache_dir.clone();
    tokio::task::spawn_blocking(move || {
        purge_preview_proxy_cache(&cache_dir)
            .map(|s| PreviewCacheClearResult {
                freed_bytes: s.freed_bytes(),
                removed_proxies: s.evicted_entries,
                removed_temp_files: s.reclaimed_tmp_files,
                remaining_files: s.remaining_entries,
                remaining_bytes: s.remaining_bytes,
            })
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("preview cache worker failed: {e}"))?
}

#[tauri::command]
#[specta::specta]
async fn transcribe_local(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    media: MediaRef,
    locale: Option<String>,
) -> Result<Transcript, String> {
    let use_glossary = read_studio_setting_bool(&state.store, "enableGlossaryInjection", true);
    let use_llm_cleanup = read_studio_setting_bool(&state.store, "enableLlmCleanup", true);
    let preferred = if use_glossary {
        state
            .store
            .list_preferred_terms()
            .map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };
    let entries = if use_glossary {
        state.store.all_entries().map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };
    let mut audio = state.audio_engine();
    if let Some(loc) = locale
        && !loc.trim().is_empty()
    {
        audio.locale = loc.trim().to_string();
    }
    emit_progress(&app, "transcribe", "asr", 15, "Running local Whisper ASR…");
    tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Handle::current();
        let raw = rt
            .block_on(audio.transcribe_local(&media, &preferred))
            .map_err(|e| e.to_string())?;
        if !use_llm_cleanup {
            emit_progress(&app, "transcribe", "done", 100, "Raw ASR transcription complete");
            return Ok(raw);
        }
        emit_progress(
            &app,
            "transcribe",
            "cleanup",
            80,
            if use_glossary {
                "Applying Personal Glossary & punctuation cleanup…"
            } else {
                "Applying local LLM punctuation cleanup…"
            },
        );
        let cleaned = rt
            .block_on(audio.fix_subtitles_local(&raw, &entries))
            .map_err(|e| e.to_string())?;
        emit_progress(&app, "transcribe", "done", 100, "Transcription complete");
        Ok(cleaned)
    })
    .await
    .map_err(|e| format!("transcription worker failed: {e}"))?
}

#[tauri::command]
#[specta::specta]
async fn fix_subtitles_local(
    state: State<'_, AppState>,
    transcript: Transcript,
) -> Result<Transcript, String> {
    let use_glossary = read_studio_setting_bool(&state.store, "enableGlossaryInjection", true);
    let entries = if use_glossary {
        state.store.all_entries().map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };
    let audio = state.audio_engine();
    tokio::task::spawn_blocking(move || {
        tokio::runtime::Handle::current()
            .block_on(audio.fix_subtitles_local(&transcript, &entries))
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("subtitle fixer worker failed: {e}"))?
}

/// Reports which Personal Glossary terms a cleanup would rewrite in `transcript`
/// and how often each matched, read from the same store entries and the same
/// `enableGlossaryInjection` setting the fixer honors — so the toast the UI shows
/// after "Fix Subtitles" can never claim a term the applied cleanup did not change.
#[tauri::command]
#[specta::specta]
fn glossary_apply_report_cmd(
    state: State<'_, AppState>,
    transcript: Transcript,
) -> Result<Vec<GlossaryApplyHit>, String> {
    let use_glossary = read_studio_setting_bool(&state.store, "enableGlossaryInjection", true);
    let entries = if use_glossary {
        state.store.all_entries().map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };
    Ok(glossary_apply_report_for_transcript(&transcript, &entries))
}

#[tauri::command]
#[specta::specta]
async fn detect_silences_local(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    media: MediaRef,
    min_silence_ms: u32,
) -> Result<Vec<CutSpan>, String> {
    let audio = state.audio_engine();
    emit_progress(
        &app,
        "auto_cut",
        "vad",
        25,
        "Running Silero-VAD silence analysis…",
    );
    tokio::task::spawn_blocking(move || {
        let spans = audio
            .detect_silences_for_media(&media, u64::from(min_silence_ms.max(150)))
            .map_err(|e| e.to_string())?;
        emit_progress(
            &app,
            "auto_cut",
            "done",
            100,
            format!("Detected {} silence span(s)", spans.len()),
        );
        Ok(spans)
    })
    .await
    .map_err(|e| format!("silence detector worker failed: {e}"))?
}

#[tauri::command]
#[specta::specta]
fn detect_repeated_takes_local(transcript: Transcript) -> Vec<CutSpan> {
    detect_repeated_takes(&transcript, 0.65)
}

#[tauri::command]
#[specta::specta]
fn upsert_glossary_term(
    state: State<'_, AppState>,
    spoken_variant: String,
    preferred_term: String,
) -> Result<Vec<GlossaryEntry>, String> {
    state
        .store
        .upsert_glossary_term(&spoken_variant, &preferred_term)
        .map_err(|e| e.to_string())?;
    state.store.all_entries().map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
fn delete_glossary_term(
    state: State<'_, AppState>,
    spoken_variant: String,
) -> Result<Vec<GlossaryEntry>, String> {
    state
        .store
        .delete_glossary_term(&spoken_variant)
        .map_err(|e| e.to_string())?;
    state.store.all_entries().map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
fn list_glossary(state: State<'_, AppState>) -> Result<Vec<GlossaryEntry>, String> {
    state.store.all_entries().map_err(|e| e.to_string())
}

/// The one frame-rate rule every export path shares lives in
/// [`tinycut_media_engine::FfmpegMediaExtractor::resolve_export_fps`]: a media ref whose `fps`
/// was never probed (a hand-edited workspace JSON, an audio-only probe result carried into a
/// video flow, or a poisoned value) falls back to a fresh container probe, then to 30 fps —
/// never to `1.0`, and never to a bare 30 fps while the burn-in stream resolves the container's
/// real rate. Subtitle timecodes, the burn-in redacted video and its matching alpha-mask matte
/// must all be written at the *same* rate, or the overlay drifts across every clip; a 25 fps
/// source through an `fps: 0` ref must not matte at 30 fps beside a 25 fps burn-in.
///
/// `safe_export_fps` used to be that rule locally — ref fps or 30 — which was correct until the
/// burn-in stream learned to probe the container itself: the two paths then disagreed on every
/// unprobed ref, and the alpha mask drifted 20% against its video. All callers now resolve
/// through the media engine so the answer cannot fork again.

#[tauri::command]
#[specta::specta]
fn export_subtitles(
    transcript: Transcript,
    media: MediaRef,
    format: String,
    cut_spans: Option<Vec<CutSpan>>,
    subtitle_style: Option<SubtitleStyle>,
) -> Result<String, String> {
    let cuts = cut_spans.unwrap_or_default();
    let has_cuts = cuts.iter().any(|c| c.enabled && c.end_ms > c.start_ms);
    let effective_fps = FfmpegMediaExtractor::default().resolve_export_fps(&media);

    match format.as_str() {
        "cut_edl" => {
            let keep = compute_keep_ranges(media.duration_ms, &cuts);
            Ok(export_cut_edl(&keep, effective_fps))
        }
        "cut_fcpxml" => {
            let keep = compute_keep_ranges(media.duration_ms, &cuts);
            Ok(export_cut_fcpxml(&keep, &media))
        }
        _ => {
            let effective = if has_cuts {
                remap_transcript_for_cuts(&transcript, &cuts)
            } else {
                transcript
            };
            match format.as_str() {
                "srt" => Ok(export_srt(&effective)),
                "ass" => {
                    let style = subtitle_style.unwrap_or_default();
                    Ok(export_ass_with_style(&effective, &style))
                }
                "fcpxml" => Ok(export_fcpxml(&effective, &media)),
                "premiere_xml" => Ok(export_premiere_xml(&effective, &media)),
                "edl" => Ok(export_edl(&effective, effective_fps)),
                "txt" => Ok(export_plain_text(&effective)),
                "markdown" => Ok(export_markdown_transcript(&effective)),
                "vtt" => Ok(export_webvtt(&effective)),
                "csv" => Ok(export_csv(&effective)),
                "json" => Ok(export_json(&effective)),
                other => Err(format!("unsupported export format: {other}")),
            }
        }
    }
}

#[tauri::command]
#[specta::specta]
fn export_redaction_xml(
    tracks: Vec<RedactionTrack>,
    media: MediaRef,
    config: ShieldConfig,
    format: String,
    cut_spans: Option<Vec<CutSpan>>,
) -> Result<String, String> {
    // Cut-aware like every other export path: when the project carries enabled jump cuts,
    // the keyframed overlay is remapped onto the post-cut timeline the export builds.
    let cuts = cut_spans.unwrap_or_default();
    match format.as_str() {
        "fcpxml" => Ok(export_redaction_fcpxml(&tracks, &media, &config, &cuts)),
        "premiere_xml" => Ok(export_redaction_premiere_xml(&tracks, &media, &config, &cuts)),
        other => Err(format!("unsupported redaction XML format: {other}")),
    }
}

/// Renders the Markdown Spoken PII censor report: the exact beep/mute windows
/// the exporter will apply (Zero-Leak padded and coalesced), timings only.
///
/// Jump-cut exports trim the audio to the enabled cuts *after* the censor pass, so the report
/// is cut-aware: when the caller's cut spans remove audio, windows swallowed by a cut are
/// dropped and windows straddling a cut boundary are clipped to the surviving ranges, exactly
/// as [`export_smart_cut_video`] / [`export_smart_cut_audio`] apply them. The keep plan also
/// goes through the one sub-frame sliver rule
/// ([`tinycut_media_engine::apply_keep_range_frame_floor`]) at the export's resolved rate, so
/// the report never describes a sliver window the jump-cut exports dropped. An all-sliver (or
/// all-cut) plan floors to empty — the exports refuse such a plan outright, and the report then
/// falls back to describing the source timeline, exactly as the all-cut case always did.
#[tauri::command]
#[specta::specta]
async fn export_pii_censor_report_cmd(
    state: State<'_, AppState>,
    audio_redactions: Vec<AudioRedactRange>,
    media: MediaRef,
    cut_spans: Vec<CutSpan>,
) -> Result<String, String> {
    let extractor = state.media.clone();
    tokio::task::spawn_blocking(move || {
        let has_enabled_cuts = cut_spans
            .iter()
            .any(|c| c.enabled && c.end_ms > c.start_ms);
        let keep_ranges = if has_enabled_cuts {
            let plan = compute_keep_ranges(media.duration_ms, &cut_spans);
            apply_keep_range_frame_floor(&plan, extractor.resolve_export_fps(&media))
        } else {
            Vec::new()
        };
        Ok(export_pii_censor_report_with_cuts(
            &audio_redactions,
            &keep_ranges,
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
#[specta::specta]
#[allow(clippy::too_many_arguments)]
async fn export_redacted_video(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    media: MediaRef,
    tracks: Vec<RedactionTrack>,
    config: ShieldConfig,
    audio_redactions: Vec<AudioRedactRange>,
    cut_spans: Option<Vec<CutSpan>>,
    output_path: String,
) -> Result<String, String> {
    let trimmed = output_path.trim().to_string();
    if trimmed.is_empty() {
        return Err("output path cannot be empty".into());
    }
    if media.width == 0 || media.height == 0 {
        return Err("video export requires a media file with a video stream".into());
    }
    let extractor = state.media.clone();
    emit_progress(
        &app,
        "export_video",
        "prepare",
        2,
        "Preparing GPU compositor & FFmpeg encoder…",
    );
    tokio::task::spawn_blocking(move || {
        // The stream is opened **first** because it owns the frame-rate decision: it CFR-
        // normalizes the decode at [`FfmpegMediaExtractor::resolve_export_fps`]'s rate — the
        // media ref's fps, a fresh container probe, or the shared 30 fps fallback — in that
        // order — and reports the rate it settled on. Resolving the rate locally (the old
        // `safe_export_fps(media.fps)`) meant an unprobed ref (`fps: 0`, an older workspace
        // build) decoded frames at the source's native pace while the writer stamped them
        // 30 fps: a 25 fps source exported 1.2× long, keep-span decisions ran against the
        // wrong clock, and the ms-trimmed audio desynced.
        let stream = extractor
            .stream_all_frames_rgba(&media)
            .map_err(|e| e.to_string())?;
        let fps = stream.effective_fps();
        let total_frames = ((media.duration_ms as f64 / 1000.0) * fps as f64)
            .round()
            .max(1.0) as u64;
        let padded_tracks: Vec<RedactionTrack> = tracks
            .iter()
            .map(|t| apply_zero_leak_padding(t, &config, total_frames))
            .collect();

        let cuts = cut_spans.unwrap_or_default();
        let has_enabled_cuts = cuts.iter().any(|c| c.enabled && c.end_ms > c.start_ms);
        let keep_ranges: Vec<(u64, u64)> = if has_enabled_cuts {
            let ranges = compute_keep_ranges(media.duration_ms, &cuts);
            if ranges.is_empty() {
                return Err("All timeline ranges are cut; disable at least one cut to export".into());
            }
            // The one sub-frame sliver rule: the burn-in, the alpha mask and the plain
            // jump-cut exports all drop the same keep ranges shorter than one frame at the
            // stream's resolved rate, so one project produces one timeline in every format
            // — and the audio atrim below can never keep a sliver the video dropped.
            let floored = apply_keep_range_frame_floor(&ranges, fps);
            if floored.is_empty() {
                return Err(
                    "Every kept range is shorter than one video frame; widen the gaps between cuts"
                        .into(),
                );
            }
            floored
        } else {
            Vec::new()
        };

        let width = stream.width();
        let height = stream.height();
        let out_path = PathBuf::from(&trimmed);
        let audio_src = Path::new(&media.path);
        let mut writer = extractor
            .open_video_writer_with_audio_redactions_and_keep_ranges(
                width,
                height,
                fps,
                Some(audio_src),
                &audio_redactions,
                &keep_ranges,
                &out_path,
            )
            .map_err(|e| e.to_string())?;

        let compositor = create_best_compositor();
        let mut last_pct: u8 = 2;
        let mut written_frames: u64 = 0;
        for frame_res in stream {
            let frame = frame_res.map_err(|e| e.to_string())?;
            if has_enabled_cuts {
                let frame_ms =
                    ((frame.frame_index as f64) * 1000.0 / fps as f64).round() as u64;
                if !source_frame_is_kept(frame_ms, &keep_ranges) {
                    continue;
                }
            }

            let boxes = interpolate_boxes_for_frame(&padded_tracks, frame.frame_index);
            if boxes.is_empty() {
                writer
                    .write_frame_rgba(&frame.rgba)
                    .map_err(|e| e.to_string())?;
            } else {
                let task = CompositorFrameTask {
                    frame_index: frame.frame_index,
                    style: config.blur_style,
                    boxes,
                };
                let rendered = compositor
                    .render_frame_rgba8(frame.width, frame.height, &frame.rgba, &task)
                    .map_err(|e| e.to_string())?;
                writer
                    .write_frame_rgba(&rendered)
                    .map_err(|e| e.to_string())?;
            }
            written_frames += 1;
            let pct = (5 + ((frame.frame_index.min(total_frames) * 90) / total_frames)) as u8;
            if pct > last_pct {
                last_pct = pct;
                emit_progress(
                    &app,
                    "export_video",
                    "render",
                    pct,
                    format!("Rendering frame {}/{}…", frame.frame_index + 1, total_frames),
                );
            }
        }
        if written_frames == 0 {
            return Err("No frames remained after applying Smart Auto-Cut spans".into());
        }
        emit_progress(&app, "export_video", "finalize", 97, "Finalizing MP4…");
        writer.finish().map_err(|e| e.to_string())?;
        let done_msg = if has_enabled_cuts {
            "Redacted Jump-Cut MP4 exported"
        } else {
            "Redacted MP4 exported"
        };
        emit_progress(&app, "export_video", "done", 100, done_msg);
        Ok(out_path.display().to_string())
    })
    .await
    .map_err(|e| format!("burn-in video export worker failed: {e}"))?
}

#[tauri::command]
#[specta::specta]
async fn export_alpha_mask_video(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    media: MediaRef,
    tracks: Vec<RedactionTrack>,
    config: ShieldConfig,
    cut_spans: Option<Vec<CutSpan>>,
    output_path: String,
) -> Result<String, String> {
    let trimmed = output_path.trim().to_string();
    if trimmed.is_empty() {
        return Err("output path cannot be empty".into());
    }
    if media.width == 0 || media.height == 0 {
        return Err("alpha-mask export requires a media file with a video stream".into());
    }
    let extractor = state.media.clone();
    emit_progress(
        &app,
        "export_alpha",
        "prepare",
        2,
        "Preparing transparent alpha-mask encoder…",
    );
    tokio::task::spawn_blocking(move || {
        let width = media.width.max(2);
        let height = media.height.max(2);
        // The same one frame-rate rule as the burn-in export
        // ([`FfmpegMediaExtractor::resolve_export_fps`]): the mask and the video it mattes
        // must share a rate, so an unprobed ref resolves the container's real rate here too —
        // never a bare 30 fps beside a 25 fps burn-in (20% matte drift), and never `1.0`,
        // which used to render the matte 30× too short and let the NLE overlay drift across
        // the whole clip.
        let fps = extractor.resolve_export_fps(&media);
        let total_frames = ((media.duration_ms as f64 / 1000.0) * fps as f64)
            .round()
            .max(1.0) as u64;
        let padded_tracks: Vec<RedactionTrack> = tracks
            .iter()
            .map(|t| apply_zero_leak_padding(t, &config, total_frames))
            .collect();

        // Cut-aware like every other export path: a jump-cut MP4 drops its cut frames, so the
        // overlay matte must drop them too — one mask frame per *surviving* video frame, or the
        // compositor drifts across every jump in the NLE.
        let cuts = cut_spans.unwrap_or_default();
        let has_enabled_cuts = cuts.iter().any(|c| c.enabled && c.end_ms > c.start_ms);
        let keep_ranges: Vec<(u64, u64)> = if has_enabled_cuts {
            let ranges = compute_keep_ranges(media.duration_ms, &cuts);
            if ranges.is_empty() {
                return Err("All timeline ranges are cut; disable at least one cut to export".into());
            }
            // The one sub-frame sliver rule, at the same resolved rate as the burn-in it
            // mattes: the matte drops exactly the keep ranges the video export drops, so the
            // overlay can never carry a mask frame for a sliver the video cut away.
            let floored = apply_keep_range_frame_floor(&ranges, fps);
            if floored.is_empty() {
                return Err(
                    "Every kept range is shorter than one video frame; widen the gaps between cuts"
                        .into(),
                );
            }
            floored
        } else {
            Vec::new()
        };

        let out_path = PathBuf::from(&trimmed);
        let mut writer = extractor
            .open_alpha_mask_writer(width, height, fps, &out_path)
            .map_err(|e| e.to_string())?;

        let mut last_pct: u8 = 2;
        let mut written_frames: u64 = 0;
        for frame_index in 0..total_frames {
            if has_enabled_cuts {
                let frame_ms =
                    ((frame_index as f64) * 1000.0 / fps as f64).round() as u64;
                if !source_frame_is_kept(frame_ms, &keep_ranges) {
                    continue;
                }
            }
            let boxes = interpolate_boxes_for_frame(&padded_tracks, frame_index);
            let mask_rgba = render_alpha_mask_frame_rgba(width, height, &boxes);
            writer
                .write_frame_rgba(&mask_rgba)
                .map_err(|e| e.to_string())?;
            written_frames += 1;
            let pct = (5 + ((frame_index * 90) / total_frames)) as u8;
            if pct > last_pct {
                last_pct = pct;
                emit_progress(
                    &app,
                    "export_alpha",
                    "render",
                    pct,
                    format!("Writing alpha mask frame {}/{}…", frame_index + 1, total_frames),
                );
            }
        }
        if written_frames == 0 {
            return Err("No frames remained after applying Smart Auto-Cut spans".into());
        }
        emit_progress(&app, "export_alpha", "finalize", 97, "Finalizing alpha mask…");
        writer.finish().map_err(|e| e.to_string())?;
        let done_msg = if has_enabled_cuts {
            "Cut-aware Alpha mask video exported"
        } else {
            "Alpha mask video exported"
        };
        emit_progress(&app, "export_alpha", "done", 100, done_msg);
        Ok(out_path.display().to_string())
    })
    .await
    .map_err(|e| format!("alpha mask export worker failed: {e}"))?
}

#[tauri::command]
#[specta::specta]
async fn export_smart_cut_video(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    media: MediaRef,
    cut_spans: Vec<CutSpan>,
    audio_redactions: Vec<AudioRedactRange>,
    output_path: String,
) -> Result<String, String> {
    let trimmed = output_path.trim().to_string();
    if trimmed.is_empty() {
        return Err("output path cannot be empty".into());
    }
    let keep_ranges = compute_keep_ranges(media.duration_ms, &cut_spans);
    if keep_ranges.is_empty() {
        return Err("all media is cut; enable at least one kept range".into());
    }
    let extractor = state.media.clone();
    emit_progress(
        &app,
        "export_cut",
        "render",
        25,
        format!("Exporting jump-cut MP4 ({} kept clips)…", keep_ranges.len()),
    );
    tokio::task::spawn_blocking(move || {
        let out_path = PathBuf::from(&trimmed);
        let saved = extractor
            .export_smart_cut_video(&media, &keep_ranges, &audio_redactions, &out_path)
            .map_err(|e| e.to_string())?;
        emit_progress(&app, "export_cut", "done", 100, "Smart Auto-Cut MP4 exported");
        Ok(saved.display().to_string())
    })
    .await
    .map_err(|e| format!("smart cut export worker failed: {e}"))?
}

/// Audio-only sibling of [`export_smart_cut_video`]: jump-cuts an audio file (podcast, voice
/// memo) with the same keep ranges and spoken-PII censor, writing `.mp3` / `.m4a` / `.wav`.
#[tauri::command]
#[specta::specta]
async fn export_smart_cut_audio(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    media: MediaRef,
    cut_spans: Vec<CutSpan>,
    audio_redactions: Vec<AudioRedactRange>,
    output_path: String,
) -> Result<String, String> {
    let trimmed = output_path.trim().to_string();
    if trimmed.is_empty() {
        return Err("output path cannot be empty".into());
    }
    let keep_ranges = compute_keep_ranges(media.duration_ms, &cut_spans);
    if keep_ranges.is_empty() {
        return Err("all media is cut; enable at least one kept range".into());
    }
    let extractor = state.media.clone();
    emit_progress(
        &app,
        "export_cut",
        "render",
        25,
        format!("Exporting jump-cut audio ({} kept clips)…", keep_ranges.len()),
    );
    tokio::task::spawn_blocking(move || {
        let out_path = PathBuf::from(&trimmed);
        let saved = extractor
            .export_smart_cut_audio(&media, &keep_ranges, &audio_redactions, &out_path)
            .map_err(|e| e.to_string())?;
        emit_progress(&app, "export_cut", "done", 100, "Smart Auto-Cut audio exported");
        Ok(saved.display().to_string())
    })
    .await
    .map_err(|e| format!("smart cut audio export worker failed: {e}"))?
}

/// Writes `contents` to `target` **atomically**: the bytes land in a sibling temp file
/// first, then a single rename replaces the target name. A write that fails mid-way
/// (full disk, lost permission, cancelled export) therefore never leaves a truncated
/// file under the name the user picked for a good export — the same "no partial
/// exports" rule [`tinycut_media_engine::FrameVideoWriter`] enforces for burned-in
/// video — and a pre-existing file stays untouched until the full replacement is
/// ready. The temp file is removed whenever anything goes wrong.
fn write_text_atomically(target: &Path, contents: &str) -> Result<(), String> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let file_name = target
        .file_name()
        .filter(|n| !n.is_empty())
        .ok_or_else(|| format!("cannot save: {} has no file name", target.display()))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(
        ".{}.tinycut-tmp-{}-{nanos}",
        file_name.to_string_lossy(),
        std::process::id()
    ));
    match std::fs::write(&tmp, contents).and_then(|()| std::fs::rename(&tmp, target)) {
        Ok(()) => Ok(()),
        Err(e) => {
            // Never leave a half-written temp behind; whatever the target held before
            // is still exactly what it held before this call.
            let _ = std::fs::remove_file(&tmp);
            Err(e.to_string())
        }
    }
}

#[tauri::command]
#[specta::specta]
fn save_text_file(path: String, contents: String) -> Result<String, String> {
    let target = Path::new(path.trim());
    write_text_atomically(target, &contents)?;
    Ok(target.display().to_string())
}

#[tauri::command]
#[specta::specta]
async fn detect_privacy_local(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    media: MediaRef,
    config: ShieldConfig,
) -> Result<Vec<RedactionTrack>, String> {
    let use_whitelist = read_studio_setting_bool(&state.store, "enableFaceWhitelist", true);
    let whitelist: Vec<Vec<f32>> = if use_whitelist {
        state
            .store
            .list_face_whitelist()
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|f| f.embedding)
            .collect()
    } else {
        Vec::new()
    };
    let media_id = media.id;
    let vision = state.vision_engine();
    let app_for_worker = app.clone();
    let result = tokio::task::spawn_blocking(move || {
        // Return unpadded raw tracks so Studio's live canvas, timeline, and export pipelines
        // apply the active ShieldConfig spatial/temporal padding dynamically (never twice).
        vision.detect_privacy_raw_with_progress(&media, &config, &whitelist, |pct, msg| {
            emit_progress(&app_for_worker, "privacy_scan", "detect", pct, msg);
        })
    })
    .await
    .map_err(|e| format!("privacy scan worker failed: {e}"))?
    .map_err(|e| e.to_string())?;

    if let Ok(mut cache) = state.cached_track_embeddings.lock() {
        cache.retain(|&(mid, _), _| mid != media_id);
        for (tid, emb) in result.track_embeddings {
            cache.insert((media_id, tid), emb);
        }
    }

    Ok(result.tracks)
}

#[tauri::command]
#[specta::specta]
fn list_models(state: State<'_, AppState>) -> Result<Vec<ModelInstallStatus>, String> {
    Ok(state.models.list_statuses())
}

/// Hash-checks every cached weights file against the digest its catalog entry pins, so a
/// truncated download or a bit-rotted cache shows up as `corrupted` instead of surfacing later
/// as an opaque ONNX/GGML load failure. Runs off the async executor: hashing a full catalog is
/// a whole-disk read.
#[tauri::command]
#[specta::specta]
async fn verify_model_integrity(
    state: State<'_, AppState>,
) -> Result<Vec<ModelIntegrityReport>, String> {
    let models = state.models.clone();
    tokio::task::spawn_blocking(move || models.verify_all())
        .await
        .map_err(|e| format!("model integrity sweep failed: {e}"))
}

/// Fetches `GET /v1/models/manifest` from the configured `/v1` backend and caches it at
/// `{models_dir}/manifest.json`, so the next model download merges the backend's promoted
/// releases onto the built-in catalog instead of always fetching the pinned defaults.
/// The response passes the same published artifact-safety validation the downloader applies
/// (`validate_model_manifest`), so a manifest no fetch path would accept never reaches the
/// cache — and a refused refresh leaves any previously cached manifest untouched.
async fn refresh_model_manifest_impl(
    models: ModelManager,
    endpoint: Option<ApiEndpointConfig>,
) -> Result<ModelManifest, String> {
    let Some(endpoint) = endpoint else {
        return Err(
            "no API base URL configured — set TINYCUT_API_BASE_URL to check for model updates"
                .into(),
        );
    };
    let backend = CloudBoostBackend::new(endpoint.base_url, endpoint.auth_token);
    let manifest = backend
        .fetch_model_manifest()
        .await
        .map_err(|e| e.to_string())?;
    models
        .save_cached_manifest(&manifest)
        .map_err(|e| e.to_string())?;
    Ok(manifest)
}

/// Pulls the latest OTA model catalog from the configured backend into the local cache that
/// [`download_model`] reads. Never blocks a download: with no cached manifest the built-in
/// pinned catalog stays authoritative.
#[tauri::command]
#[specta::specta]
async fn refresh_model_manifest(
    state: State<'_, AppState>,
) -> Result<ModelManifest, String> {
    let models = state.models.clone();
    let endpoint = ApiEndpointConfig::from_env(std::env::var("TINYCUT_API_TOKEN").ok());
    refresh_model_manifest_impl(models, endpoint).await
}

/// Probes the configured backend with the published `GET /v1/version` handshake and turns its
/// answer into a [`BackendConnectionReport`]: the protocol version it speaks, whether that is the
/// exact tag this client implements, and how long the probe took.
///
/// This is the user-visible face of the compatibility gate the contract publishes — a fresh
/// install, a self-hosted server, or a changed `TINYCUT_API_BASE_URL` gets one clear verdict
/// ("reachable and compatible" vs "reachable, but a different protocol") instead of every later
/// job or telemetry call failing with a confusing per-endpoint error. An incompatible answer is a
/// successful probe with `compatible: false`, never an error; only an unreachable or non-contract
/// endpoint fails.
async fn check_backend_connection_impl(
    endpoint: Option<ApiEndpointConfig>,
) -> Result<BackendConnectionReport, String> {
    let Some(endpoint) = endpoint else {
        return Err(
            "no API base URL configured — set TINYCUT_API_BASE_URL to check the backend connection"
                .into(),
        );
    };
    let backend = CloudBoostBackend::new(endpoint.base_url, endpoint.auth_token);
    let started = std::time::Instant::now();
    let info = backend.server_version().await.map_err(|e| e.to_string())?;
    let latency_ms = started.elapsed().as_millis() as u64;
    Ok(BackendConnectionReport::from_version_info(&info, latency_ms))
}

/// Answers *Settings → Privacy Firewall → Check connection*: is the configured `/v1` backend
/// reachable, and does it speak the protocol version this build implements?
#[tauri::command]
#[specta::specta]
async fn check_backend_connection(
) -> Result<BackendConnectionReport, String> {
    let endpoint = ApiEndpointConfig::from_env(std::env::var("TINYCUT_API_TOKEN").ok());
    check_backend_connection_impl(endpoint).await
}

#[tauri::command]
#[specta::specta]
async fn download_model(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    task: ModelType,
) -> Result<Vec<ModelInstallStatus>, String> {
    // A cached file may be truncated or bit-rotted; the download paths re-verify digests and
    // re-fetch on mismatch, so say so before that hash starts (it reads the whole file).
    emit_progress(
        &app,
        "model_download",
        "download",
        0,
        "Checking cached model digest\u{2026}",
    );
    if let Some(manifest) = state.models.load_cached_manifest() {
        let mut tasks = vec![task];
        if task == ModelType::TextFixer {
            tasks.push(ModelType::TextFixerTokenizer);
        }
        if task == ModelType::ScreenOcrDet {
            tasks.push(ModelType::ScreenOcrRec);
        }
        let total = tasks.len().max(1);
        for (idx, t) in tasks.into_iter().enumerate() {
            let base = (idx * 100) / total;
            let span = 100 / total;
            let _ = state
                .models
                .ensure_model_from_manifest_with_progress(t, &manifest, |done, expected| {
                    let frac = (done.min(expected) * (span as u64))
                        .checked_div(expected)
                        .unwrap_or(0) as usize;
                    let pct = (base + frac).min(100) as u8;
                    emit_progress(
                        &app,
                        "model_download",
                        "download",
                        pct,
                        format!("Downloading {t:?} ({pct}%)"),
                    );
                })
                .await
                .map_err(|e| e.to_string())?;
        }
        emit_progress(&app, "model_download", "done", 100, "Model ready");
        return Ok(state.models.list_statuses());
    }

    state
        .models
        .ensure_task_bundle_with_progress(task, |label, pct| {
            emit_progress(
                &app,
                "model_download",
                "download",
                pct,
                format!("Downloading {label} ({pct}%)"),
            );
        })
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
async fn download_all_default_models(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<ModelInstallStatus>, String> {
    state
        .models
        .ensure_all_defaults_with_progress(|label, pct| {
            emit_progress(
                &app,
                "model_download",
                "download",
                pct,
                format!("Downloading {label} ({pct}%)"),
            );
        })
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
fn delete_model(
    state: State<'_, AppState>,
    task: ModelType,
) -> Result<Vec<ModelInstallStatus>, String> {
    state.models.delete_model(task).map_err(|e| e.to_string())?;
    Ok(state.models.list_statuses())
}

#[tauri::command]
#[specta::specta]
fn whitelist_creator_face(
    state: State<'_, AppState>,
    id: String,
    label: String,
    embedding: Vec<f32>,
) -> Result<u32, String> {
    state
        .store
        .upsert_face_whitelist(&WhitelistedFace {
            id,
            label,
            embedding,
        })
        .map_err(|e| e.to_string())?;
    state
        .store
        .list_face_whitelist()
        .map(|v| v.len() as u32)
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
async fn whitelist_face_from_track(
    state: State<'_, AppState>,
    media: MediaRef,
    track: RedactionTrack,
    label: String,
) -> Result<Vec<WhitelistedFaceInfo>, String> {
    let media_id = media.id;
    let cached = state
        .cached_track_embeddings
        .lock()
        .ok()
        .and_then(|cache| cache.get(&(media_id, track.track_id)).cloned());

    let embedding = if let Some(emb) = cached
        && !emb.is_empty()
    {
        emb
    } else {
        let extractor = state.media.clone();
        let vision = state.vision_engine();
        let track_clone = track.clone();
        let media_clone = media.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<f32>, String> {
            let best_kf = track_clone
                .keyframes
                .iter()
                .max_by(|a, b| {
                    a.confidence
                        .partial_cmp(&b.confidence)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .ok_or_else(|| "face track has no keyframes".to_string())?;
            if !Path::new(&media_clone.path).is_file() {
                return Err(format!(
                    "source media file not found on disk: {}",
                    media_clone.path
                ));
            }
            let frame = extractor
                .extract_single_frame_rgba(&media_clone, best_kf.frame_index, 640)
                .map_err(|e| format!("failed to extract face frame: {e}"))?;
            vision
                .embed_face_box_in_frame(&frame, best_kf.bbox)
                .map_err(|e| format!("SFace embedding failed: {e}"))?
                .ok_or_else(|| {
                    "SFace Face Embedder model is not installed (download it in Media -> Models)"
                        .to_string()
                })
        })
        .await
        .map_err(|e| format!("face embedding worker failed: {e}"))??
    };

    let face_id = format!("creator-{}-{}", media_id, track.track_id);
    let clean_label = if label.trim().is_empty() {
        format!("Creator #{}", track.track_id)
    } else {
        label.trim().to_string()
    };

    state
        .store
        .upsert_face_whitelist(&WhitelistedFace {
            id: face_id,
            label: clean_label,
            embedding,
        })
        .map_err(|e| e.to_string())?;

    state
        .store
        .list_face_whitelist_info()
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
fn list_whitelisted_faces(
    state: State<'_, AppState>,
) -> Result<Vec<WhitelistedFaceInfo>, String> {
    state
        .store
        .list_face_whitelist_info()
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
fn delete_whitelisted_face(
    state: State<'_, AppState>,
    id: String,
) -> Result<Vec<WhitelistedFaceInfo>, String> {
    state
        .store
        .delete_face_whitelist(&id)
        .map_err(|e| e.to_string())?;
    state
        .store
        .list_face_whitelist_info()
        .map_err(|e| e.to_string())
}

fn build_telemetry_status(store: &SqliteStore) -> Result<TelemetryStatus, String> {
    let opt_in = store.get_telemetry_opt_in().map_err(|e| e.to_string())?;
    let pending_text_diffs = store
        .pending_telemetry_count()
        .map_err(|e| e.to_string())? as u32;
    let pending_label_corrections = store
        .pending_label_correction_count()
        .map_err(|e| e.to_string())? as u32;
    Ok(TelemetryStatus {
        opt_in,
        pending_text_diffs,
        pending_label_corrections,
        total_pending: pending_text_diffs.saturating_add(pending_label_corrections),
        last_flush_failures: Vec::new(),
    })
}

fn record_label_correction_impl(
    store: &SqliteStore,
    project: &Project,
    feedback: &LabelCorrectionFeedback,
    opt_in_telemetry: bool,
) -> Result<bool, String> {
    let persisted_opt_in = store.get_telemetry_opt_in().map_err(|e| e.to_string())?;
    if !opt_in_telemetry || !persisted_opt_in {
        return Ok(false);
    }
    project
        .allow_cloud_or_telemetry()
        .map_err(|e| e.to_string())?;
    let scrubbed = scrub_label_correction(feedback);
    store
        .enqueue_label_correction(&scrubbed)
        .map_err(|e| e.to_string())?;
    Ok(true)
}


#[tauri::command]
#[specta::specta]
fn get_telemetry_status(state: State<'_, AppState>) -> Result<TelemetryStatus, String> {
    build_telemetry_status(&state.store)
}

#[tauri::command]
#[specta::specta]
fn set_telemetry_opt_in(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<TelemetryStatus, String> {
    state
        .store
        .set_telemetry_opt_in(enabled)
        .map_err(|e| e.to_string())?;
    build_telemetry_status(&state.store)
}

#[tauri::command]
#[specta::specta]
fn record_label_correction(
    state: State<'_, AppState>,
    project: Project,
    feedback: LabelCorrectionFeedback,
    opt_in_telemetry: bool,
) -> Result<bool, String> {
    record_label_correction_impl(&state.store, &project, &feedback, opt_in_telemetry)
}

#[tauri::command]
#[specta::specta]
fn list_pending_label_corrections(
    state: State<'_, AppState>,
    limit: u32,
) -> Result<Vec<LabelCorrectionFeedback>, String> {
    let clamped = (limit as usize).clamp(1, 200);
    state
        .store
        .list_pending_label_corrections(clamped)
        .map(|rows| rows.into_iter().map(|(_, item)| item).collect())
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
fn record_edit_diff(
    state: State<'_, AppState>,
    project: Project,
    diff: EditDiff,
    opt_in_telemetry: bool,
) -> Result<bool, String> {
    let persisted_opt_in = state
        .store
        .get_telemetry_opt_in()
        .map_err(|e| e.to_string())?;
    if !opt_in_telemetry || !persisted_opt_in {
        return Ok(false);
    }
    // Enforce NDA lock server-side in Rust so NDA projects can never enqueue telemetry.
    project
        .allow_cloud_or_telemetry()
        .map_err(|e| e.to_string())?;
    let scrubbed = EditDiff {
        raw_asr: scrub_pii(&diff.raw_asr),
        llm_draft: diff.llm_draft.map(|d| scrub_pii(&d)),
        user_final: scrub_pii(&diff.user_final),
        edit_type: diff.edit_type,
        audio_clip_ref: None,
        // This command is the trust boundary for the stamp: the row arrives from the front end, so
        // an unstamped one (`0` — the `#[serde(default)]` of a caller that has not caught up with
        // the field) is stamped here, on the device, rather than left for the server to date at
        // ingest. A stamp already present is kept: the caller may be replaying a row it already
        // holds, and the edit time belongs to the edit.
        created_at_unix: if diff.created_at_unix == 0 {
            now_unix()
        } else {
            diff.created_at_unix
        },
    };
    state
        .store
        .enqueue_text_diff(&scrubbed, &project.locale, project.content_domain.as_deref())
        .map_err(|e| e.to_string())?;
    Ok(true)
}

#[tauri::command]
#[specta::specta]
fn pending_telemetry_count(state: State<'_, AppState>) -> Result<u32, String> {
    build_telemetry_status(&state.store).map(|s| s.total_pending)
}

#[tauri::command]
#[specta::specta]
fn clear_telemetry_queue(state: State<'_, AppState>) -> Result<u32, String> {
    let text_cleared = state
        .store
        .clear_telemetry_queue()
        .map_err(|e| e.to_string())? as u32;
    let label_cleared = state
        .store
        .clear_label_correction_queue()
        .map_err(|e| e.to_string())? as u32;
    Ok(text_cleared.saturating_add(label_cleared))
}

/// Extra context a hard-negative crop carries around the detector's own box, so a
/// reviewer sees what the shield actually redacted rather than a tight, ambiguous sliver.
const HARD_NEGATIVE_CROP_MARGIN: f32 = 0.1;

/// Chooses the crop for a user-confirmed false positive: the track's most confident
/// keyframe, padded by [`HARD_NEGATIVE_CROP_MARGIN`] on every side and clamped into the
/// frame. `None` only when the track carries no keyframes at all.
fn hard_negative_crop_plan(track: &RedactionTrack) -> Option<(u64, NormalizedBox)> {
    let best = track
        .keyframes
        .iter()
        .max_by(|a, b| a.confidence.total_cmp(&b.confidence))?;
    Some((best.frame_index, best.bbox.expand(HARD_NEGATIVE_CROP_MARGIN)))
}

/// The model version reported with a hard negative, matching the detector that produced
/// the track (`rqrr` is built into the client, so it reports a stable built-in tag).
fn hard_negative_model_version(kind: RedactionKind) -> String {
    let task = match kind {
        RedactionKind::LicensePlate => ModelType::PlateDetector,
        RedactionKind::Face => ModelType::FaceDetector,
        RedactionKind::ScreenPii => ModelType::ScreenOcrDet,
        RedactionKind::QrCode => return "rqrr-builtin".into(),
    };
    default_model_spec(task)
        .map(|spec| spec.id)
        .unwrap_or_else(|| "unknown".into())
}

/// The wire label for a track kind — the same snake_case vocabulary the rest of the
/// telemetry contract uses.
fn hard_negative_rejected_label(kind: RedactionKind) -> &'static str {
    match kind {
        RedactionKind::LicensePlate => "license_plate",
        RedactionKind::Face => "face",
        RedactionKind::ScreenPii => "screen_pii",
        RedactionKind::QrCode => "qr_code",
    }
}

/// Extracts, pads, caps and PNG-encodes the false-positive crop for a track, off the
/// async runtime. Pure media work: no network, no store, so it is unit-testable with a
/// generated clip.
fn build_hard_negative_png(
    extractor: &FfmpegMediaExtractor,
    media: &MediaRef,
    track: &RedactionTrack,
) -> Result<(Vec<u8>, u32, u32), String> {
    let (frame_index, crop_box) =
        hard_negative_crop_plan(track).ok_or_else(|| {
            format!("Track #{} carries no keyframes to crop", track.track_id)
        })?;
    let frame = extractor
        .extract_single_frame_rgba(media, frame_index, 0)
        .map_err(|e| e.to_string())?;
    let (cw, ch, crop) = crop_rgba(&frame.rgba, frame.width, frame.height, crop_box);
    if cw == 0 || ch == 0 || crop.is_empty() {
        return Err(format!(
            "frame #{frame_index} of the project media could not be cropped"
        ));
    }
    // The published contract refuses crops above `MAX_HARD_NEGATIVE_CROP_PX`, so the
    // ceiling is applied locally (aspect-preserving) before the bytes ever leave.
    let (dw, dh) = cap_hard_negative_dims(cw, ch);
    let (final_w, final_h, pixels) = if (dw, dh) == (cw, ch) {
        (cw, ch, crop)
    } else {
        (dw, dh, resize_rgba_bilinear(&crop, cw, ch, dw, dh))
    };
    encode_png_rgba(&pixels, final_w, final_h)
        .ok_or_else(|| "the cropped frame could not be PNG-encoded".to_string())
        .map(|png| (png, final_w, final_h))
}

/// User-confirmed visual false positive ("hard negative") report: crops the padded box of
/// the flagged track's most confident keyframe out of the original media, caps it to the
/// contract's edge bound, PNG-encodes it, and uploads it through the presigned slot.
/// Every gate is local and checked before any byte leaves the machine: the persisted
/// telemetry opt-in, a configured API endpoint, and the project's NDA privacy lock.
#[tauri::command]
#[specta::specta]
async fn report_shield_false_positive(
    state: State<'_, AppState>,
    project: Project,
    track: RedactionTrack,
    media: MediaRef,
) -> Result<String, String> {
    let endpoint = ApiEndpointConfig::from_env(std::env::var("TINYCUT_API_TOKEN").ok());
    let extractor = state.media.clone();
    report_shield_false_positive_impl(
        &state.store,
        &extractor,
        endpoint,
        &project,
        &track,
        &media,
    )
    .await
}

async fn report_shield_false_positive_impl(
    store: &SqliteStore,
    extractor: &FfmpegMediaExtractor,
    endpoint: Option<ApiEndpointConfig>,
    project: &Project,
    track: &RedactionTrack,
    media: &MediaRef,
) -> Result<String, String> {
    if !store.get_telemetry_opt_in().map_err(|e| e.to_string())? {
        return Err(
            "model-improvement telemetry is off — enable opt-in in Settings before reporting a false positive".into(),
        );
    }
    // Enforce the NDA lock here as well as inside the client, so an NDA project can never
    // ship even a crop of its own frames — and does so before any other setup work.
    project.allow_cloud_or_telemetry().map_err(|e| e.to_string())?;
    let Some(endpoint) = endpoint else {
        return Err(
            "no API base URL configured — set TINYCUT_API_BASE_URL to report false positives".into(),
        );
    };
    let (png, crop_width, crop_height) = tokio::task::spawn_blocking({
        let extractor = extractor.clone();
        let media = media.clone();
        let track = track.clone();
        move || build_hard_negative_png(&extractor, &media, &track)
    })
    .await
    .map_err(|e| format!("false-positive crop worker failed: {e}"))??;
    let req = VisionHardNegativeRequest {
        anonymous_client_id: anonymous_client_id(store)?,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        model_version: hard_negative_model_version(track.kind),
        rejected_label: hard_negative_rejected_label(track.kind).to_string(),
        crop_width,
        crop_height,
    };
    let response = TelemetryClient::new(endpoint)
        .upload_vision_hard_negative(true, project, &req, &png, "image/png")
        .await
        .map_err(|e| e.to_string())?;
    Ok(response.upload_id.to_string())
}

#[tauri::command]
#[specta::specta]
fn scrub_text_preview(text: String) -> String {
    scrub_pii(&text)
}

#[tauri::command]
#[specta::specta]
fn get_studio_settings(state: State<'_, AppState>) -> Result<Option<String>, String> {
    state
        .store
        .get_preference(STUDIO_SETTINGS_PREF_KEY)
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
fn save_studio_settings(state: State<'_, AppState>, settings_json: String) -> Result<(), String> {
    serde_json::from_str::<serde_json::Value>(&settings_json)
        .map_err(|e| format!("invalid studio settings JSON: {e}"))?;
    state
        .store
        .set_preference(STUDIO_SETTINGS_PREF_KEY, &settings_json)
        .map_err(|e| e.to_string())
}

pub fn specta_builder() -> tauri_specta::Builder<tauri::Wry> {
    tauri_specta::Builder::<tauri::Wry>::new()
        .disable_serde_phases()
        .dangerously_cast_bigints_to_number()
        .semantic_types(
            specta_typescript::semantic::Configuration::empty().enable_lossless_floats(),
        )
        .commands(tauri_specta::collect_commands![
            pick_media_file,
            pick_save_path,
            get_bundled_demo_path,
            probe_media,
            open_project_from_path,
            list_recent_projects,
            save_project,
            delete_project,
            duplicate_project,
            save_workspace_state,
            load_workspace_state,
            prepare_preview_proxy,
            extract_waveform,
            preview_cache_usage,
            clear_preview_cache,
            transcribe_local,
            fix_subtitles_local,
            glossary_apply_report_cmd,
            detect_silences_local,
            detect_repeated_takes_local,
            upsert_glossary_term,
            delete_glossary_term,
            list_glossary,
            export_subtitles,
            export_redaction_xml,
            export_pii_censor_report_cmd,
            export_redacted_video,
            export_alpha_mask_video,
            export_smart_cut_video,
            export_smart_cut_audio,
            save_text_file,
            detect_privacy_local,
            list_models,
            verify_model_integrity,
            refresh_model_manifest,
            check_backend_connection,
            download_model,
            download_all_default_models,
            delete_model,
            whitelist_creator_face,
            whitelist_face_from_track,
            list_whitelisted_faces,
            delete_whitelisted_face,
            get_telemetry_status,
            set_telemetry_opt_in,
            record_label_correction,
            list_pending_label_corrections,
            record_edit_diff,
            flush_telemetry_queue,
            erase_my_telemetry,
            pending_telemetry_count,
            clear_telemetry_queue,
            report_shield_false_positive,
            scrub_text_preview,
            get_studio_settings,
            save_studio_settings,
        ])
}

pub fn export_typescript_bindings(path: &Path) -> Result<(), String> {
    specta_builder()
        .export(specta_typescript::Typescript::default(), path)
        .map_err(|e| format!("failed to export TypeScript bindings: {e}"))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = specta_builder();

    #[cfg(debug_assertions)]
    {
        let bindings_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ui-web/src/bindings.ts");
        if bindings_path.parent().is_some_and(|p| p.exists()) {
            let _ = export_typescript_bindings(&bindings_path);
        }
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let data_dir = app.path().app_data_dir().ok();
            let state = AppState::new(data_dir);
            let _ = std::fs::create_dir_all(&state.proxy_cache_dir);
            let _ = app
                .asset_protocol_scope()
                .allow_directory(&state.proxy_cache_dir, true);
            app.manage(state);
            Ok(())
        })
        .invoke_handler(builder.invoke_handler())
        .run(tauri::generate_context!())
        .expect("error while running TinyCut");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpha_mask_and_subtitle_rates_follow_the_burnin_resolver() {
        // The alpha matte and the cut-EDL timecodes must resolve the burn-in stream's rate —
        // ref fps, then the container probe, then the shared fallback — or the overlay drifts
        // against the video it mattes. The old local `safe_export_fps` answered a bare 30 fps
        // for every unprobed ref while the burn-in stream probed the container: a 10 fps
        // source exported through an `fps: 0` ref matte-drifted 3×.
        let tmp_mp4 =
            std::env::temp_dir().join(format!("tinycut_mask_fps_{}.mp4", Uuid::new_v4()));
        let src = "testsrc=duration=1:size=160x120:rate=10";
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-y", "-v", "error", "-f", "lavfi", "-i", src, "-c:v", "libx264",
                "-pix_fmt", "yuv420p", tmp_mp4.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg must be installed to generate the test video");
        assert!(status.success(), "ffmpeg failed to generate the test video");

        let extractor = FfmpegMediaExtractor::default();
        let mut media = extractor
            .probe_media(&tmp_mp4)
            .expect("probe should succeed");

        // A usable ref fps is preserved verbatim — including a sub-1 fps time-lapse.
        media.fps = 23.976;
        assert_eq!(extractor.resolve_export_fps(&media), 23.976);

        // An unprobed ref resolves the container's real rate (10 fps here), not 30.
        media.fps = 0.0;
        assert_eq!(extractor.resolve_export_fps(&media), 10.0);

        // Only an unrunnable probe falls back to the shared 30 fps the other paths use.
        media.path = "/tmp/tinycut-definitely-missing.mp4".into();
        assert_eq!(
            extractor.resolve_export_fps(&media),
            tinycut_media_engine::UNPROBED_FPS_FALLBACK
        );

        let _ = std::fs::remove_file(&tmp_mp4);
    }

    #[test]
    fn generates_valid_typescript_bindings() {
        let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui-web/src/bindings.ts");
        export_typescript_bindings(&out).expect("tauri-specta TypeScript export must succeed");
        let content = std::fs::read_to_string(&out).expect("bindings file must be readable");
        assert!(content.contains("preparePreviewProxy") || content.contains("prepare_preview_proxy"));
        assert!(content.contains("exportRedactedVideo") || content.contains("export_redacted_video"));
        assert!(content.contains("detectSilencesLocal") || content.contains("detect_silences_local"));
        assert!(content.contains("exportSmartCutVideo") || content.contains("export_smart_cut_video"));
        assert!(content.contains("exportSmartCutAudio") || content.contains("export_smart_cut_audio"));
        assert!(content.contains("saveWorkspaceState") || content.contains("save_workspace_state"));
        assert!(content.contains("whitelistFaceFromTrack") || content.contains("whitelist_face_from_track"));
        assert!(content.contains("pickMediaFile") || content.contains("pick_media_file"));
        assert!(content.contains("recordLabelCorrection") || content.contains("record_label_correction"));
        assert!(content.contains("setTelemetryOptIn") || content.contains("set_telemetry_opt_in"));
        assert!(content.contains("eraseMyTelemetry") || content.contains("erase_my_telemetry"));
        assert!(content.contains("reportShieldFalsePositive") || content.contains("report_shield_false_positive"));
        assert!(content.contains("getStudioSettings") || content.contains("get_studio_settings"));
        assert!(content.contains("saveStudioSettings") || content.contains("save_studio_settings"));
        assert!(content.contains("previewCacheUsage") || content.contains("preview_cache_usage"));
        assert!(content.contains("clearPreviewCache") || content.contains("clear_preview_cache"));
        assert!(content.contains("exportPiiCensorReportCmd") || content.contains("export_pii_censor_report_cmd"));
    }

    #[test]
    fn redaction_xml_command_remaps_keyframes_onto_cut_timeline() {
        use tinycut_core_domain::{BlurStyle, CutReason, NormalizedBox, RedactionKeyframe, RedactionKind};

        let make_inputs = || {
            let media = MediaRef {
                id: Uuid::new_v4(),
                path: "/tmp/vlog.mp4".into(),
                duration_ms: 10_000,
                width: 1920,
                height: 1080,
                fps: 30.0,
            };
            let config = ShieldConfig {
                blur_style: BlurStyle::Gaussian,
                spatial_padding_ratio: 0.0,
                temporal_padding_frames: 0,
                ..ShieldConfig::default()
            };
            let tracks = vec![RedactionTrack {
                track_id: 1,
                kind: RedactionKind::Face,
                enabled: true,
                whitelisted: false,
                // Frame 33 (1100 ms) sits before the cut; frame 60 (2000 ms) sits inside it.
                keyframes: vec![
                    RedactionKeyframe {
                        frame_index: 33,
                        bbox: NormalizedBox {
                            x: 0.2,
                            y: 0.3,
                            w: 0.2,
                            h: 0.1,
                        },
                        confidence: 0.8,
                    },
                    RedactionKeyframe {
                        frame_index: 60,
                        bbox: NormalizedBox {
                            x: 0.2,
                            y: 0.3,
                            w: 0.2,
                            h: 0.1,
                        },
                        confidence: 0.9,
                    },
                ],
            }];
            (media, config, tracks)
        };
        let cut = CutSpan {
            start_ms: 1500,
            end_ms: 2500,
            reason: CutReason::Manual,
            enabled: true,
        };

        // Without cuts the keyframes stay on the raw pre-cut timeline (2000 ms @30fps).
        let (media, config, tracks) = make_inputs();
        let plain = export_redaction_xml(tracks, media, config, "fcpxml".into(), None).unwrap();
        assert!(plain.contains("<keyframe time=\"2000/1000s\""));

        // The cut removes 1500..2500 ms: frame 60 (2000 ms) projects to the nearer boundary
        // 2500 ms -> post-cut 1500 ms (frame 45), while frame 33 is untouched.
        let (media, config, tracks) = make_inputs();
        let cut_xml =
            export_redaction_xml(tracks, media, config, "premiere_xml".into(), Some(vec![cut]))
                .unwrap();
        assert!(cut_xml.contains("<keyframe><when>33</when>"));
        assert!(cut_xml.contains("<keyframe><when>45</when>"));
        assert!(!cut_xml.contains("<keyframe><when>60</when>"));
    }

    #[test]
    fn label_correction_respects_opt_out_nda_and_scrubs_pii() {
        use tinycut_core_domain::{CorrectionKind, FeatureArea};

        let store = SqliteStore::open_in_memory().unwrap();
        let make_project = |nda: bool| Project {
            id: Uuid::new_v4(),
            title: "Test".into(),
            media: MediaRef {
                id: Uuid::new_v4(),
                path: "/tmp/test.mp4".into(),
                duration_ms: 10_000,
                width: 1920,
                height: 1080,
                fps: 30.0,
            },
            is_nda_private: nda,
            inference_mode: InferenceMode::Local,
            locale: "en-US".into(),
            content_domain: Some("vlog".into()),
        };
        let fb = LabelCorrectionFeedback {
            id: Uuid::new_v4(),
            feature: FeatureArea::SpokenPii,
            correction: CorrectionKind::MissingLabel,
            machine_label: None,
            user_label: Some("Phone #".into()),
            machine_text: Some("My number is 0901 234 567".into()),
            user_text: None,
            machine_bbox: None,
            user_bbox: None,
            machine_start_ms: Some(1_000),
            machine_end_ms: Some(2_500),
            user_start_ms: Some(1_000),
            user_end_ms: Some(2_500),
            model_version: Some("regex-v1".into()),
            machine_confidence: None,
            locale: "en-US".into(),
            content_domain: Some("vlog".into()),
            created_at_unix: 1_700_000_000,
        };

        let open_proj = make_project(false);
        let nda_proj = make_project(true);

        // Default is opted out: even if caller passes true, persisted opt_in=false blocks collection.
        assert!(!record_label_correction_impl(&store, &open_proj, &fb, true).unwrap());
        assert_eq!(build_telemetry_status(&store).unwrap().total_pending, 0);

        // Opt in: NDA project still blocked.
        store.set_telemetry_opt_in(true).unwrap();
        assert!(record_label_correction_impl(&store, &nda_proj, &fb, true).is_err());
        assert_eq!(build_telemetry_status(&store).unwrap().total_pending, 0);

        // Opt in + non-NDA: recorded and PII-scrubbed.
        assert!(record_label_correction_impl(&store, &open_proj, &fb, true).unwrap());
        let status = build_telemetry_status(&store).unwrap();
        assert!(status.opt_in);
        assert_eq!(status.pending_label_corrections, 1);
        assert_eq!(status.total_pending, 1);
        let queued = store.list_pending_label_corrections(10).unwrap();
        assert_eq!(
            queued[0].1.machine_text.as_deref(),
            Some("My number is [REDACTED_NUMBER]")
        );

        // Opt out again: stops collecting immediately.
        store.set_telemetry_opt_in(false).unwrap();
        assert!(!record_label_correction_impl(&store, &open_proj, &fb, true).unwrap());
        assert_eq!(build_telemetry_status(&store).unwrap().total_pending, 1);
    }

    #[test]
    fn finds_bundled_demo_video_in_repo() {
        let demo = find_demo_path(None);
        assert!(
            demo.as_deref().is_some_and(|p| p.ends_with("tinycut_demo.mp4")),
            "expected demo/tinycut_demo.mp4 to be discoverable, got {demo:?}"
        );
    }

    fn make_ota_manifest() -> ModelManifest {
        use tinycut_core_domain::{DeviceTier, ModelArtifact};
        ModelManifest {
            generated_at_unix: 1_700_000_000,
            models: vec![ModelArtifact {
                model_type: ModelType::FaceDetector,
                tier: DeviceTier::Desktop,
                version: "ota-1".into(),
                download_url: "https://models.tinycut.test/face.onnx".into(),
                sha256: "ab".repeat(32),
                size_bytes: 4_096,
            }],
        }
    }

    /// Minimal loopback `/v1` server: answers the first request with `body` as JSON and
    /// returns the request line + headers so tests can assert on the path asked for.
    async fn spawn_manifest_server(
        body: String,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let Ok((mut sock, _)) = listener.accept().await else {
                return String::new();
            };
            let mut buf = Vec::new();
            let mut byte = [0u8; 1];
            while !buf.ends_with(b"\r\n\r\n") {
                match sock.read(&mut byte).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => buf.push(byte[0]),
                }
            }
            let head = String::from_utf8_lossy(&buf).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(response.as_bytes()).await;
            let _ = sock.shutdown().await;
            head
        });
        (addr, handle)
    }

    fn temp_models_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tinycut-manifest-{tag}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn refresh_model_manifest_requires_a_configured_endpoint() {
        let dir = temp_models_dir("no-endpoint");
        let models = ModelManager::with_dir(dir.clone());
        let err = refresh_model_manifest_impl(models, None).await.unwrap_err();
        assert!(err.contains("TINYCUT_API_BASE_URL"), "unexpected error: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn refresh_model_manifest_caches_the_served_catalog() {
        let dir = temp_models_dir("cache");
        let models = ModelManager::with_dir(dir.clone());
        let manifest = make_ota_manifest();
        let body = serde_json::to_string(&manifest).unwrap();
        let (addr, server) = spawn_manifest_server(body).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);

        let fetched = refresh_model_manifest_impl(models.clone(), Some(endpoint))
            .await
            .unwrap();
        assert_eq!(fetched, manifest);
        let head = server.await.unwrap();
        assert!(
            head.starts_with("GET /v1/models/manifest"),
            "unexpected request: {head}"
        );

        // The cached copy is exactly what `download_model` reads back on the next run.
        let cached = models
            .load_cached_manifest()
            .expect("the served manifest must be cached");
        assert_eq!(cached, manifest);
        assert!(dir.join("manifest.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn refresh_model_manifest_refuses_an_unsafe_catalog_and_keeps_the_previous_cache() {
        let dir = temp_models_dir("unsafe");
        let models = ModelManager::with_dir(dir.clone());
        let previous = make_ota_manifest();
        models.save_cached_manifest(&previous).unwrap();

        // A promoted release pointing at plain HTTP on a public host fails the published
        // artifact-safety rule, so the refresh must refuse it before touching the cache.
        let mut unsafe_manifest = make_ota_manifest();
        unsafe_manifest.models[0].download_url = "http://models.example.com/face.onnx".into();
        let body = serde_json::to_string(&unsafe_manifest).unwrap();
        let (addr, server) = spawn_manifest_server(body).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);

        let err = refresh_model_manifest_impl(models.clone(), Some(endpoint))
            .await
            .unwrap_err();
        assert!(err.contains("manifest"), "unexpected error: {err}");
        server.await.unwrap();

        // A refused refresh never overwrites a good cached manifest.
        assert_eq!(models.load_cached_manifest().unwrap(), previous);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn check_backend_connection_requires_a_configured_endpoint() {
        let err = check_backend_connection_impl(None).await.unwrap_err();
        assert!(err.contains("TINYCUT_API_BASE_URL"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn check_backend_connection_reports_a_compatible_v1_backend() {
        let body = r#"{"protocol_version":"v1"}"#.to_string();
        let (addr, server) = spawn_manifest_server(body).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);

        let report = check_backend_connection_impl(Some(endpoint)).await.unwrap();
        assert!(report.compatible);
        assert_eq!(report.protocol_version, "v1");
        assert_eq!(
            report.expected_protocol_version,
            tinycut_core_domain::PROTOCOL_VERSION
        );
        let head = server.await.unwrap();
        assert!(
            head.starts_with("GET /v1/version"),
            "unexpected request: {head}"
        );
    }

    #[tokio::test]
    async fn check_backend_connection_flags_a_foreign_protocol_as_incompatible_not_an_error() {
        // The contract's whole point: a `v2` backend is reachable, so the probe succeeds and
        // carries the verdict — it must not surface as a failed check the user cannot act on.
        let body = r#"{"protocol_version":"v2"}"#.to_string();
        let (addr, server) = spawn_manifest_server(body).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);

        let report = check_backend_connection_impl(Some(endpoint)).await.unwrap();
        assert!(!report.compatible);
        assert_eq!(report.protocol_version, "v2");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn check_backend_connection_surfaces_an_unreachable_backend_as_an_error() {
        // Bind then drop the listener so the probe meets a closed port: the check must fail
        // with the client's actionable error instead of reporting a bogus verdict.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);

        let err = check_backend_connection_impl(Some(endpoint)).await.unwrap_err();
        assert!(err.contains("version probe"), "unexpected error: {err}");
    }

    fn make_label_feedback(locale: &str, content_domain: Option<&str>) -> LabelCorrectionFeedback {
        use tinycut_core_domain::{CorrectionKind, FeatureArea};
        LabelCorrectionFeedback {
            id: Uuid::new_v4(),
            feature: FeatureArea::SpokenPii,
            correction: CorrectionKind::MissingLabel,
            machine_label: None,
            user_label: Some("phone_number".into()),
            machine_text: Some("call 800 555 0123".into()),
            user_text: None,
            machine_bbox: None,
            user_bbox: None,
            machine_start_ms: Some(1_000),
            machine_end_ms: Some(2_000),
            user_start_ms: None,
            user_end_ms: None,
            model_version: None,
            machine_confidence: None,
            locale: locale.into(),
            content_domain: content_domain.map(|d| d.into()),
            // Stamped now, the way a real queue is: a compatible backend refuses a correction
            // stamped more than CLOCK_SKEW_TOLERANCE_SECS from its own clock, so a fixture frozen
            // at some past epoch describes rows no server would ever take — and the flush
            // correctly quarantines them instead of shipping them.
            created_at_unix: now_unix(),
        }
    }

    fn make_text_diff(raw: &str, final_text: &str) -> EditDiff {
        use tinycut_core_domain::EditType;
        EditDiff {
            raw_asr: raw.into(),
            llm_draft: None,
            user_final: final_text.into(),
            edit_type: EditType::WordFix,
            audio_clip_ref: None,
            // Stamped now, for the same reason the label-correction fixture is: a text diff is
            // judged against the same published skew window, so a fixture frozen at some past epoch
            // would describe rows no server would ever take.
            created_at_unix: now_unix(),
        }
    }

    /// Minimal loopback `/v1` telemetry server: records each request's full head (request line
    /// plus headers) and body, and replies with `statuses[i]` for the i-th request (the last
    /// entry repeats once the list runs out). Returns the bound address and a handle to the
    /// recorded requests.
    async fn spawn_telemetry_server(
        statuses: &'static [&'static str],
        max_requests: usize,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<Vec<(String, String)>>) {
        spawn_telemetry_replies(
            statuses.iter().map(|s| (*s, "")).collect(),
            max_requests,
        )
        .await
    }

    /// Like [`spawn_telemetry_server`], but each reply is a `(status line, body)` pair so a test
    /// can answer with a payload — e.g. a `TelemetryIngestReceipt` body such as
    /// `("202 Accepted", "{\"accepted\": 1}")`. An empty body reproduces a bare success.
    async fn spawn_telemetry_replies(
        replies: Vec<(&'static str, &'static str)>,
        max_requests: usize,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<Vec<(String, String)>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let mut recorded = Vec::new();
            for _ in 0..max_requests {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = Vec::new();
                let mut byte = [0u8; 1];
                while !buf.ends_with(b"\r\n\r\n") {
                    match sock.read(&mut byte).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => buf.push(byte[0]),
                    }
                }
                let head = String::from_utf8_lossy(&buf).to_string();
                let content_length = head
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                    .and_then(|l| l.split(':').nth(1))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let mut body = vec![0u8; content_length];
                let _ = sock.read_exact(&mut body).await;
                // Record the whole head (request line + headers, \n-joined) so tests can
                // assert on headers too, e.g. the anonymous client id carried by a
                // Right-to-Erasure request.
                let head_joined = head.replace("\r\n", "\n");
                recorded.push((head_joined, String::from_utf8_lossy(&body).to_string()));
                let (status_line, reply_body) =
                    replies[recorded.len().saturating_sub(1).min(replies.len() - 1)];
                let response = if reply_body.is_empty() {
                    format!(
                        "HTTP/1.1 {status_line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                } else {
                    format!(
                        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply_body}",
                        reply_body.len()
                    )
                };
                let _ = sock.write_all(response.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
            recorded
        });
        (addr, handle)
    }

    #[tokio::test]
    async fn flush_telemetry_queue_requires_opt_in_and_configured_endpoint() {
        let store = SqliteStore::open_in_memory().unwrap();
        store
            .enqueue_text_diff(&make_text_diff("raw", "final"), "en-US", None)
            .unwrap();

        // Opted out: flush refuses and keeps the row.
        let err = flush_telemetry_queue_impl(&store, None).await.unwrap_err();
        assert!(err.contains("opt-in"), "unexpected error: {err}");
        assert_eq!(store.pending_telemetry_count().unwrap(), 1);

        // Opted in but no endpoint configured: flush refuses and keeps the row.
        store.set_telemetry_opt_in(true).unwrap();
        let err = flush_telemetry_queue_impl(&store, None).await.unwrap_err();
        assert!(
            err.contains("TINYCUT_API_BASE_URL"),
            "unexpected error: {err}"
        );
        assert_eq!(store.pending_telemetry_count().unwrap(), 1);
    }

    #[test]
    fn sendable_row_id_chunks_maps_each_wire_chunk_to_its_queued_rows() {
        let rows: Vec<(i64, ())> = (1..=6).map(|id| (id, ())).collect();

        // Nothing quarantined: one chunk carries every id, in queue order.
        assert_eq!(
            sendable_row_id_chunks(&[], &rows, &[6]),
            vec![vec![1, 2, 3, 4, 5, 6]]
        );

        // Quarantined rows never surface in any chunk: the held-back queue ids 2 and 4 stay
        // queued while the sendable rows drain in order across two wire-sized chunks.
        let held_back = [1usize, 3];
        assert_eq!(
            sendable_row_id_chunks(&held_back, &rows, &[2, 2]),
            vec![vec![1, 3], vec![5, 6]]
        );

        // Defense in depth: chunk lengths that undershoot the sendable total never panic, and a
        // zero-length chunk maps to an empty id list the caller skips.
        assert_eq!(
            sendable_row_id_chunks(&[], &rows, &[2, 10]),
            vec![vec![1, 2], vec![3, 4, 5, 6]]
        );
        assert_eq!(sendable_row_id_chunks(&[], &rows, &[0]), vec![Vec::<i64>::new()]);
    }

    #[tokio::test]
    async fn flush_telemetry_queue_uploads_grouped_batches_and_drains_queues() {
        let store = SqliteStore::open_in_memory().unwrap();
        store.set_telemetry_opt_in(true).unwrap();
        store
            .enqueue_text_diff(&make_text_diff("raw a", "final a"), "en-US", Some("vlog"))
            .unwrap();
        store
            .enqueue_text_diff(&make_text_diff("raw b", "final b"), "en-GB", None)
            .unwrap();
        store
            .enqueue_label_correction(&make_label_feedback("en-US", Some("vlog")))
            .unwrap();

        // Two text-diff batches (one per locale/domain group) + one label-correction batch.
        let (addr, server) = spawn_telemetry_server(&["200 OK"], 3).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);
        let status = flush_telemetry_queue_impl(&store, Some(endpoint)).await.unwrap();
        assert!(status.last_flush_failures.is_empty());

        assert_eq!(status.total_pending, 0);
        assert_eq!(store.pending_telemetry_count().unwrap(), 0);
        assert_eq!(store.pending_label_correction_count().unwrap(), 0);
        // The anonymous client id is generated once and stays stable.
        let client_id = anonymous_client_id(&store).unwrap();
        assert!(!client_id.is_empty());

        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 3);
        let text_posts: Vec<&(String, String)> = requests
            .iter()
            .filter(|(head, _)| head.contains("/v1/telemetry/text-diffs"))
            .collect();
        let label_posts: Vec<&(String, String)> = requests
            .iter()
            .filter(|(head, _)| head.contains("/v1/telemetry/label-corrections"))
            .collect();
        assert_eq!(text_posts.len(), 2);
        assert_eq!(label_posts.len(), 1);
        for (_, body) in &text_posts {
            assert!(body.contains(&client_id));
            assert!(body.contains("anonymous_client_id"));
        }
        let locales: Vec<bool> = text_posts
            .iter()
            .map(|(_, body)| body.contains("\"en-US\"") || body.contains("\"en-GB\""))
            .collect();
        assert!(locales.iter().all(|ok| *ok));
        assert!(label_posts[0].1.contains("phone_number"));
    }

    #[tokio::test]
    async fn flush_telemetry_queue_keeps_rows_when_server_rejects() {
        let store = SqliteStore::open_in_memory().unwrap();
        store.set_telemetry_opt_in(true).unwrap();
        store
            .enqueue_text_diff(&make_text_diff("raw", "final"), "en-US", None)
            .unwrap();
        store
            .enqueue_label_correction(&make_label_feedback("en-US", None))
            .unwrap();

        let (addr, server) = spawn_telemetry_server(&["500 Internal Server Error"], 1).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);
        let status = flush_telemetry_queue_impl(&store, Some(endpoint)).await.unwrap();

        // Failed uploads must not lose queued rows; they retry on the next flush.
        assert_eq!(store.pending_telemetry_count().unwrap(), 1);
        assert_eq!(store.pending_label_correction_count().unwrap(), 1);
        assert_eq!(status.total_pending, 2);
        // Both groups report why they were kept: the rejected batch quotes the
        // server's status, and the label batch that could not even reach the
        // server (its listener stopped after one reply) is reported too.
        assert_eq!(status.last_flush_failures.len(), 2);
        assert!(
            status.last_flush_failures[0].starts_with("text diffs [en-US / any domain]"),
            "unexpected failure: {}",
            status.last_flush_failures[0]
        );
        assert!(
            status.last_flush_failures[0].contains("HTTP 500"),
            "unexpected failure: {}",
            status.last_flush_failures[0]
        );
        assert!(
            status.last_flush_failures[1].starts_with("label corrections [en-US / any domain]"),
            "unexpected failure: {}",
            status.last_flush_failures[1]
        );
        server.abort();
    }

    #[tokio::test]
    async fn flush_telemetry_queue_isolates_a_rejected_group_from_healthy_ones() {
        let store = SqliteStore::open_in_memory().unwrap();
        store.set_telemetry_opt_in(true).unwrap();
        // en-US is enqueued first, so it leads the group order and gets the
        // server's one refusal; every later request succeeds.
        store
            .enqueue_text_diff(&make_text_diff("raw us", "final us"), "en-US", Some("vlog"))
            .unwrap();
        store
            .enqueue_text_diff(&make_text_diff("raw gb", "final gb"), "en-GB", Some("vlog"))
            .unwrap();
        store
            .enqueue_label_correction(&make_label_feedback("en-GB", Some("vlog")))
            .unwrap();

        let (addr, server) =
            spawn_telemetry_server(&["500 Internal Server Error", "200 OK"], 3).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);
        let status = flush_telemetry_queue_impl(&store, Some(endpoint)).await.unwrap();

        // The poisoned group stays queued and named; the healthy ones drained
        // in the same flush instead of waiting behind the refusal.
        assert_eq!(store.pending_telemetry_count().unwrap(), 1);
        assert_eq!(store.pending_label_correction_count().unwrap(), 0);
        assert_eq!(status.pending_text_diffs, 1);
        assert_eq!(status.last_flush_failures.len(), 1);
        assert!(
            status.last_flush_failures[0].starts_with("text diffs [en-US / vlog]"),
            "unexpected failure: {}",
            status.last_flush_failures[0]
        );

        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 3, "every group is attempted, not just the first");
        let gb_post = requests
            .iter()
            .find(|(_, body)| body.contains("raw gb"))
            .expect("healthy en-GB group must still be uploaded");
        assert!(gb_post.1.contains(&anonymous_client_id(&store).unwrap()));
    }

    #[test]
    fn confirmed_row_ids_follows_the_receipt_drain_rule() {
        let ids = [10i64, 20, 30, 40];

        // No receipt: a bare success deletes the whole chunk.
        assert_eq!(confirmed_row_ids(&ids, 4, None), vec![10, 20, 30, 40]);

        // A partial receipt deletes exactly what the server confirmed, in send order.
        let partial = TelemetryIngestReceipt::new(2);
        assert_eq!(confirmed_row_ids(&ids, 4, Some(&partial)), vec![10, 20]);

        // A zero receipt keeps every row queued.
        let zero = TelemetryIngestReceipt::new(0);
        assert!(confirmed_row_ids(&ids, 4, Some(&zero)).is_empty());

        // A poisoned or oversized count clamps to what was sent — never past it.
        let poisoned = TelemetryIngestReceipt::new(u64::MAX);
        assert_eq!(confirmed_row_ids(&ids, 3, Some(&poisoned)), vec![10, 20, 30]);

        // Fewer ids than the receipt counted: `take` never runs off the end.
        assert_eq!(confirmed_row_ids(&ids, 1, Some(&partial)), vec![10]);
    }

    #[tokio::test]
    async fn flush_telemetry_queue_keeps_rows_the_server_did_not_confirm() {
        let store = SqliteStore::open_in_memory().unwrap();
        store.set_telemetry_opt_in(true).unwrap();
        store
            .enqueue_text_diff(&make_text_diff("raw a", "final a"), "en-US", None)
            .unwrap();
        store
            .enqueue_text_diff(&make_text_diff("raw b", "final b"), "en-US", None)
            .unwrap();

        // The server stores only the first of the two rows and says so in the receipt.
        let (addr, server) =
            spawn_telemetry_replies(vec![("202 Accepted", "{\"accepted\": 1}")], 2).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);
        let status = flush_telemetry_queue_impl(&store, Some(endpoint)).await.unwrap();

        // The unconfirmed row stays queued and the flush says so, instead of deleting
        // both rows on the strength of the 202 alone.
        assert_eq!(store.pending_telemetry_count().unwrap(), 1);
        assert_eq!(status.pending_text_diffs, 1);
        assert_eq!(status.last_flush_failures.len(), 1);
        assert!(
            status.last_flush_failures[0].contains("confirmed 1 of 2"),
            "unexpected failure: {}",
            status.last_flush_failures[0]
        );
        server.abort();

        // The next flush retries exactly the kept row — the second one — and a
        // full receipt drains it.
        let (addr2, server2) =
            spawn_telemetry_replies(vec![("202 Accepted", "{\"accepted\": 1}")], 1).await;
        let endpoint2 = ApiEndpointConfig::new(format!("http://{addr2}"), None);
        let status2 = flush_telemetry_queue_impl(&store, Some(endpoint2)).await.unwrap();
        assert_eq!(store.pending_telemetry_count().unwrap(), 0);
        assert!(status2.last_flush_failures.is_empty());
        let requests = server2.await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].1.contains("raw b"), "the kept row must be retried");
        assert!(
            !requests[0].1.contains("raw a"),
            "the confirmed row must not be resent"
        );
    }

    #[tokio::test]
    async fn flush_telemetry_queue_keeps_label_rows_on_partial_receipt() {
        let store = SqliteStore::open_in_memory().unwrap();
        store.set_telemetry_opt_in(true).unwrap();
        store
            .enqueue_label_correction(&make_label_feedback("en-US", None))
            .unwrap();

        // A zero receipt: the server accepted the request but stored nothing.
        let (addr, server) =
            spawn_telemetry_replies(vec![("202 Accepted", "{\"accepted\": 0}")], 1).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);
        let status = flush_telemetry_queue_impl(&store, Some(endpoint)).await.unwrap();

        assert_eq!(store.pending_label_correction_count().unwrap(), 1);
        assert_eq!(status.pending_label_corrections, 1);
        assert_eq!(status.last_flush_failures.len(), 1);
        assert!(
            status.last_flush_failures[0].contains("confirmed 0 of 1"),
            "unexpected failure: {}",
            status.last_flush_failures[0]
        );
        server.abort();
    }

    /// A single over-wide queued row must not be able to stall a flush group forever.
    ///
    /// This is the same shape of wedge the per-group isolation above fixes, reached from inside a
    /// group instead of between groups. A compatible backend length-bounds each free-text field and
    /// refuses the **whole batch** when one is over — `validation_failed`, non-retryable, identical
    /// on every attempt — so an over-long row queued by an earlier build costs the whole group on
    /// every sync cycle for the life of the install. Quarantining the offender before the request
    /// means the healthy rows drain, the offender stays queued and is *named*, and nothing is
    /// silently discarded.
    #[tokio::test]
    async fn flush_quarantines_an_over_wide_row_and_still_drains_its_group() {
        let store = SqliteStore::open_in_memory().unwrap();
        store.set_telemetry_opt_in(true).unwrap();
        let wide = "x".repeat(tinycut_sync_client::MAX_TELEMETRY_TEXT_CHARS + 1);
        store
            .enqueue_text_diff(&make_text_diff("raw us", "final us"), "en-US", Some("vlog"))
            .unwrap();
        store
            .enqueue_text_diff(&make_text_diff("raw us", &wide), "en-US", Some("vlog"))
            .unwrap();

        // Exactly one request: the healthy row, without the over-wide one. Spawning the server
        // for one connection (not two) is what makes the assertion below a hang-proof proof
        // that a *second* request can never be made — the helper would block on it forever.
        let (addr, server) = spawn_telemetry_server(&["202 Accepted"], 1).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);
        let status = flush_telemetry_queue_impl(&store, Some(endpoint)).await.unwrap();

        // The healthy row left; the unsendable one is still queued rather than deleted.
        assert_eq!(
            store.pending_telemetry_count().unwrap(),
            1,
            "the quarantined row must stay queued, never be dropped"
        );
        assert_eq!(status.last_flush_failures.len(), 1);
        let report = &status.last_flush_failures[0];
        assert!(
            report.starts_with("text diffs [en-US / vlog]"),
            "unexpected failure: {report}"
        );
        assert!(
            report.contains(&tinycut_sync_client::MAX_TELEMETRY_TEXT_CHARS.to_string()),
            "the report must name the published bound it enforced: {report}"
        );
        assert!(report.contains("queue ids:"), "the stuck row must be findable: {report}");

        // The server saw one request carrying only the sendable row, so a batch it would have
        // refused whole never went out.
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].1.contains("final us"));
        assert!(
            !requests[0].1.contains(&"x".repeat(64)),
            "the over-wide text must not have been sent"
        );
    }

    /// A device whose clock is off by more than the tolerance is reported as a clock problem.
    ///
    /// The stamp is the one bound that is a property of the *device* rather than of the data, so it
    /// condemns every row of the queue at once and no retry helps. A flush that shipped them would
    /// fail identically forever and report an opaque `validation_failed`; quarantining first turns
    /// it into advice the user can act on, and the rows stay queued so a corrected clock drains
    /// them on the next flush.
    #[tokio::test]
    async fn flush_reports_a_wrong_device_clock_instead_of_a_validation_refusal() {
        let store = SqliteStore::open_in_memory().unwrap();
        store.set_telemetry_opt_in(true).unwrap();
        let mut stale = make_label_feedback("en-US", Some("vlog"));
        stale.created_at_unix =
            now_unix().saturating_sub(tinycut_sync_client::CLOCK_SKEW_TOLERANCE_SECS + 3_600);
        store.enqueue_label_correction(&stale).unwrap();

        // A port that is bound and immediately released, so nothing is listening. "Nothing was
        // sent" is then proved by the report itself rather than by a server whose handle would
        // have to be awaited forever to observe a connection that never comes: a flush that
        // reached for the network would fail on the transport and report that instead.
        let addr = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        };
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);
        let status = flush_telemetry_queue_impl(&store, Some(endpoint)).await.unwrap();

        assert_eq!(
            store.pending_label_correction_count().unwrap(),
            1,
            "a clock problem must not delete the user's corrections"
        );
        assert_eq!(
            status.last_flush_failures.len(),
            1,
            "exactly one failure — the quarantine — with no submission attempt behind it"
        );
        let report = &status.last_flush_failures[0];
        assert!(
            report.contains("system clock"),
            "a clock problem must be reported as one, got: {report}"
        );
        assert!(
            report.contains(&tinycut_sync_client::CLOCK_SKEW_TOLERANCE_SECS.to_string()),
            "the report must name the published tolerance: {report}"
        );
        assert!(
            !report.contains(&addr.to_string()),
            "no request may name the endpoint, because none may be made: {report}"
        );
    }

    /// A queued row with an empty `user_final` — the row a creator who deleted every word of a
    /// cue leaves behind — must not stall a flush group forever.
    ///
    /// The same shape of wedge as the over-wide row above, reached from the other published rule:
    /// a compatible backend refuses the whole batch over an empty `user_final`
    /// (`golden::ERROR_USER_FINAL_EMPTY`), non-retryably and identically on every attempt, so an
    /// empty-final row queued by an earlier build costs the whole group on every sync cycle for
    /// the life of the install. Quarantining it before the request means the healthy row drains,
    /// the empty one stays queued and is *named* with its real cause, and nothing is silently
    /// discarded.
    #[tokio::test]
    async fn flush_quarantines_an_empty_user_final_row_and_still_drains_its_group() {
        let store = SqliteStore::open_in_memory().unwrap();
        store.set_telemetry_opt_in(true).unwrap();
        store
            .enqueue_text_diff(&make_text_diff("raw us", "final us"), "en-US", Some("vlog"))
            .unwrap();
        // Deleted every word of the cue: ASR heard something, the creator's final is nothing.
        store
            .enqueue_text_diff(&make_text_diff("raw us", ""), "en-US", Some("vlog"))
            .unwrap();

        // Exactly one request: the healthy row, without the empty one. Spawning the server for
        // one connection (not two) is what makes this a hang-proof proof that a second request
        // can never be made.
        let (addr, server) = spawn_telemetry_server(&["202 Accepted"], 1).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);
        let status = flush_telemetry_queue_impl(&store, Some(endpoint)).await.unwrap();

        // The healthy row left; the unsendable one is still queued rather than deleted.
        assert_eq!(
            store.pending_telemetry_count().unwrap(),
            1,
            "the quarantined row must stay queued, never be dropped"
        );
        assert_eq!(status.last_flush_failures.len(), 1);
        let report = &status.last_flush_failures[0];
        assert!(
            report.starts_with("text diffs [en-US / vlog]"),
            "unexpected failure: {report}"
        );
        assert!(
            report.contains("no final text"),
            "the report must name the empty-final cause, not the length bound: {report}"
        );
        // The server saw one request carrying only the sendable row.
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].1.contains("final us"));
        assert!(
            !report.contains(&addr.to_string()),
            "no request may name the endpoint in the report: {report}"
        );
    }

    /// The text-diff half of the published clock-skew rule, end to end through a real flush: a
    /// device whose clock is off no longer ships its queued corrections to a server that will
    /// refuse the batch, and the report says "system clock" rather than a `validation_failed`.
    ///
    /// Before the stamp existed this was impossible for text diffs — `POST /v1/telemetry/text-diffs`
    /// carried no `created_at_unix`, so the rule the contract publishes for label corrections simply
    /// had nothing to judge, and a skewed device's text diffs went out with timestamps the trainer
    /// would trust. `QuarantineReason::ImplausibleTimestamp` could never fire for a text diff.
    #[tokio::test]
    async fn flush_reports_a_wrong_device_clock_for_a_text_diff_too() {
        let store = SqliteStore::open_in_memory().unwrap();
        store.set_telemetry_opt_in(true).unwrap();
        // The wire state a device whose clock has not been re-synced leaves behind: the row carries
        // a stamp an hour outside the published window, and the flush judges it against the device's
        // own (still wrong) clock.
        let mut stale = make_text_diff("raw us", "final us");
        stale.created_at_unix =
            now_unix().saturating_sub(tinycut_sync_client::CLOCK_SKEW_TOLERANCE_SECS + 3_600);
        store.enqueue_text_diff(&stale, "en-US", Some("vlog")).unwrap();
        let queued_stamp = store.list_pending_telemetry(10).unwrap()[0]
            .diff
            .created_at_unix;
        assert!(
            queued_stamp != 0,
            "the row must be stamped when it is queued, not left for the server to date"
        );

        // Nothing listening, so "nothing was sent" is proved by the report rather than by waiting
        // on a server handle: a flush that reached for the network would report a transport error.
        let addr = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        };
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);
        let status = flush_telemetry_queue_impl(&store, Some(endpoint)).await.unwrap();

        assert_eq!(
            store.pending_telemetry_count().unwrap(),
            1,
            "a clock problem must not delete the user's corrections"
        );
        assert_eq!(
            status.last_flush_failures.len(),
            1,
            "exactly one failure — the quarantine — with no submission attempt behind it"
        );
        let report = &status.last_flush_failures[0];
        assert!(
            report.contains("system clock"),
            "a clock problem must be reported as one for text diffs too, got: {report}"
        );
        assert!(
            !report.contains(&addr.to_string()),
            "no request may name the endpoint, because none may be made: {report}"
        );

        // And the stamp survived: the drain held the row back rather than re-dating it, so a
        // corrected clock drains the *original* correction time.
        let after = store.list_pending_telemetry(10).unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(
            after[0].diff.created_at_unix, queued_stamp,
            "a quarantined row must keep its own edit time, never pick up the flush time"
        );
    }

    /// The stamp reaches the wire. A flush that scrubbed and re-packaged a row without carrying
    /// `created_at_unix` through would send `0` for every queued correction — indistinguishable from
    /// an unstamped row, and exactly the defect the field exists to remove.
    #[tokio::test]
    async fn a_flushed_text_diff_carries_its_own_stamp_on_the_wire() {
        let store = SqliteStore::open_in_memory().unwrap();
        seed_opt_in_telemetry(&store);
        // Three groups: two text-diff locales and one label correction.
        let (addr, server) = spawn_telemetry_server(&["202 Accepted"], 3).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);
        let status = flush_telemetry_queue_impl(&store, Some(endpoint)).await.unwrap();
        assert!(
            status.last_flush_failures.is_empty(),
            "a fresh fixture must flush cleanly: {:?}",
            status.last_flush_failures
        );
        let requests = server.await.unwrap();

        let body = requests
            .iter()
            .find(|(_, body)| body.contains("final a"))
            .map(|(_, body)| body.clone())
            .expect("a text-diff batch was submitted");
        // Read the stamp straight out of the submitted JSON rather than through a helper, so the
        // assertion is about the bytes that left the device.
        let parsed: serde_json::Value = serde_json::from_str(&body).expect("the body is JSON");
        let sent = parsed["corrections"]
            .as_array()
            .cloned()
            .expect("a corrections array");
        assert_eq!(sent.len(), 1, "one group, one row: {body}");
        let stamp = sent[0]
            .get("created_at_unix")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_else(|| {
                panic!(
                    "the wire body must carry the row's stamp under the published field name: {body}"
                )
            });
        assert_ne!(stamp, 0, "a queued row must not go out unstamped");
        assert!(
            tinycut_core_domain::telemetry_timestamp_within_bound(stamp, now_unix()),
            "and the stamp that left must be inside the published skew window"
        );

        assert_eq!(
            store.pending_telemetry_count().unwrap(),
            0,
            "both queues drained"
        );
    }

    /// Seeds both opt-in queues plus a persisted anonymous client id.
    fn seed_opt_in_telemetry(store: &SqliteStore) -> String {
        store.set_telemetry_opt_in(true).unwrap();
        store
            .enqueue_text_diff(&make_text_diff("raw a", "final a"), "en-US", Some("vlog"))
            .unwrap();
        store
            .enqueue_text_diff(&make_text_diff("raw b", "final b"), "en-GB", None)
            .unwrap();
        store
            .enqueue_label_correction(&make_label_feedback("en-US", Some("vlog")))
            .unwrap();
        anonymous_client_id(store).unwrap()
    }

    #[tokio::test]
    async fn erase_my_telemetry_wipes_queues_opt_out_and_rotates_client_id_offline() {
        let store = SqliteStore::open_in_memory().unwrap();
        let client_id = seed_opt_in_telemetry(&store);
        assert!(!client_id.is_empty());

        let receipt = erase_my_telemetry_impl(&store, None).await.unwrap();

        assert_eq!(receipt.local_rows_erased, 3);
        assert!(receipt.opt_in_disabled);
        assert!(receipt.client_id_retired);
        assert_eq!(receipt.server_erasure, ServerErasureOutcome::NoEndpointConfigured);

        // Every queued row is gone from both queues and the status reads clean.
        let status = build_telemetry_status(&store).unwrap();
        assert!(!status.opt_in);
        assert_eq!(status.total_pending, 0);
        assert_eq!(store.pending_telemetry_count().unwrap(), 0);
        assert_eq!(store.pending_label_correction_count().unwrap(), 0);

        // The retired id is never handed back out: the next batch starts a fresh identity,
        // and that fresh id is stable across calls (it is not regenerated every time).
        let fresh = anonymous_client_id(&store).unwrap();
        assert!(!fresh.is_empty());
        assert_ne!(fresh, client_id, "retired id must not be reused");
        assert_eq!(anonymous_client_id(&store).unwrap(), fresh);

        // Erasing again is idempotent: nothing left to wipe, opt-in already off.
        let again = erase_my_telemetry_impl(&store, None).await.unwrap();
        assert_eq!(again.local_rows_erased, 0);
        assert!(!again.opt_in_disabled);
        assert_eq!(again.server_erasure, ServerErasureOutcome::NoEndpointConfigured);
    }

    #[tokio::test]
    async fn erase_my_telemetry_on_a_device_that_never_collected_is_a_clean_no_op() {
        let store = SqliteStore::open_in_memory().unwrap();

        let receipt = erase_my_telemetry_impl(&store, None).await.unwrap();
        assert_eq!(receipt.local_rows_erased, 0);
        assert!(!receipt.opt_in_disabled);
        assert!(
            !receipt.client_id_retired,
            "no anonymous id was ever issued, so there is nothing to retire"
        );
        assert_eq!(receipt.server_erasure, ServerErasureOutcome::NoEndpointConfigured);

        // Still fully opted out and still empty afterwards.
        let status = build_telemetry_status(&store).unwrap();
        assert!(!status.opt_in);
        assert_eq!(status.total_pending, 0);
    }

    #[tokio::test]
    async fn erase_my_telemetry_requests_server_erasure_for_the_retired_client_id() {
        let store = SqliteStore::open_in_memory().unwrap();
        let client_id = seed_opt_in_telemetry(&store);

        let (addr, server) = spawn_telemetry_server(&["204 No Content"], 1).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);
        let receipt = erase_my_telemetry_impl(&store, Some(endpoint)).await.unwrap();

        assert_eq!(receipt.local_rows_erased, 3);
        assert_eq!(receipt.server_erasure, ServerErasureOutcome::Confirmed);
        assert_eq!(store.pending_telemetry_count().unwrap(), 0);

        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].0.starts_with("DELETE ") && requests[0].0.contains("/v1/telemetry/me"),
            "unexpected request head: {}",
            requests[0].0
        );
        assert!(
            requests[0].0.to_ascii_lowercase().contains(&format!("x-tinycut-anonymous-client-id: {client_id}")),
            "erasure must name the anonymous client id it retires, got: {}",
            requests[0].0
        );
    }

    #[tokio::test]
    async fn erase_my_telemetry_still_wipes_local_rows_when_server_rejects() {
        let store = SqliteStore::open_in_memory().unwrap();
        seed_opt_in_telemetry(&store);

        let (addr, server) = spawn_telemetry_server(&["500 Internal Server Error"], 1).await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);
        let receipt = erase_my_telemetry_impl(&store, Some(endpoint)).await.unwrap();

        // An unreachable/rejecting server must never block, or hide, the local wipe.
        assert_eq!(receipt.server_erasure, ServerErasureOutcome::Failed);
        assert_eq!(receipt.local_rows_erased, 3);
        assert_eq!(store.pending_telemetry_count().unwrap(), 0);
        assert_eq!(store.pending_label_correction_count().unwrap(), 0);
        assert!(!store.get_telemetry_opt_in().unwrap());
        server.abort();
    }

    fn unique_temp_root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "tinycut-save-atomic-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn save_text_file_writes_atomically_and_leaves_no_temp_files() {
        let root = unique_temp_root("write");
        let target = root.join("nested").join("censor-report.md");

        // Parents are created on demand and the file lands complete.
        save_text_file(target.display().to_string(), "# first\n".into()).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# first\n");

        // Re-saving replaces the previous export in place.
        save_text_file(target.display().to_string(), "# second\n".into()).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# second\n");

        let leftovers: Vec<String> = std::fs::read_dir(root.join("nested"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("tinycut-tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "a successful export must not leave temp files behind: {leftovers:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_text_export_keeps_the_previous_file_and_cleans_its_temp() {
        let root = unique_temp_root("fail");
        let target = root.join("report.md");

        // An unwritable target (a directory here) must fail the save, keep whatever the
        // name held before, and never leave a half-written temp next to it.
        std::fs::create_dir(&target).unwrap();
        let err = save_text_file(target.display().to_string(), "payload".into())
            .expect_err("renaming a file over a directory must fail");
        assert!(!err.is_empty());
        assert!(target.is_dir(), "the pre-existing target must be untouched");

        let temps: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("tinycut-tmp"))
            .collect();
        assert!(
            temps.is_empty(),
            "a failed export must remove its temp file: {temps:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---------------------------------------------------------------------
    // Opt-in vision false-positive (hard negative) reports
    // ---------------------------------------------------------------------

    fn make_shield_track(kind: tinycut_core_domain::RedactionKind) -> RedactionTrack {
        use tinycut_core_domain::RedactionKeyframe;
        RedactionTrack {
            track_id: 7,
            kind,
            enabled: true,
            whitelisted: false,
            keyframes: vec![
                RedactionKeyframe {
                    frame_index: 5,
                    bbox: NormalizedBox { x: 0.5, y: 0.5, w: 0.2, h: 0.2 },
                    confidence: 0.42,
                },
                RedactionKeyframe {
                    frame_index: 20,
                    bbox: NormalizedBox { x: 0.1, y: 0.2, w: 0.3, h: 0.1 },
                    confidence: 0.91,
                },
            ],
        }
    }

    fn make_hard_negative_project(media_path: &str) -> Project {
        Project {
            id: Uuid::new_v4(),
            title: "Test".into(),
            media: MediaRef {
                id: Uuid::new_v4(),
                path: media_path.into(),
                duration_ms: 1_000,
                width: 640,
                height: 480,
                fps: 30.0,
            },
            is_nda_private: false,
            inference_mode: InferenceMode::Local,
            locale: "en-US".into(),
            content_domain: None,
        }
    }

    #[test]
    fn hard_negative_crop_plan_prefers_the_most_confident_padded_keyframe() {
        let track = make_shield_track(tinycut_core_domain::RedactionKind::LicensePlate);
        let (frame_index, bbox) = hard_negative_crop_plan(&track).expect("plan must exist");
        // The 0.91-confidence keyframe wins over the 0.42 one, padded 10% per side:
        // x 0.1 - 0.015 = 0.085, w 0.3 + 0.03 = 0.33.
        assert_eq!(frame_index, 20);
        assert!((bbox.x - 0.085).abs() < 1e-6, "unexpected x: {}", bbox.x);
        assert!((bbox.y - 0.195).abs() < 1e-6, "unexpected y: {}", bbox.y);
        assert!((bbox.w - 0.33).abs() < 1e-6, "unexpected w: {}", bbox.w);
        assert!((bbox.h - 0.11).abs() < 1e-6, "unexpected h: {}", bbox.h);

        let mut empty = make_shield_track(tinycut_core_domain::RedactionKind::Face);
        empty.keyframes.clear();
        assert!(hard_negative_crop_plan(&empty).is_none());
    }

    #[test]
    fn hard_negative_reports_carry_the_wire_model_versions_and_labels() {
        use tinycut_core_domain::RedactionKind;
        assert_eq!(
            hard_negative_model_version(RedactionKind::LicensePlate),
            "rtdetrv2-r18-plate"
        );
        assert_eq!(
            hard_negative_model_version(RedactionKind::Face),
            "yunet-2023mar"
        );
        assert_eq!(
            hard_negative_model_version(RedactionKind::ScreenPii),
            "ppocrv4-mobile-det"
        );
        // rqrr ships inside the client, so a QR false positive reports the built-in tag.
        assert_eq!(
            hard_negative_model_version(RedactionKind::QrCode),
            "rqrr-builtin"
        );
        assert_eq!(
            hard_negative_rejected_label(RedactionKind::LicensePlate),
            "license_plate"
        );
        assert_eq!(hard_negative_rejected_label(RedactionKind::Face), "face");
        assert_eq!(
            hard_negative_rejected_label(RedactionKind::ScreenPii),
            "screen_pii"
        );
        assert_eq!(
            hard_negative_rejected_label(RedactionKind::QrCode),
            "qr_code"
        );
    }

    #[tokio::test]
    async fn report_false_positive_refuses_without_opt_in_endpoint_or_on_nda_projects() {
        let store = SqliteStore::open_in_memory().unwrap();
        let project = make_hard_negative_project("/tmp/does-not-matter.mp4");
        let track = make_shield_track(tinycut_core_domain::RedactionKind::LicensePlate);
        let media = project.media.clone();

        // Opt-in off: nothing is decoded and nothing leaves the machine.
        let err = report_shield_false_positive_impl(&store, &FfmpegMediaExtractor::default(), None, &project, &track, &media)
            .await
            .unwrap_err();
        assert!(err.contains("opt-in"), "unexpected error: {err}");

        // Opted in but no configured endpoint: still refused before any work.
        store.set_telemetry_opt_in(true).unwrap();
        let err = report_shield_false_positive_impl(&store, &FfmpegMediaExtractor::default(), None, &project, &track, &media)
            .await
            .unwrap_err();
        assert!(
            err.contains("TINYCUT_API_BASE_URL"),
            "unexpected error: {err}"
        );

        // NDA-locked project: the crop never exists, let alone uploads.
        let mut nda = project.clone();
        nda.is_nda_private = true;
        let err = report_shield_false_positive_impl(&store, &FfmpegMediaExtractor::default(), None, &nda, &track, &media)
            .await
            .unwrap_err();
        assert!(err.contains("NDA"), "unexpected error: {err}");
    }

    /// Generates a small solid-pattern clip so the crop path runs against real decoded
    /// pixels rather than a fixture.
    fn generate_hard_negative_clip(path: &Path) {
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1:size=640x480:rate=30",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                path.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg must be installed to generate the test clip");
        assert!(status.success(), "ffmpeg test clip generation failed");
    }

    /// Loopback control plane + object store: answers the slot `POST` with a presigned
    /// URL pointing back at itself, then records the crop `PUT` byte-for-byte.
    async fn spawn_hard_negative_server() -> (
        std::net::SocketAddr,
        tokio::task::JoinHandle<(String, String, String, Vec<u8>)>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            // 1. Slot request.
            let (mut sock, _) = listener.accept().await.expect("slot request");
            let mut buf = Vec::new();
            let mut byte = [0u8; 1];
            while !buf.ends_with(b"\r\n\r\n") {
                match sock.read(&mut byte).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => buf.push(byte[0]),
                }
            }
            let head = String::from_utf8_lossy(&buf).to_string();
            let content_length = head
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                .and_then(|l| l.split(':').nth(1))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            let mut body = vec![0u8; content_length];
            let _ = sock.read_exact(&mut body).await;
            let post_head = head.replace("\r\n", "\n");
            let post_body = String::from_utf8_lossy(&body).to_string();
            let slot = serde_json::json!({
                "upload_id": "11111111-2222-3333-4444-555555555555",
                "upload_url": format!("http://{addr}/crop.png"),
                "expires_in_secs": 300u64,
            });
            let slot_bytes = serde_json::to_vec(&slot).unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                slot_bytes.len()
            );
            let _ = sock.write_all(response.as_bytes()).await;
            let _ = sock.write_all(&slot_bytes).await;
            let _ = sock.shutdown().await;

            // 2. Presigned crop PUT.
            let (mut sock, _) = listener.accept().await.expect("crop PUT");
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                match sock.read(&mut byte).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => head.push(byte[0]),
                }
            }
            let head_str = String::from_utf8_lossy(&head).to_string();
            let content_length = head_str
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                .and_then(|l| l.split(':').nth(1))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            let mut crop = vec![0u8; content_length];
            let _ = sock.read_exact(&mut crop).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            let _ = sock.shutdown().await;
            (post_head, post_body, head_str.replace("\r\n", "\n"), crop)
        });
        (addr, handle)
    }

    #[tokio::test]
    async fn report_false_positive_uploads_a_capped_png_crop_of_the_best_keyframe() {
        let root = std::env::temp_dir().join(format!("tinycut-hardneg-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let clip = root.join("clip.mp4");
        generate_hard_negative_clip(&clip);

        let store = SqliteStore::open_in_memory().unwrap();
        store.set_telemetry_opt_in(true).unwrap();
        let project = make_hard_negative_project(clip.to_str().unwrap());
        // A near-full-frame box forces the local cap: the raw crop is ~630px wide,
        // so the uploaded PNG must come back at exactly the 256px contract ceiling.
        let mut track = make_shield_track(tinycut_core_domain::RedactionKind::LicensePlate);
        track.keyframes[1].bbox = NormalizedBox { x: 0.05, y: 0.05, w: 0.9, h: 0.9 };

        let (addr, server) = spawn_hard_negative_server().await;
        let endpoint = ApiEndpointConfig::new(format!("http://{addr}"), None);
        let upload_id = report_shield_false_positive_impl(
            &store,
            &FfmpegMediaExtractor::default(),
            Some(endpoint),
            &project,
            &track,
            &project.media.clone(),
        )
        .await
        .expect("the opt-in false-positive report must succeed");
        assert_eq!(upload_id, "11111111-2222-3333-4444-555555555555");

        let (put_head, crop) = {
            let (post_head, post_body, put_head, crop) = server.await.unwrap();
            // The slot request declares the capped dimensions and the wire identity.
            assert!(
                post_head.starts_with("POST /v1/telemetry/vision-negatives"),
                "unexpected: {post_head}"
            );
            let client_id = anonymous_client_id(&store).unwrap();
            assert!(post_body.contains(&client_id), "slot body: {post_body}");
            assert!(post_body.contains("\"rejected_label\":\"license_plate\""));
            assert!(post_body.contains("\"model_version\":\"rtdetrv2-r18-plate\""));
            assert!(post_body.contains("\"crop_width\":256"));
            (put_head, crop)
        };
        assert!(put_head.starts_with("PUT /crop.png"), "unexpected: {put_head}");
        assert!(
            put_head.to_ascii_lowercase().contains("content-type: image/png"),
            "the crop must be labelled as PNG: {put_head}"
        );
        assert_eq!(&crop[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        // IHDR carries the true pixel size: capped at the contract ceiling, and equal
        // to the dimensions the slot request declared.
        assert_eq!(&crop[12..16], b"IHDR");
        let png_w = u32::from_be_bytes(crop[16..20].try_into().unwrap());
        let png_h = u32::from_be_bytes(crop[20..24].try_into().unwrap());
        assert_eq!(png_w, 256, "the long edge must be capped at 256px");
        assert!(png_h > 0 && png_h <= 256);

        let _ = std::fs::remove_dir_all(&root);
    }
}
