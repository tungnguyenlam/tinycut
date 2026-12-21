use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tinycut_core_domain::{
    DefaultModelSpec, DomainError, DomainResult, ModelInstallStatus, ModelIntegrityReport,
    ModelIntegrityState, ModelManifest, ModelType, default_lightweight_models,
    default_model_manifest, default_model_spec, is_safe_model_download_url,
    validate_model_manifest,
};
use tokio::io::AsyncWriteExt;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_part_path(dir: &Path, filename: &str) -> PathBuf {
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{filename}.{}.{seq}.part", std::process::id()))
}

/// Parses the start offset from a `Content-Range: bytes START-END/TOTAL` header, or
/// `None` when the header is missing or malformed.
fn content_range_start(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let value = headers.get(reqwest::header::CONTENT_RANGE)?.to_str().ok()?;
    let rest = value.strip_prefix("bytes ")?;
    let start = rest.split('-').next()?.trim();
    start.parse().ok()
}

fn is_safe_download_url(raw: &str) -> bool {
    // The single published rule lives in `tinycut-core-domain` so every fetch path — this
    // downloader, the OTA manifest client, and the redirect policy below — enforces the same
    // safety boundary instead of one deployment's private opinion of it.
    is_safe_model_download_url(raw)
}

/// Reads a manifest response body, capped at [`MAX_MANIFEST_BYTES`]: a `Content-Length` over the
/// bound is refused before a single body byte is read, and a body that grows past the cap
/// mid-stream aborts instead of being buffered whole.
async fn read_manifest_body_capped(
    resp: reqwest::Response,
    manifest_url: &str,
) -> DomainResult<Vec<u8>> {
    if let Some(len) = resp.content_length()
        && len > MAX_MANIFEST_BYTES as u64
    {
        return Err(DomainError::Storage(format!(
            "manifest at {manifest_url} announces {len} bytes, over this client's {MAX_MANIFEST_BYTES} byte cap for a manifest response; refusing to buffer a runaway response"
        )));
    }
    let mut stream = std::pin::pin!(resp.bytes_stream());
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|e| DomainError::Storage(format!("failed reading manifest body: {e}")))?;
        body.extend_from_slice(&chunk);
        if body.len() > MAX_MANIFEST_BYTES {
            return Err(DomainError::Storage(format!(
                "manifest at {manifest_url} grew past this client's {MAX_MANIFEST_BYTES} byte cap; refusing to buffer a runaway response"
            )));
        }
    }
    Ok(body)
}

/// Returns `true` when an already-installed model file must be replaced by a fresh download:
/// the file exists but its SHA-256 differs from `expected_sha256` (a truncated download, a
/// half-copied cache folder, or bit-rot), or it cannot be read/hashed at all.
///
/// An empty `expected_sha256` means the catalog pins no digest, so there is nothing to check
/// and the file is trusted; `path` pointing at nothing is likewise not stale here (callers use
/// [`ModelManager::resolve_if_installed`] for that).
fn installed_file_is_stale(path: &Path, expected_sha256: &str) -> bool {
    let expected = expected_sha256.trim();
    if expected.is_empty() || !path.exists() {
        return false;
    }
    match sha256_file_hex(path) {
        Ok(actual) => !actual.eq_ignore_ascii_case(expected),
        Err(_) => true,
    }
}

fn sha256_file_hex(path: &Path) -> DomainResult<String> {
    let mut file = std::fs::File::open(path).map_err(|e| {
        DomainError::Storage(format!(
            "failed to open {} for sha256 check: {e}",
            path.display()
        ))
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| {
            DomainError::Storage(format!(
                "failed to read {} for sha256 check: {e}",
                path.display()
            ))
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Files smaller than this are treated as "not installed" everywhere in the hub, so an
/// integrity sweep uses the same floor rather than reporting a stub file as `Verified`.
const INSTALLED_MIN_BYTES: u64 = 1024;

/// Total attempts (first try included) for one model download before giving up. Model
/// weights are the largest files TinyCut fetches, so one transient network blip or an
/// over-capacity CDN should not force a manual re-run of the download.
const DOWNLOAD_MAX_ATTEMPTS: usize = 3;

/// Base delay between download attempts; doubles per retry (500 ms, 1 s, …) so a short
/// outage heals without hammering the peer.
const DOWNLOAD_RETRY_BASE_DELAY: Duration = Duration::from_millis(500);

/// Partial files older than this are treated as orphans of a crashed or killed run and
/// swept best-effort before a fresh download starts. Long enough that a live download
/// in another process on the same cache dir is never touched.
pub const STALE_PART_MAX_AGE: Duration = Duration::from_secs(6 * 60 * 60);

/// A `.part` file whose mtime is at least this old (but younger than [`STALE_PART_MAX_AGE`])
/// is treated as abandoned by a crashed run and adopted for HTTP `Range` resume instead of
/// downloaded from scratch. A live writer in another process touches its file every chunk,
/// so a quiet file is never someone else's in-flight download.
const ADOPTABLE_PART_QUIET: Duration = Duration::from_secs(30);

/// Extra free space a download must find beyond the catalogued file size before it starts:
/// covers the `.part` + final-file overlap window, temp scratch, and keeps the filesystem
/// from filling to the last block mid-download (which fails writes opaquely).
const DISK_SPACE_HEADROOM_BYTES: u64 = 64 * 1024 * 1024;

/// Largest response body a remote OTA manifest may occupy. A catalog of model artifacts is a
/// few kilobytes of JSON; anything near a megabyte is a misrouted or hostile peer, and
/// `resp.bytes()` would happily buffer whatever it keeps streaming.
pub const MAX_MANIFEST_BYTES: usize = 1024 * 1024;

/// Widens a `statvfs` counter to `u64`; field widths differ per platform (`f_bavail` is
/// `u32` on macOS, `u64` on Linux), so the conversion stays generic instead of casting.
fn widen_statvfs<T: Into<u64>>(value: T) -> u64 {
    value.into()
}

/// Bytes of free space available to the current user on the volume holding `path`, or `None`
/// when the platform or filesystem cannot answer (the download pre-flight treats that as
/// "unknown" and lets the download itself decide).
#[must_use]
pub fn available_disk_bytes(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stats) };
        if rc != 0 {
            return None;
        }
        // `f_frsize` is the fundamental block size; `f_bavail` counts blocks available
        // to unprivileged users, which is what the download can actually use.
        let block = widen_statvfs(stats.f_frsize.max(stats.f_bsize));
        Some(block.saturating_mul(widen_statvfs(stats.f_bavail)))
    }
    #[cfg(not(unix))]
    {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut free_bytes_available = 0u64;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetDiskFreeSpaceExW(
                lp_directory_name: *const u16,
                lp_free_bytes_available_to_caller: *mut u64,
                lp_total_number_of_bytes: *mut u64,
                lp_total_number_of_free_bytes: *mut u64,
            ) -> i32;
        }
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_mut_ptr(),
                &mut free_bytes_available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free_bytes_available)
    }
}

/// Free space a catalogued download must have before it starts: the file size plus
/// [`DISK_SPACE_HEADROOM_BYTES`]. A spec with an unknown size (`0`) requires only the headroom.
#[must_use]
pub fn required_download_bytes(size_bytes: u64) -> u64 {
    size_bytes.saturating_add(DISK_SPACE_HEADROOM_BYTES)
}

/// Renders a byte count for user-facing messages (`512.0 MB`, `3.2 GB`); keeps disk-space
/// errors actionable without printing raw 10-digit numbers.
fn format_bytes_human(bytes: u64) -> String {
    const MB: f64 = 1_000_000.0;
    const GB: f64 = 1_000_000_000.0;
    let n = bytes as f64;
    if n >= GB {
        format!("{:.1} GB", n / GB)
    } else if n >= MB {
        format!("{:.1} MB", n / MB)
    } else {
        format!("{bytes} B")
    }
}

/// Why a single download attempt failed.
enum DownloadFailure {
    /// Transport error, an over-capacity answer (HTTP 429/5xx), or a body cut mid-stream:
    /// safe and worth retrying with backoff.
    Transient(String),
    /// A deterministic refusal — unsafe URL, client-side rejection (4xx), wrong digest, or
    /// a short payload: repeating it would just fail the same way.
    Fatal(String),
}

impl DownloadFailure {
    fn message(&self) -> &str {
        match self {
            Self::Transient(m) | Self::Fatal(m) => m,
        }
    }

    fn is_transient(&self) -> bool {
        matches!(self, Self::Transient(_))
    }
}

/// Outcome of a [`ModelManager::cleanup_partial_downloads`] sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PartialDownloadSweep {
    /// Orphaned `.part` files deleted.
    pub reclaimed_files: usize,
    /// Bytes reclaimed by [`Self::reclaimed_files`].
    pub reclaimed_bytes: u64,
    /// `.part` files still on disk after the sweep (fresh ones that may belong to a live
    /// download, plus entries whose metadata could not be read).
    pub remaining_files: usize,
}

/// Returns the process-wide shared ONNX Runtime [`ort::environment::Environment`].
///
/// `ort` 2.0 only allows a single `Environment` per process, so both `tinycut-ai-audio`
/// (Silero-VAD) and `tinycut-vision-shield` (YuNet, SFace, RT-DETRv2, PP-OCR) share
/// this lazily initialized instance.
#[cfg(feature = "onnx")]
pub fn shared_ort_environment() -> DomainResult<&'static ort::environment::Environment> {
    static ENV: std::sync::OnceLock<ort::environment::Environment> = std::sync::OnceLock::new();
    static INIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if let Some(env) = ENV.get() {
        return Ok(env);
    }
    let _guard = INIT_LOCK
        .lock()
        .map_err(|e| DomainError::Inference(format!("ort init lock poisoned: {e}")))?;
    if let Some(env) = ENV.get() {
        return Ok(env);
    }
    let created = ort::init()
        .with_name("tinycut")
        .build()
        .map_err(|e| DomainError::Inference(format!("ort environment init failed: {e}")))?;
    let _ = ENV.set(created);
    ENV.get()
        .ok_or_else(|| DomainError::Inference("ort environment unavailable".into()))
}

/// Local model cache and downloader for TinyCut's default lightweight models.
///
/// Stores downloaded weights in `~/.tinycut/models` by default (overridable via
/// `TINYCUT_MODELS_DIR` or [`ModelManager::with_dir`]).
#[derive(Debug, Clone)]
pub struct ModelManager {
    models_dir: PathBuf,
    client: reqwest::Client,
}

impl Default for ModelManager {
    fn default() -> Self {
        Self::with_dir(Self::default_dir())
    }
}

impl ModelManager {
    /// Resolves the default on-disk model directory (`$TINYCUT_MODELS_DIR` or `~/.tinycut/models`).
    pub fn default_dir() -> PathBuf {
        if let Ok(custom) = std::env::var("TINYCUT_MODELS_DIR") {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap_or_else(|_| ".".into());
        PathBuf::from(home).join(".tinycut").join("models")
    }

    pub fn with_dir(models_dir: impl Into<PathBuf>) -> Self {
        let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("too many redirects");
            }
            if !is_safe_download_url(attempt.url().as_str()) {
                return attempt.error("unsafe redirect target (non-HTTPS/non-loopback)");
            }
            attempt.follow()
        });
        let client = reqwest::Client::builder()
            .user_agent("tinycut/0.1")
            .redirect(redirect_policy)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            models_dir: models_dir.into(),
            client,
        }
    }

    pub fn models_dir(&self) -> &Path {
        &self.models_dir
    }

    /// Expected local path for a given task's default lightweight model.
    pub fn model_path(&self, task: ModelType) -> Option<PathBuf> {
        default_model_spec(task).map(|spec| self.models_dir.join(spec.filename))
    }

    /// Returns `Some(path)` only if the model file is already present on disk and non-empty.
    pub fn resolve_if_installed(&self, task: ModelType) -> Option<PathBuf> {
        let path = self.model_path(task)?;
        let meta = std::fs::metadata(&path).ok()?;
        if meta.is_file() && meta.len() >= INSTALLED_MIN_BYTES {
            Some(path)
        } else {
            None
        }
    }

    /// Hash-checks one catalogued model file on disk against the digest pinned in `spec`.
    ///
    /// Blocking (it streams the whole file), so long-running callers should hop off the
    /// async executor. Never fails: an unreadable file is reported as [`ModelIntegrityState::Corrupted`]
    /// with `actual_sha256: None`.
    pub fn integrity_for_spec(&self, spec: &DefaultModelSpec) -> ModelIntegrityReport {
        let path = self.models_dir.join(&spec.filename);
        let expected = spec.sha256.trim().to_string();
        let on_disk = std::fs::metadata(&path)
            .ok()
            .filter(|m| m.is_file() && m.len() >= INSTALLED_MIN_BYTES);
        let Some(meta) = on_disk else {
            return ModelIntegrityReport {
                task: spec.task,
                display_name: spec.display_name.clone(),
                state: ModelIntegrityState::Missing,
                expected_sha256: None,
                actual_sha256: None,
                bytes_on_disk: 0,
            };
        };
        if expected.is_empty() {
            return ModelIntegrityReport {
                task: spec.task,
                display_name: spec.display_name.clone(),
                state: ModelIntegrityState::Unpinned,
                expected_sha256: None,
                actual_sha256: None,
                bytes_on_disk: meta.len(),
            };
        }
        let (state, actual) = match sha256_file_hex(&path) {
            Ok(actual) if actual.eq_ignore_ascii_case(&expected) => {
                (ModelIntegrityState::Verified, Some(actual))
            }
            Ok(actual) => {
                tracing::warn!(
                    model_id = %spec.id,
                    path = %path.display(),
                    expected = %expected,
                    actual = %actual,
                    "installed model digest does not match the pinned digest"
                );
                (ModelIntegrityState::Corrupted, Some(actual))
            }
            Err(e) => {
                tracing::warn!(
                    model_id = %spec.id,
                    path = %path.display(),
                    "could not hash installed model: {e}"
                );
                (ModelIntegrityState::Corrupted, None)
            }
        };
        ModelIntegrityReport {
            task: spec.task,
            display_name: spec.display_name.clone(),
            state,
            expected_sha256: Some(expected),
            actual_sha256: actual,
            bytes_on_disk: meta.len(),
        }
    }

    /// Integrity report for the model plugged into `task`.
    pub fn integrity_for(&self, task: ModelType) -> DomainResult<ModelIntegrityReport> {
        let spec = self
            .effective_specs()
            .into_iter()
            .find(|s| s.task == task)
            .ok_or_else(|| {
                DomainError::Storage(format!("no model spec registered for {task:?}"))
            })?;
        Ok(self.integrity_for_spec(&spec))
    }

    /// The specs the download paths would actually honour: the built-in catalog, with any cached
    /// OTA manifest's overrides applied. Checking a file against the built-in digest alone would
    /// flag a cache the downloader considers current (or the reverse) once a manifest is cached.
    fn effective_specs(&self) -> Vec<DefaultModelSpec> {
        match self.load_cached_manifest() {
            Some(manifest) => Self::merge_manifest_specs(&manifest),
            None => default_lightweight_models(),
        }
    }

    /// Runs an integrity sweep over every cached weights file, one report per catalogued task.
    /// Blocking: hashing every model costs a full disk read, so long-running callers should hop
    /// off the async executor.
    pub fn verify_all(&self) -> Vec<ModelIntegrityReport> {
        self.effective_specs()
            .iter()
            .map(|spec| self.integrity_for_spec(spec))
            .collect()
    }

    /// Returns the installation status of every default lightweight model in the catalog.
    /// The spec attached to each row comes from [`Self::effective_specs`] — the same source the
    /// download and integrity paths honour — so a cached OTA manifest promotion reports the
    /// version, digest, and URL that were actually downloaded and verified, not the built-in
    /// pins the file no longer matches.
    pub fn list_statuses(&self) -> Vec<ModelInstallStatus> {
        self.effective_specs()
            .into_iter()
            .map(|spec| self.status_for_spec(spec))
            .collect()
    }

    pub fn status_for(&self, task: ModelType) -> Option<ModelInstallStatus> {
        self.effective_specs()
            .into_iter()
            .find(|spec| spec.task == task)
            .map(|spec| self.status_for_spec(spec))
    }

    fn status_for_spec(&self, spec: DefaultModelSpec) -> ModelInstallStatus {
        let path = self.models_dir.join(&spec.filename);
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() && meta.len() >= INSTALLED_MIN_BYTES => ModelInstallStatus {
                spec,
                installed: true,
                local_path: Some(path.display().to_string()),
                bytes_on_disk: meta.len(),
            },
            _ => ModelInstallStatus {
                spec,
                installed: false,
                local_path: None,
                bytes_on_disk: 0,
            },
        }
    }

    /// Returns the built-in manifest representing the default lightweight model catalog.
    pub fn default_manifest() -> ModelManifest {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        default_model_manifest(now)
    }

    /// Path to the locally cached OTA model manifest (`manifest.json`).
    pub fn cached_manifest_path(&self) -> PathBuf {
        self.models_dir.join("manifest.json")
    }

    /// Validates an OTA manifest's artifact URLs and SHA-256 digests before applying it.
    /// Allows `https://` URLs and loopback `http://127.0.0.1` / `http://localhost` / `http://[::1]`
    /// (with no embedded userinfo) for local dev.
    ///
    /// Delegates to the published [`tinycut_core_domain::validate_model_manifest`] rule — the
    /// same one the `/v1/models/manifest` client enforces — so a manifest can never pass one
    /// fetch path's validation and fail (or, worse, pass both by drifting apart) the other.
    pub fn validate_manifest(manifest: &ModelManifest) -> DomainResult<()> {
        validate_model_manifest(manifest)
    }

    /// Polls a remote `/v1/models/manifest` endpoint, validates it, and persists a local cache copy.
    ///
    /// The response body is read through [`read_manifest_body_capped`], so a manifest endpoint
    /// that streams gigabytes (misrouted, truncated-then-retried into a media file, or hostile)
    /// fails with an actionable error instead of spending the client's memory.
    pub async fn fetch_remote_manifest(&self, manifest_url: &str) -> DomainResult<ModelManifest> {
        if !is_safe_download_url(manifest_url) {
            return Err(DomainError::Storage(format!(
                "refusing to fetch manifest from unsafe URL: {manifest_url}"
            )));
        }
        let resp = self
            .client
            .get(manifest_url.trim())
            .send()
            .await
            .map_err(|e| {
                DomainError::Storage(format!("failed to fetch manifest {manifest_url}: {e}"))
            })?;

        if !resp.status().is_success() {
            return Err(DomainError::Storage(format!(
                "manifest endpoint {manifest_url} returned HTTP {}",
                resp.status()
            )));
        }

        let bytes = read_manifest_body_capped(resp, manifest_url).await?;
        let manifest: ModelManifest = serde_json::from_slice(&bytes)
            .map_err(|e| DomainError::Storage(format!("invalid model manifest JSON: {e}")))?;
        Self::validate_manifest(&manifest)?;
        self.save_cached_manifest(&manifest)?;
        Ok(manifest)
    }

    /// Persists a validated `ModelManifest` to `{models_dir}/manifest.json` atomically.
    pub fn save_cached_manifest(&self, manifest: &ModelManifest) -> DomainResult<()> {
        Self::validate_manifest(manifest)?;
        std::fs::create_dir_all(&self.models_dir).map_err(|e| {
            DomainError::Storage(format!(
                "failed to create models dir {}: {e}",
                self.models_dir.display()
            ))
        })?;
        let json = serde_json::to_vec_pretty(manifest)
            .map_err(|e| DomainError::Storage(format!("failed serializing manifest: {e}")))?;
        let final_path = self.cached_manifest_path();
        let tmp_path = unique_part_path(&self.models_dir, "manifest.json");
        std::fs::write(&tmp_path, json).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            DomainError::Storage(format!("failed writing {}: {e}", tmp_path.display()))
        })?;
        std::fs::rename(&tmp_path, &final_path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            DomainError::Storage(format!("failed finalizing {}: {e}", final_path.display()))
        })?;
        Ok(())
    }

    /// Loads the previously cached OTA manifest if present and valid.
    pub fn load_cached_manifest(&self) -> Option<ModelManifest> {
        let bytes = std::fs::read(self.cached_manifest_path()).ok()?;
        let manifest: ModelManifest = serde_json::from_slice(&bytes).ok()?;
        Self::validate_manifest(&manifest).ok()?;
        Some(manifest)
    }

    /// Merges OTA manifest artifact overrides (`download_url`, `sha256`, `size_bytes`, `version`)
    /// onto the built-in catalog while keeping local filenames pinned (preventing path traversal).
    /// Empty override fields never clobber built-in values: an artifact that omits `sha256` keeps
    /// the catalog's pinned digest so verification stays enforced for that model. The artifact's
    /// `tier` is never copied: the published catalog rule is that the device tier always comes
    /// from the catalog, and this merge is the last gate before weights land — a manifest that
    /// skipped `merge_model_releases` (a self-hosted backend, a hand-written cache file) must not
    /// be able to move a slot between device classes.
    pub fn merge_manifest_specs(manifest: &ModelManifest) -> Vec<DefaultModelSpec> {
        default_lightweight_models()
            .into_iter()
            .map(|mut spec| {
                if let Some(ov) = manifest.models.iter().find(|a| a.model_type == spec.task) {
                    let version = ov.version.trim();
                    if !version.is_empty() {
                        spec.id = version.to_string();
                    }
                    let url = ov.download_url.trim();
                    if !url.is_empty() {
                        spec.download_url = url.to_string();
                    }
                    let sha = ov.sha256.trim();
                    if !sha.is_empty() {
                        spec.sha256 = sha.to_string();
                    }
                    if ov.size_bytes > 0 {
                        spec.size_bytes = ov.size_bytes;
                    }
                    // `tier` is deliberately not copied: the catalog owns the device tier (see the
                    // doc comment), and artifact-safety validation never checks it.
                }
                spec
            })
            .collect()
    }

    /// Ensures the model for `task` is installed using an OTA `manifest` (verifying its SHA-256
    /// digest before moving into place, and re-downloading if an already-installed file does not
    /// match the manifest's pinned SHA-256 digest).
    pub async fn ensure_model_from_manifest_with_progress<F>(
        &self,
        task: ModelType,
        manifest: &ModelManifest,
        on_progress: F,
    ) -> DomainResult<PathBuf>
    where
        F: FnMut(u64, u64),
    {
        Self::validate_manifest(manifest)?;
        let spec = Self::merge_manifest_specs(manifest)
            .into_iter()
            .find(|s| s.task == task)
            .ok_or_else(|| {
                DomainError::Storage(format!("no model spec registered for {task:?}"))
            })?;
        if let Some(existing) = self.resolve_if_installed(task) {
            let expected_sha = spec.sha256.trim();
            if expected_sha.is_empty() {
                return Ok(existing);
            }
            if let Ok(actual_sha) = sha256_file_hex(&existing)
                && actual_sha.eq_ignore_ascii_case(expected_sha)
            {
                return Ok(existing);
            }
            tracing::info!(
                model_id = %spec.id,
                path = %existing.display(),
                "existing model digest differs from OTA manifest; downloading update"
            );
        }
        self.download_spec_with_progress(&spec, on_progress).await
    }

    /// Ensures the default lightweight model for `task` is downloaded locally.
    /// Downloads atomically to a `.part` file, verifies SHA-256 when pinned, and renames into place.
    pub async fn ensure_model(&self, task: ModelType) -> DomainResult<PathBuf> {
        self.ensure_model_with_progress(task, |_, _| {}).await
    }

    /// Same as [`ModelManager::ensure_model`], reporting `(downloaded_bytes, total_bytes)` progress.
    pub async fn ensure_model_with_progress<F>(
        &self,
        task: ModelType,
        on_progress: F,
    ) -> DomainResult<PathBuf>
    where
        F: FnMut(u64, u64),
    {
        // Same single source of truth as the download and integrity paths: a cached OTA
        // manifest overrides the built-in pinning. Checking staleness against the built-in
        // digest alone would call a manifest-fresh cache stale after a promotion and download
        // the older built-in weights over it — or keep a manifest-flagged-corrupt file as
        // "installed" forever.
        let spec = self
            .effective_specs()
            .into_iter()
            .find(|spec| spec.task == task)
            .ok_or_else(|| {
                DomainError::Storage(format!(
                    "no default lightweight model registered for {task:?}"
                ))
            })?;
        if let Some(existing) = self.resolve_if_installed(task)
            && !installed_file_is_stale(&existing, &spec.sha256)
        {
            return Ok(existing);
        }
        self.download_spec_with_progress(&spec, on_progress).await
    }

    /// Ensures all companion files for a task are installed (e.g. Qwen GGUF + its tokenizer JSON).
    pub async fn ensure_task_bundle(
        &self,
        task: ModelType,
    ) -> DomainResult<Vec<ModelInstallStatus>> {
        self.ensure_task_bundle_with_progress(task, |_, _| {}).await
    }

    /// Same as [`ModelManager::ensure_task_bundle`], emitting `(model_display_name, percent)`.
    pub async fn ensure_task_bundle_with_progress<F>(
        &self,
        task: ModelType,
        mut on_progress: F,
    ) -> DomainResult<Vec<ModelInstallStatus>>
    where
        F: FnMut(&str, u8),
    {
        let mut tasks = vec![task];
        if task == ModelType::TextFixer {
            tasks.push(ModelType::TextFixerTokenizer);
        }
        if task == ModelType::ScreenOcrDet {
            tasks.push(ModelType::ScreenOcrRec);
        }
        let total = tasks.len().max(1);
        for (idx, t) in tasks.into_iter().enumerate() {
            let label = default_model_spec(t)
                .map(|s| s.display_name)
                .unwrap_or_else(|| format!("{t:?}"));
            let base = (idx * 100) / total;
            let span = 100 / total;
            let _ = self
                .ensure_model_with_progress(t, |done, expected| {
                    let frac = (done.min(expected) * (span as u64))
                        .checked_div(expected)
                        .unwrap_or(0) as usize;
                    on_progress(&label, (base + frac).min(100) as u8);
                })
                .await?;
            on_progress(&label, (((idx + 1) * 100) / total).min(100) as u8);
        }
        Ok(self.list_statuses())
    }

    /// Downloads every missing default lightweight model across all tasks.
    pub async fn ensure_all_defaults(&self) -> DomainResult<Vec<ModelInstallStatus>> {
        self.ensure_all_defaults_with_progress(|_, _| {}).await
    }

    /// Downloads every missing default model while emitting `(model_display_name, overall_percent)`.
    pub async fn ensure_all_defaults_with_progress<F>(
        &self,
        mut on_progress: F,
    ) -> DomainResult<Vec<ModelInstallStatus>>
    where
        F: FnMut(&str, u8),
    {
        let total = ModelType::ALL_DOWNLOADABLE.len().max(1);
        for (idx, task) in ModelType::ALL_DOWNLOADABLE.into_iter().enumerate() {
            let label = default_model_spec(task)
                .map(|s| s.display_name)
                .unwrap_or_else(|| format!("{task:?}"));
            let base = (idx * 100) / total;
            let span = (100 / total).max(1);
            let _ = self
                .ensure_model_with_progress(task, |done, expected| {
                    let frac = (done.min(expected) * (span as u64))
                        .checked_div(expected)
                        .unwrap_or(0) as usize;
                    on_progress(&label, (base + frac).min(100) as u8);
                })
                .await?;
            on_progress(&label, (((idx + 1) * 100) / total).min(100) as u8);
        }
        Ok(self.list_statuses())
    }

    /// Removes a downloaded model file from the local cache.
    pub fn delete_model(&self, task: ModelType) -> DomainResult<()> {
        if let Some(path) = self.model_path(task)
            && path.exists()
        {
            std::fs::remove_file(&path).map_err(|e| {
                DomainError::Storage(format!("failed to remove model {}: {e}", path.display()))
            })?;
        }
        Ok(())
    }

    /// Removes abandoned `.part` files from the models cache.
    ///
    /// A download is written to `<name>.<pid>.<seq>.part` and atomically renamed only after
    /// its digest verifies, so a crash or kill mid-download leaves the partial behind with
    /// nothing ever reading it again. The sweep deletes `.part` files whose mtime is older
    /// than `max_age`; anything newer — possibly a live download in another process sharing
    /// the cache dir — is left alone. Unreadable entries are skipped rather than failing the
    /// sweep: this is best-effort housekeeping.
    pub async fn cleanup_partial_downloads(
        &self,
        max_age: Duration,
    ) -> DomainResult<PartialDownloadSweep> {
        let mut sweep = PartialDownloadSweep::default();
        let mut read_dir = match tokio::fs::read_dir(&self.models_dir).await {
            Ok(rd) => rd,
            // No cache yet is not a failure; there is simply nothing to reclaim.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(sweep),
            Err(e) => {
                return Err(DomainError::Storage(format!(
                    "failed to read models dir {}: {e}",
                    self.models_dir.display()
                )));
            }
        };

        let now = std::time::SystemTime::now();
        while let Ok(Some(entry)) = read_dir.next_entry().await {
            let path = entry.path();
            let is_part = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.ends_with(".part"))
                .unwrap_or(false);
            if !is_part {
                continue;
            }
            sweep.remaining_files += 1;

            let Ok(meta) = entry.metadata().await else {
                continue;
            };
            // An unreadable or future-dated mtime means "leave it alone".
            let Ok(modified) = meta.modified() else {
                continue;
            };
            let Ok(age) = now.duration_since(modified) else {
                continue;
            };
            if age < max_age {
                continue;
            }

            let bytes = meta.len();
            if tokio::fs::remove_file(&path).await.is_err() {
                continue;
            }
            sweep.reclaimed_files += 1;
            sweep.reclaimed_bytes = sweep.reclaimed_bytes.saturating_add(bytes);
            sweep.remaining_files = sweep.remaining_files.saturating_sub(1);
        }
        Ok(sweep)
    }

    /// Newest `.part` file for `filename` that has been quiet for at least
    /// [`ADOPTABLE_PART_QUIET`] — i.e. abandoned by a crashed run rather than being
    /// written by a live download — so its bytes can seed an HTTP `Range` resume.
    /// Returns `None` when every candidate is fresh, unreadable, or empty.
    async fn newest_adoptable_part(&self, filename: &str) -> Option<PathBuf> {
        let prefix = format!("{filename}.");
        let mut read_dir = tokio::fs::read_dir(&self.models_dir).await.ok()?;
        let now = std::time::SystemTime::now();
        let mut best: Option<(PathBuf, std::time::SystemTime, u64)> = None;
        while let Ok(Some(entry)) = read_dir.next_entry().await {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with(&prefix) || !name.ends_with(".part") {
                continue;
            }
            let Ok(meta) = entry.metadata().await else {
                continue;
            };
            let Ok(modified) = meta.modified() else {
                continue;
            };
            // Quiet long enough to be abandoned; a future-dated mtime is not adoptable.
            let Ok(quiet_for) = now.duration_since(modified) else {
                continue;
            };
            if quiet_for < ADOPTABLE_PART_QUIET || meta.len() == 0 {
                continue;
            }
            let better = match &best {
                Some((_, best_modified, _)) => modified > *best_modified,
                None => true,
            };
            if better {
                best = Some((path, modified, meta.len()));
            }
        }
        best.map(|(path, _, _)| path)
    }

    async fn download_spec_with_progress<F>(
        &self,
        spec: &DefaultModelSpec,
        mut on_progress: F,
    ) -> DomainResult<PathBuf>
    where
        F: FnMut(u64, u64),
    {
        if !is_safe_download_url(&spec.download_url) {
            return Err(DomainError::Storage(format!(
                "refusing to download {} from unsafe URL: {}",
                spec.id, spec.download_url
            )));
        }

        tokio::fs::create_dir_all(&self.models_dir)
            .await
            .map_err(|e| {
                DomainError::Storage(format!(
                    "failed to create models dir {}: {e}",
                    self.models_dir.display()
                ))
            })?;

        // Refuse up front when the models volume cannot hold the download: a 4K-class
        // weight file started onto a nearly full disk dies mid-stream as an opaque write
        // error (or fills the volume for everything else). The check is best-effort —
        // an unreadable volume just lets the download itself decide.
        if let (Some(available), size_bytes) =
            (available_disk_bytes(&self.models_dir), spec.size_bytes)
            && available < required_download_bytes(size_bytes)
        {
            return Err(DomainError::Storage(format!(
                "not enough disk space to download model {}: needs about {} ({} file + {} headroom) but only {} is free in {}; free up space or point TINYCUT_MODELS_DIR at a roomier volume",
                spec.id,
                format_bytes_human(required_download_bytes(size_bytes)),
                format_bytes_human(size_bytes),
                format_bytes_human(DISK_SPACE_HEADROOM_BYTES),
                format_bytes_human(available),
                self.models_dir.display()
            )));
        }

        // Reclaim partial files orphaned by a crashed or killed run before allocating a
        // fresh one; best-effort, and never blocks the download on housekeeping.
        let _ = self.cleanup_partial_downloads(STALE_PART_MAX_AGE).await;

        // Adopt the newest abandoned `.part` for this model (from a run that crashed
        // before the sweep could reclaim it) so the download resumes instead of starting
        // over; the pinned digest still decides whether the adopted bytes are valid.
        let part_path = match self.newest_adoptable_part(&spec.filename).await {
            Some(path) => path,
            None => unique_part_path(&self.models_dir, &spec.filename),
        };

        let final_path = self.models_dir.join(&spec.filename);
        tracing::info!(
            model_id = %spec.id,
            url = %spec.download_url,
            dest = %final_path.display(),
            "downloading default lightweight model"
        );

        let mut attempts = 0usize;
        for attempt in 1..=DOWNLOAD_MAX_ATTEMPTS {
            attempts = attempt;
            // The same `.part` file is reused across attempts: a body cut mid-stream
            // keeps its bytes on disk and the next attempt resumes from them.
            match self
                .try_download_once(spec, &part_path, &mut on_progress)
                .await
            {
                Ok(path) => return Ok(path),
                Err(failure) => {
                    let message = failure.message().to_string();
                    if failure.is_transient() && attempt < DOWNLOAD_MAX_ATTEMPTS {
                        let backoff =
                            DOWNLOAD_RETRY_BASE_DELAY * 2u32.saturating_pow(attempt as u32 - 1);
                        tracing::warn!(
                            model_id = %spec.id,
                            attempt,
                            max_attempts = DOWNLOAD_MAX_ATTEMPTS,
                            error = %message,
                            "model download attempt failed; retrying"
                        );
                        tokio::time::sleep(backoff).await;
                        continue;
                    }
                    let attempts_note = if failure.is_transient() {
                        format!(" after {attempts} attempts")
                    } else {
                        String::new()
                    };
                    return Err(DomainError::Storage(format!(
                        "model download {} failed{attempts_note}: {message}",
                        spec.id
                    )));
                }
            }
        }
        Err(DomainError::Storage(format!(
            "model download {} failed after {attempts} attempts",
            spec.id
        )))
    }

    /// One attempt of [`ModelManager::download_spec_with_progress`]: fetch, stream into
    /// the `.part` file, verify the pinned digest, rename into place. When the `.part`
    /// file already holds bytes (an earlier attempt was cut mid-stream, or a crashed run
    /// left the file behind) the request carries `Range: bytes=<size>-` and the response
    /// is appended only if the server honors it with a matching `206`; a server that
    /// ignores the range answers `200` and the file is simply restarted from zero.
    ///
    /// A body cut mid-stream is transient and keeps the bytes received so far for the
    /// next attempt to resume; a deterministic refusal (4xx, wrong digest, unreadable
    /// file) removes the `.part` and gives up. The one exception is `416 Range Not
    /// Satisfiable`: it is the only answer *caused by our own Range header* — the adopted
    /// `.part` starts at or past the end of the peer's current file — so the stale partial
    /// is discarded and the attempt reported transient, letting the bounded retry loop
    /// restart from zero instead of re-adopting the rejected file forever.
    async fn try_download_once<F>(
        &self,
        spec: &DefaultModelSpec,
        part_path: &Path,
        on_progress: &mut F,
    ) -> Result<PathBuf, DownloadFailure>
    where
        F: FnMut(u64, u64),
    {
        let final_path = self.models_dir.join(&spec.filename);

        // A `.part` already at or beyond the catalogued size can never complete the
        // download; drop it so the attempt starts clean.
        let existing_part_len = tokio::fs::metadata(part_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        if spec.size_bytes > 0 && existing_part_len >= spec.size_bytes {
            let _ = tokio::fs::remove_file(part_path).await;
        }
        let existing_part_len = tokio::fs::metadata(part_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);

        let mut request = self.client.get(spec.download_url.trim());
        if existing_part_len > 0 {
            request = request.header(
                reqwest::header::RANGE,
                format!("bytes={existing_part_len}-"),
            );
        }
        let response = request.send().await.map_err(|e| {
            DownloadFailure::Transient(format!("failed to request {}: {e}", spec.download_url))
        })?;

        let status = response.status();
        if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && existing_part_len > 0 {
            // The server is refusing the exact resume *we* asked for: the adopted `.part`
            // begins at or past the end of the peer's current file (a run that crashed
            // after the body completed but before the rename, or a server-side artifact
            // replaced by a smaller one underneath a stale catalog size). 416 is not a
            // verdict on the download — a request from byte zero succeeds where the resume
            // cannot — so the partial is deleted and the attempt reported transient. Left
            // as a generic fatal 4xx this deadlocked every later attempt instead: the stale
            // part was re-adopted on each retry, re-sent the same unsatisfiable range, and
            // failed the same way until the user found the hidden `.part` by hand.
            let _ = tokio::fs::remove_file(part_path).await;
            return Err(DownloadFailure::Transient(format!(
                "server rejected the resume range for {} (HTTP 416): the partial on disk no longer matches the file being served; discarding it and restarting from zero",
                spec.id
            )));
        }
        if !status.is_success() {
            // A server saying "not now" (429) or "I broke" (5xx) is worth retrying; any
            // other 4xx is a deterministic refusal.
            let failure = DownloadFailure::Transient(format!(
                "model download {} returned HTTP {status}",
                spec.id
            ));
            return if status.as_u16() == 429 || status.is_server_error() {
                Err(failure)
            } else {
                Err(DownloadFailure::Fatal(failure.message().to_string()))
            };
        }

        // Resume negotiation: appending is only safe when the server honored the range
        // and confirms it starts exactly where our bytes end.
        let resume_from = if existing_part_len == 0 {
            0
        } else if status == reqwest::StatusCode::PARTIAL_CONTENT
            && content_range_start(response.headers())
                .is_some_and(|start| start == existing_part_len)
        {
            existing_part_len
        } else {
            // The peer ignored the range (200) or resumed at the wrong offset: its body
            // is either the whole file (restart in place) or unusable (transient retry).
            if status == reqwest::StatusCode::PARTIAL_CONTENT {
                let _ = tokio::fs::remove_file(part_path).await;
                return Err(DownloadFailure::Transient(format!(
                    "server resumed {} from an unexpected offset",
                    spec.id
                )));
            }
            let _ = tokio::fs::remove_file(part_path).await;
            0
        };

        let expected_bytes = match response.content_length() {
            Some(len) => resume_from.saturating_add(len),
            None => spec.size_bytes.max(resume_from),
        };

        let mut file = if resume_from > 0 {
            tokio::fs::OpenOptions::new()
                .write(true)
                .append(true)
                .open(part_path)
                .await
        } else {
            tokio::fs::File::create(part_path).await
        }
        .map_err(|e| {
            DownloadFailure::Fatal(format!(
                "failed to create temp file {}: {e}",
                part_path.display()
            ))
        })?;

        // The digest covers the whole file, so a resumed download hashes the bytes it
        // adopted before the new ones arrive.
        let mut hasher = Sha256::new();
        if resume_from > 0 {
            let mut prefix = tokio::fs::File::open(part_path).await.map_err(|e| {
                let _ = std::fs::remove_file(part_path);
                DownloadFailure::Transient(format!(
                    "failed to re-read {}: {e}",
                    part_path.display()
                ))
            })?;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                use tokio::io::AsyncReadExt;
                let read = prefix.read(&mut buf).await.map_err(|e| {
                    DownloadFailure::Transient(format!(
                        "failed to re-read {} for digest: {e}",
                        part_path.display()
                    ))
                })?;
                if read == 0 {
                    break;
                }
                hasher.update(&buf[..read]);
            }
        }
        on_progress(resume_from, expected_bytes);

        let mut total_bytes: u64 = resume_from;
        let mut last_pct: u8 = 0;
        let mut stream = response.bytes_stream();

        while let Some(chunk) = stream.next().await {
            let bytes = match chunk {
                Ok(b) => b,
                Err(e) => {
                    // A body cut mid-stream is the canonical transient failure: the
                    // bytes received so far stay on disk for the retry's range resume.
                    drop(file);
                    return Err(DownloadFailure::Transient(format!(
                        "download stream error for {}: {e}",
                        spec.id
                    )));
                }
            };
            hasher.update(&bytes);
            if let Err(e) = file.write_all(&bytes).await {
                drop(file);
                let _ = tokio::fs::remove_file(part_path).await;
                return Err(DownloadFailure::Fatal(format!(
                    "failed writing {}: {e}",
                    part_path.display()
                )));
            }
            total_bytes += bytes.len() as u64;
            if let Some(pct_u64) =
                (total_bytes.min(expected_bytes) * 100).checked_div(expected_bytes)
            {
                let pct = pct_u64 as u8;
                if pct > last_pct {
                    last_pct = pct;
                    on_progress(total_bytes, expected_bytes);
                }
            }
        }
        if let Err(e) = file.flush().await {
            drop(file);
            let _ = tokio::fs::remove_file(part_path).await;
            return Err(DownloadFailure::Fatal(format!(
                "failed flushing model file: {e}"
            )));
        }
        drop(file);
        on_progress(total_bytes, expected_bytes.max(total_bytes));

        if total_bytes < 1024 {
            let _ = tokio::fs::remove_file(part_path).await;
            return Err(DownloadFailure::Fatal(format!(
                "downloaded file for {} is unexpectedly small ({total_bytes} bytes)",
                spec.id
            )));
        }

        let expected_sha = spec.sha256.trim();
        if !expected_sha.is_empty() {
            let digest = format!("{:x}", hasher.finalize());
            if !digest.eq_ignore_ascii_case(expected_sha) {
                // The peer served different bytes than the manifest pins; repeating the
                // request would only hash the same wrong content again.
                let _ = tokio::fs::remove_file(part_path).await;
                return Err(DownloadFailure::Fatal(format!(
                    "SHA-256 mismatch for {}: expected {}, got {}",
                    spec.id, expected_sha, digest
                )));
            }
        }

        if let Err(e) = tokio::fs::rename(part_path, &final_path).await {
            let _ = tokio::fs::remove_file(part_path).await;
            return Err(DownloadFailure::Fatal(format!(
                "failed to move {} into {}: {e}",
                part_path.display(),
                final_path.display()
            )));
        }

        Ok(final_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_catalog_covers_all_downloadable_tasks() {
        let dir = std::env::temp_dir().join(format!("tinycut_hub_test_{}", std::process::id()));
        let mgr = ModelManager::with_dir(&dir);
        let statuses = mgr.list_statuses();
        assert_eq!(statuses.len(), ModelType::ALL_DOWNLOADABLE.len());
        for st in &statuses {
            assert!(!st.spec.download_url.is_empty());
            assert!(
                st.spec.license == "MIT" || st.spec.license == "Apache-2.0",
                "model {} must use MIT or Apache-2.0",
                st.spec.id
            );
            assert!(!st.installed);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_installed_model_when_file_present() {
        let dir =
            std::env::temp_dir().join(format!("tinycut_hub_installed_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mgr = ModelManager::with_dir(&dir);
        let target = mgr.model_path(ModelType::FaceDetector).unwrap();
        std::fs::write(&target, vec![0u8; 2048]).unwrap();

        assert_eq!(
            mgr.resolve_if_installed(ModelType::FaceDetector),
            Some(target)
        );
        let st = mgr.status_for(ModelType::FaceDetector).unwrap();
        assert!(st.installed);
        assert_eq!(st.bytes_on_disk, 2048);

        mgr.delete_model(ModelType::FaceDetector).unwrap();
        assert!(mgr.resolve_if_installed(ModelType::FaceDetector).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tinycut_hub_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_model_file(dir: &Path, spec: &DefaultModelSpec, bytes: &[u8]) -> PathBuf {
        let path = dir.join(&spec.filename);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn integrity_sweep_reports_missing_verified_corrupt_and_unpinned() {
        let dir = temp_dir("integrity");
        let mgr = ModelManager::with_dir(&dir);
        let spec = default_model_spec(ModelType::FaceDetector).unwrap();

        // Nothing on disk yet.
        let report = mgr.integrity_for(ModelType::FaceDetector).unwrap();
        assert_eq!(report.state, ModelIntegrityState::Missing);
        assert_eq!(report.bytes_on_disk, 0);
        assert!(report.actual_sha256.is_none());

        // A file whose digest matches the pinned one is verified.
        let payload = vec![0x5A_u8; 4096];
        let matching = spec.clone();
        let matching_sha = format!("{:x}", Sha256::digest(&payload));
        let mut pinned = matching.clone();
        pinned.sha256 = matching_sha.clone();
        write_model_file(&dir, &pinned, &payload);
        let report = mgr.integrity_for_spec(&pinned);
        assert_eq!(report.state, ModelIntegrityState::Verified);
        assert_eq!(report.actual_sha256.as_deref(), Some(matching_sha.as_str()));
        assert_eq!(report.bytes_on_disk, payload.len() as u64);

        // A truncated / bit-rotted file with the same name is corrupt, and the report carries
        // both digests so the user can see the cache really diverged from the catalog.
        let mut drifted = matching.clone();
        drifted.sha256 = "0".repeat(64);
        write_model_file(&dir, &drifted, &payload);
        let report = mgr.integrity_for_spec(&drifted);
        assert_eq!(report.state, ModelIntegrityState::Corrupted);
        assert_eq!(
            report.expected_sha256.as_deref(),
            Some("0000000000000000000000000000000000000000000000000000000000000000")
        );
        assert_eq!(
            report.actual_sha256.as_deref(),
            Some(format!("{:x}", Sha256::digest(&payload)).as_str())
        );

        // A catalog entry with no pinned digest cannot be checked, and says so.
        let mut unpinned = matching.clone();
        unpinned.sha256 = "   ".into();
        let report = mgr.integrity_for_spec(&unpinned);
        assert_eq!(report.state, ModelIntegrityState::Unpinned);
        assert!(report.expected_sha256.is_none());
        assert_eq!(report.bytes_on_disk, payload.len() as u64);

        // Stub files below the "installed" floor still count as missing, not verified.
        let mut tiny_spec = spec.clone();
        tiny_spec.sha256 = format!("{:x}", Sha256::digest([1u8, 2, 3]));
        write_model_file(&dir, &tiny_spec, &[1u8, 2, 3]);
        assert_eq!(
            mgr.integrity_for_spec(&tiny_spec).state,
            ModelIntegrityState::Missing
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_all_covers_every_catalogued_model_exactly_once() {
        let dir = temp_dir("verify_all");
        let mgr = ModelManager::with_dir(&dir);
        let reports = mgr.verify_all();
        assert_eq!(reports.len(), ModelType::ALL_DOWNLOADABLE.len());
        assert!(
            reports
                .iter()
                .all(|r| r.state == ModelIntegrityState::Missing)
        );

        // Corrupting one cached file flags only that row.
        let corrupt_spec = default_model_spec(ModelType::Vad).unwrap();
        write_model_file(&dir, &corrupt_spec, &vec![9u8; 2048]);
        let reports = mgr.verify_all();
        let corrupt = reports
            .iter()
            .find(|r| r.task == ModelType::Vad)
            .expect("VAD report");
        assert_eq!(corrupt.state, ModelIntegrityState::Corrupted);
        assert_eq!(corrupt.display_name, corrupt_spec.display_name);
        assert_eq!(
            reports
                .iter()
                .filter(|r| r.state == ModelIntegrityState::Corrupted)
                .count(),
            1
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_install_check_only_flags_digest_mismatches() {
        let dir = temp_dir("stale");
        let payload = b"silero-vad-like weights".to_vec();
        let path = write_model_file(&dir, &empty_spec("silero_vad.onnx"), &payload);
        let digest = format!("{:x}", Sha256::digest(&payload));

        assert!(
            !installed_file_is_stale(&path, ""),
            "an unpinned catalog entry must never force a re-download"
        );
        assert!(
            !installed_file_is_stale(&path, &format!("  {}  ", digest.to_uppercase())),
            "a matching digest (any case / padded) must be trusted"
        );
        assert!(
            installed_file_is_stale(&path, &"f".repeat(64)),
            "a truncated or bit-rotted file must be re-downloaded"
        );
        assert!(
            !installed_file_is_stale(&dir.join("absent.onnx"), &digest),
            "a missing file is handled by resolve_if_installed, not the stale check"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The sweep has to judge a cached file by the digest the *downloader* would honour: the
    /// built-in pin, or the cached OTA manifest's override once one exists.
    #[test]
    fn integrity_sweep_follows_cached_manifest_pins() {
        use tinycut_core_domain::{DeviceTier, ModelArtifact};

        let dir = temp_dir("manifest_pins");
        let mgr = ModelManager::with_dir(&dir);
        let payload = vec![0x7E_u8; 4096];
        write_model_file(
            &dir,
            &default_model_spec(ModelType::FaceDetector).unwrap(),
            &payload,
        );

        // No cached manifest: the built-in catalog decides.
        let builtin_state = mgr.integrity_for(ModelType::FaceDetector).unwrap().state;

        // A cached manifest pinning the bytes actually on disk makes the same file verified.
        let manifest = ModelManifest {
            generated_at_unix: 1_700_000_900,
            models: vec![ModelArtifact {
                model_type: ModelType::FaceDetector,
                tier: DeviceTier::Mobile,
                version: "yunet-2026ota".into(),
                download_url: "https://example.com/weights/yunet.onnx".into(),
                sha256: format!("{:x}", Sha256::digest(&payload)),
                size_bytes: payload.len() as u64,
            }],
        };
        std::fs::write(
            mgr.cached_manifest_path(),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert_eq!(
            mgr.verify_all()
                .iter()
                .find(|r| r.task == ModelType::FaceDetector)
                .expect("FaceDetector report")
                .state,
            ModelIntegrityState::Verified,
            "the sweep must agree with the digest the downloader honours"
        );

        // ...and a manifest pinning different bytes flips it back to corrupt.
        let mut drifted = manifest.clone();
        drifted.models[0].sha256 = "0".repeat(64);
        std::fs::write(
            mgr.cached_manifest_path(),
            serde_json::to_vec(&drifted).unwrap(),
        )
        .unwrap();
        assert_eq!(
            mgr.verify_all()
                .iter()
                .find(|r| r.task == ModelType::FaceDetector)
                .expect("FaceDetector report")
                .state,
            ModelIntegrityState::Corrupted
        );

        // Sanity: the built-in verdict was not already `Verified` by accident.
        assert_ne!(builtin_state, ModelIntegrityState::Verified);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_reports_follow_cached_manifest_overrides() {
        use tinycut_core_domain::ModelArtifact;

        let dir = temp_dir("status_manifest");
        let mgr = ModelManager::with_dir(&dir);
        let asr_spec = default_model_spec(ModelType::Asr).expect("built-in ASR spec");
        let payload = vec![0x5A_u8; 4096];
        write_model_file(&dir, &asr_spec, &payload);

        // No cached manifest: the built-in catalog drives the status rows.
        let builtin = mgr.status_for(ModelType::Asr).expect("ASR status");
        assert!(builtin.installed);
        assert_eq!(builtin.spec.id, asr_spec.id);
        assert_eq!(builtin.spec.sha256, asr_spec.sha256);

        let promoted_sha = format!("{:x}", Sha256::digest(&payload));
        let manifest = ModelManifest {
            generated_at_unix: 1_700_000_900,
            models: vec![ModelArtifact {
                model_type: ModelType::Asr,
                tier: asr_spec.tier,
                version: "whisper-base-ota".into(),
                download_url: "https://models.tinycut.app/asr/ota.bin".into(),
                sha256: promoted_sha.clone(),
                size_bytes: payload.len() as u64,
            }],
        };
        std::fs::write(
            mgr.cached_manifest_path(),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        // The status row must surface the promoted spec — the same one the download and
        // integrity paths honour — instead of the built-in pins the cache no longer matches.
        let merged = mgr.status_for(ModelType::Asr).expect("ASR status");
        assert_eq!(merged.spec.id, "whisper-base-ota", "the promoted version surfaces");
        assert_eq!(merged.spec.download_url, manifest.models[0].download_url);
        assert_eq!(merged.spec.sha256, promoted_sha);
        assert_eq!(merged.spec.size_bytes, payload.len() as u64);
        assert!(merged.installed);
        assert_eq!(
            merged.bytes_on_disk,
            builtin.bytes_on_disk,
            "the on-disk byte count does not depend on the manifest"
        );

        // `list_statuses` agrees with `status_for`, and the integrity sweep agrees with both:
        // the cache the status row reports installed must verify against the same pin.
        let listed = mgr.list_statuses();
        let listed_asr = listed
            .iter()
            .find(|s| s.spec.task == ModelType::Asr)
            .expect("ASR row");
        assert_eq!(listed_asr.spec.id, "whisper-base-ota");
        assert_eq!(
            mgr.verify_all()
                .iter()
                .find(|r| r.task == ModelType::Asr)
                .expect("ASR integrity row")
                .state,
            ModelIntegrityState::Verified
        );

        // Untouched slots keep their built-in pinning.
        let vad = listed
            .iter()
            .find(|s| s.spec.task == ModelType::Vad)
            .expect("VAD row");
        let builtin_vad = default_model_spec(ModelType::Vad).expect("built-in VAD spec");
        assert_eq!(vad.spec.id, builtin_vad.id);
        assert_eq!(vad.spec.sha256, builtin_vad.sha256);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ensure_model_honours_cached_manifest_digest() {
        use tinycut_core_domain::ModelArtifact;

        let dir = temp_dir("ensure_manifest");
        let mgr = ModelManager::with_dir(&dir);
        let spec = default_model_spec(ModelType::FaceDetector).expect("built-in spec");
        let payload = vec![0x3C_u8; 4096];
        write_model_file(&dir, &spec, &payload);
        let installed_path = dir.join(&spec.filename);

        // A URL that refuses connections: any download attempt fails fast, so an `Ok`
        // return from `ensure_model` itself proves the digest check short-circuited.
        let dead_url = "http://127.0.0.1:9/never.bin".to_string();
        let manifest = ModelManifest {
            generated_at_unix: 1_700_000_900,
            models: vec![ModelArtifact {
                model_type: ModelType::FaceDetector,
                tier: spec.tier,
                version: "yunet-ota".into(),
                download_url: dead_url.clone(),
                sha256: format!("{:x}", Sha256::digest(&payload)),
                size_bytes: payload.len() as u64,
            }],
        };
        std::fs::write(
            mgr.cached_manifest_path(),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        // A cache matching the manifest pin is current even though the built-in pin differs:
        // before this fix `ensure_model` re-downloaded the built-in weights over it.
        let path = mgr
            .ensure_model(ModelType::FaceDetector)
            .await
            .expect("the cache is manifest-fresh");
        assert_eq!(path, installed_path);

        // A drifted manifest pin the on-disk bytes do not satisfy must not pass: `ensure`
        // attempts the download and surfaces the failure instead of trusting the cache.
        let mut drifted = manifest;
        drifted.models[0].sha256 = "0".repeat(64);
        std::fs::write(
            mgr.cached_manifest_path(),
            serde_json::to_vec(&drifted).unwrap(),
        )
        .unwrap();
        let err = mgr
            .ensure_model(ModelType::FaceDetector)
            .await
            .expect_err("the drifted pin forces a download that cannot succeed");
        assert!(
            err.to_string().contains("127.0.0.1:9"),
            "the failure must name the manifest URL it tried: {err}"
        );
        // The cache is untouched: the failed download never renamed anything over it.
        assert_eq!(
            std::fs::read(&installed_path).unwrap(),
            payload,
            "a failed repair must not clobber the existing cache"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn empty_spec(filename: &str) -> DefaultModelSpec {
        use tinycut_core_domain::DeviceTier;
        DefaultModelSpec {
            task: ModelType::Vad,
            id: "test".into(),
            display_name: "Test".into(),
            task_label: "Test".into(),
            filename: filename.into(),
            runtime: "ort (ONNX)".into(),
            license: "MIT".into(),
            download_url: "https://example.invalid/model.onnx".into(),
            sha256: String::new(),
            size_bytes: 0,
            tier: DeviceTier::Mobile,
        }
    }

    #[test]
    fn merge_manifest_empty_override_never_clobbers_builtin_pinning() {
        use tinycut_core_domain::{DeviceTier, ModelArtifact, ModelManifest};

        let builtin = ModelManager::merge_manifest_specs(&ModelManifest {
            generated_at_unix: 0,
            models: vec![],
        })
        .into_iter()
        .find(|s| s.task == ModelType::FaceDetector)
        .expect("built-in FaceDetector spec");
        let builtin_sha = builtin.sha256.clone();
        let builtin_url = builtin.download_url.clone();
        assert!(
            !builtin_sha.is_empty(),
            "built-in specs pin a SHA-256 digest"
        );

        // An OTA artifact that omits sha256 / download_url but bumps the version
        // must keep the built-in digest and URL instead of disabling verification.
        let sparse = ModelManager::merge_manifest_specs(&ModelManifest {
            generated_at_unix: 1,
            models: vec![ModelArtifact {
                model_type: ModelType::FaceDetector,
                tier: DeviceTier::Mobile,
                version: "yunet-sparse".into(),
                download_url: "   ".into(),
                sha256: String::new(),
                size_bytes: 0,
            }],
        })
        .into_iter()
        .find(|s| s.task == ModelType::FaceDetector)
        .unwrap();
        assert_eq!(sparse.id, "yunet-sparse");
        assert_eq!(
            sparse.sha256, builtin_sha,
            "empty override must not clear the pinned digest"
        );
        assert_eq!(
            sparse.download_url, builtin_url,
            "blank override must not clear the URL"
        );
        assert_eq!(sparse.size_bytes, builtin.size_bytes);

        // A whitespace-padded digest override is still applied, trimmed.
        let padded = ModelManager::merge_manifest_specs(&ModelManifest {
            generated_at_unix: 1,
            models: vec![ModelArtifact {
                model_type: ModelType::FaceDetector,
                tier: DeviceTier::Mobile,
                version: String::new(),
                download_url: String::new(),
                sha256: format!("  {builtin_sha}  "),
                size_bytes: 4096,
            }],
        })
        .into_iter()
        .find(|s| s.task == ModelType::FaceDetector)
        .unwrap();
        assert_eq!(padded.sha256, builtin_sha.trim());
        assert_eq!(
            padded.id, builtin.id,
            "empty version override keeps the built-in id"
        );
        assert_eq!(padded.size_bytes, 4096);
    }

    /// The client half of the served catalog: a manifest a backend built with
    /// `tinycut_core_domain::merge_model_releases` — the pinned default catalog with an operator's
    /// promoted release merged in — must actually change what this client downloads.
    ///
    /// This is the assertion that ties the two sides together. `merge_manifest_specs` matches a
    /// slot to the *first* artifact carrying its `model_type`, so a backend that appended the
    /// promoted release behind the built-in entry would report a live promotion while every device
    /// kept downloading the built-in weights.
    #[test]
    fn a_promoted_release_in_a_served_manifest_reaches_the_downloaded_spec() {
        use tinycut_core_domain::{
            DeviceTier, ModelArtifact, ModelReleaseTask, merge_model_releases,
        };

        // The catalog every open client build pins, which is what a backend starts from.
        let base = tinycut_core_domain::default_model_manifest(1_765_411_200);
        let builtin_asr = base
            .models
            .iter()
            .find(|artifact| artifact.model_type == ModelType::Asr)
            .expect("the pinned catalog carries an ASR slot")
            .clone();
        assert_ne!(builtin_asr.version, "whisper-large-v3-q5_1");

        // A promoted release, mapped through the published registry vocabulary rather than by hand:
        // the registry calls this task `asr` and the slot it fills is `ModelType::Asr`.
        let promoted = ModelArtifact {
            model_type: ModelReleaseTask::Asr.catalog_slot(),
            // The registry's tier says who the weights are for, so the catalog's tier wins.
            tier: DeviceTier::Desktop,
            version: "whisper-large-v3-q5_1".into(),
            download_url: "https://models.tinycut.app/asr/1.4.0/model.bin".into(),
            sha256: "ab71830b10d8c793e21e716ff2e1dcd0fb47af0f7b16305b3b17197fe15e55bc".into(),
            // The registry stores no blob size; a zero must not erase the pinned estimate.
            size_bytes: 0,
        };

        let served = merge_model_releases(&base, std::slice::from_ref(&promoted));
        let specs = ModelManager::merge_manifest_specs(&served);
        let asr = specs
            .iter()
            .find(|spec| spec.task == ModelType::Asr)
            .expect("the ASR slot survives the merge");
        assert_eq!(
            asr.id, "whisper-large-v3-q5_1",
            "the promotion renamed the spec"
        );
        assert_eq!(asr.download_url, promoted.download_url);
        assert_eq!(
            asr.sha256, promoted.sha256,
            "the pinned digest is what gets verified"
        );
        assert_eq!(
            asr.size_bytes, builtin_asr.size_bytes,
            "a release carrying no blob size keeps the catalog's estimate"
        );
        assert_eq!(
            asr.tier, builtin_asr.tier,
            "a promotion must not move a slot between device classes"
        );

        // Every other slot is untouched, so one promotion cannot disturb the rest of the catalog.
        for spec in &specs {
            if spec.task == ModelType::Asr {
                continue;
            }
            let builtin = tinycut_core_domain::default_model_spec(spec.task)
                .unwrap_or_else(|| panic!("built-in spec for {:?}", spec.task));
            assert_eq!(
                spec.download_url, builtin.download_url,
                "{:?} drifted",
                spec.task
            );
            assert_eq!(spec.sha256, builtin.sha256, "{:?} drifted", spec.task);
            assert_eq!(spec.id, builtin.id, "{:?} drifted", spec.task);
        }
    }

    /// The client half of the catalog tier rule: a manifest that never went through
    /// `merge_model_releases` — a self-hosted backend serving the raw registry shape, a
    /// hand-written `manifest.json`, or a tampered cache file — must not be able to move a slot
    /// between device classes. Artifact-safety validation only checks URL and digest shape, so
    /// this merge is the gate that enforces "the device tier always comes from the catalog".
    #[test]
    fn a_served_manifest_cannot_move_a_slot_between_device_classes() {
        use tinycut_core_domain::{DeviceTier, ModelArtifact};

        let builtin = tinycut_core_domain::default_model_spec(ModelType::FaceDetector)
            .expect("the pinned catalog carries a face-detector slot");
        assert_eq!(builtin.tier, DeviceTier::Mobile);

        // Built without `merge_model_releases`: same slot, valid overrides, but the artifact
        // claims the other device class.
        let tier_flipping = ModelManifest {
            generated_at_unix: 1,
            models: vec![ModelArtifact {
                model_type: ModelType::FaceDetector,
                tier: DeviceTier::Desktop,
                version: "yunet-2024".into(),
                download_url: "https://models.tinycut.app/face/2024/yunet.onnx".into(),
                sha256: "a".repeat(64),
                size_bytes: 1234,
            }],
        };
        // The manifest passes the published artifact-safety rule — only the merge can refuse it.
        ModelManager::validate_manifest(&tier_flipping)
            .expect("a valid https URL and a well-formed digest pass artifact safety");

        let specs = ModelManager::merge_manifest_specs(&tier_flipping);
        let face = specs
            .iter()
            .find(|spec| spec.task == ModelType::FaceDetector)
            .expect("the face-detector slot survives the merge");
        assert_eq!(
            face.tier, builtin.tier,
            "the catalog tier is the only tier the client honors"
        );
        // The other overrides still land — the rule is about the tier, not about refusing the
        // whole manifest.
        assert_eq!(face.id, "yunet-2024");
        assert_eq!(
            face.download_url,
            "https://models.tinycut.app/face/2024/yunet.onnx"
        );
        assert_eq!(face.size_bytes, 1234);
    }

    #[tokio::test]
    async fn ota_manifest_fetch_cache_and_sha256_verification() {
        use tinycut_core_domain::{DeviceTier, ModelArtifact};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let payload = vec![0xAB_u8; 2048];
        let good_sha = format!("{:x}", Sha256::digest(&payload));
        let bad_sha = "0".repeat(64);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let manifest_url = format!("http://{addr}/v1/models/manifest");
        let model_url = format!("http://{addr}/weights/yunet.onnx");

        let remote_manifest = ModelManifest {
            generated_at_unix: 1_700_000_123,
            models: vec![ModelArtifact {
                model_type: ModelType::FaceDetector,
                tier: DeviceTier::Mobile,
                version: "yunet-2026ota".into(),
                download_url: model_url.clone(),
                sha256: good_sha.clone(),
                size_bytes: payload.len() as u64,
            }],
        };
        let manifest_json = serde_json::to_vec(&remote_manifest).unwrap();
        let payload_for_server = payload.clone();

        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap();
                let req = String::from_utf8_lossy(&req_buf[..n]);
                if req.starts_with("GET /v1/models/manifest ") {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        manifest_json.len()
                    );
                    sock.write_all(header.as_bytes()).await.unwrap();
                    sock.write_all(&manifest_json).await.unwrap();
                } else {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload_for_server.len()
                    );
                    sock.write_all(header.as_bytes()).await.unwrap();
                    sock.write_all(&payload_for_server).await.unwrap();
                }
            }
        });

        let dir = std::env::temp_dir().join(format!(
            "tinycut_hub_ota_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mgr = ModelManager::with_dir(&dir);

        // 1. Fetch and cache manifest
        let fetched = mgr.fetch_remote_manifest(&manifest_url).await.unwrap();
        assert_eq!(fetched.generated_at_unix, 1_700_000_123);
        let cached = mgr
            .load_cached_manifest()
            .expect("manifest should be cached");
        assert_eq!(cached.models[0].version, "yunet-2026ota");

        // 2. Bad SHA-256 must fail and leave no installed file
        let mut bad_manifest = fetched.clone();
        bad_manifest.models[0].sha256 = bad_sha;
        let err = mgr
            .ensure_model_from_manifest_with_progress(
                ModelType::FaceDetector,
                &bad_manifest,
                |_, _| {},
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"));
        assert!(mgr.resolve_if_installed(ModelType::FaceDetector).is_none());

        // 3. Valid SHA-256 downloads and installs cleanly
        let installed_path = mgr
            .ensure_model_from_manifest_with_progress(ModelType::FaceDetector, &fetched, |_, _| {})
            .await
            .unwrap();
        assert!(installed_path.is_file());
        assert_eq!(std::fs::read(&installed_path).unwrap(), payload);

        // 4. Unsafe non-HTTPS / spoofed loopback URLs are rejected by manifest validator
        for bad_url in [
            "http://evil.example.com/model.onnx",
            "http://localhost.evil.com/model.onnx",
            "http://127.0.0.1.nip.io/model.onnx",
            "http://localhost@evil.com/model.onnx",
            "file:///etc/passwd",
        ] {
            let mut unsafe_manifest = fetched.clone();
            unsafe_manifest.models[0].download_url = bad_url.into();
            assert!(
                ModelManager::validate_manifest(&unsafe_manifest).is_err(),
                "expected URL {bad_url} to be rejected"
            );
        }

        // 5. Existing stale file on disk MUST be replaced when OTA manifest SHA-256 differs
        let stale_payload = vec![0x11_u8; 2048];
        std::fs::write(&installed_path, &stale_payload).unwrap();
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let payload2 = vec![0xCD_u8; 2048];
        let sha2 = format!("  {:x}\n", Sha256::digest(&payload2));
        let payload2_server = payload2.clone();
        let server2 = tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = sock.read(&mut req_buf).await.unwrap();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload2_server.len()
            );
            sock.write_all(header.as_bytes()).await.unwrap();
            sock.write_all(&payload2_server).await.unwrap();
        });
        let mut updated_manifest = fetched;
        updated_manifest.models[0].download_url = format!("http://{addr2}/weights/yunet_v2.onnx");
        updated_manifest.models[0].sha256 = sha2;
        let updated_path = mgr
            .ensure_model_from_manifest_with_progress(
                ModelType::FaceDetector,
                &updated_manifest,
                |_, _| {},
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read(&updated_path).unwrap(), payload2);
        server2.await.unwrap();

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ota_manifest_fetch_refuses_oversized_bodies() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let dir = std::env::temp_dir().join(format!(
            "tinycut_hub_manifest_cap_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mgr = ModelManager::with_dir(&dir);

        // 1. A Content-Length over the cap is refused before any body byte is read.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/v1/models/manifest");
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = sock.read(&mut req_buf).await.unwrap();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_MANIFEST_BYTES as u64 + 1
            );
            let _ = sock.write_all(header.as_bytes()).await;
            // The body is never written: the client must refuse on the announced length alone.
        });
        let err = mgr.fetch_remote_manifest(&url).await.unwrap_err();
        assert!(
            err.to_string().contains("byte cap"),
            "expected an over-cap refusal, got: {err}"
        );
        server.await.unwrap();

        // 2. A body that grows past the cap mid-stream (no Content-Length) aborts the read
        // instead of buffering the whole runaway response.
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let url2 = format!("http://{addr2}/v1/models/manifest");
        let server2 = tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = sock.read(&mut req_buf).await.unwrap();
            // Chunked-free: no Content-Length, so the client must count bytes as they stream.
            let header =
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n";
            let _ = sock.write_all(header.as_bytes()).await;
            let chunk = vec![b' '; 64 * 1024];
            let mut written = 0usize;
            while written <= MAX_MANIFEST_BYTES {
                if sock.write_all(&chunk).await.is_err() {
                    break;
                }
                written += chunk.len();
            }
        });
        let err = mgr.fetch_remote_manifest(&url2).await.unwrap_err();
        assert!(
            err.to_string().contains("byte cap"),
            "expected a mid-stream cap refusal, got: {err}"
        );
        server2.await.unwrap();

        // 3. Nothing was cached from either refusal.
        assert!(mgr.load_cached_manifest().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn loopback_spec(url: String) -> DefaultModelSpec {
        DefaultModelSpec {
            task: ModelType::Vad,
            id: "loopback-test".into(),
            display_name: "Loopback Test".into(),
            task_label: "Test".into(),
            filename: "loopback-test.onnx".into(),
            runtime: "ort (ONNX)".into(),
            license: "MIT".into(),
            download_url: url,
            sha256: String::new(),
            size_bytes: 0,
            tier: tinycut_core_domain::DeviceTier::Mobile,
        }
    }

    #[tokio::test]
    async fn download_retries_transient_server_failures_then_succeeds() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let payload = vec![0x7E_u8; 2048];
        let payload_server = payload.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = std::sync::Arc::new(AtomicUsize::new(0));
        let requests_server = requests.clone();

        // Two 503s, then the payload: the download must succeed on its third attempt.
        let server = tokio::spawn(async move {
            for expected_status in [503_u16, 503, 200] {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await.unwrap();
                requests_server.fetch_add(1, Ordering::SeqCst);
                if expected_status == 200 {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload_server.len()
                    );
                    sock.write_all(header.as_bytes()).await.unwrap();
                    sock.write_all(&payload_server).await.unwrap();
                } else {
                    let header = format!(
                        "HTTP/1.1 {expected_status} Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                }
            }
        });

        let dir = temp_dir("retry_ok");
        // An orphaned `.part` file from an older run must be reclaimed by the sweep that
        // runs at download start.
        let orphan = dir.join("loopback-test.onnx.999.0.part");
        std::fs::write(&orphan, vec![0u8; 4096]).unwrap();
        let stale_time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .saturating_sub(24 * 60 * 60);
        std::fs::File::open(&orphan)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(stale_time))
            .unwrap();

        let mgr = ModelManager::with_dir(&dir);
        let spec = loopback_spec(format!("http://{addr}/weights/test.onnx"));
        let installed = mgr
            .download_spec_with_progress(&spec, |_, _| {})
            .await
            .unwrap();

        assert_eq!(std::fs::read(&installed).unwrap(), payload);
        assert_eq!(
            requests.load(Ordering::SeqCst),
            3,
            "exactly two retries then success"
        );
        assert!(!orphan.exists(), "stale .part file must be reclaimed");

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn download_gives_up_after_bounded_attempts() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncReadExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = std::sync::Arc::new(AtomicUsize::new(0));
        let requests_server = requests.clone();

        // The peer never recovers: the download must stop after DOWNLOAD_MAX_ATTEMPTS.
        let server = tokio::spawn(async move {
            for _ in 0..DOWNLOAD_MAX_ATTEMPTS {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await.unwrap();
                requests_server.fetch_add(1, Ordering::SeqCst);
                let header = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(header.as_bytes()).await;
            }
        });

        let dir = temp_dir("retry_giveup");
        let mgr = ModelManager::with_dir(&dir);
        let spec = loopback_spec(format!("http://{addr}/weights/test.onnx"));
        let err = mgr
            .download_spec_with_progress(&spec, |_, _| {})
            .await
            .unwrap_err();

        assert!(
            err.to_string()
                .contains(&format!("after {} attempts", DOWNLOAD_MAX_ATTEMPTS)),
            "give-up error must report the bounded attempts, got: {err}"
        );
        assert_eq!(requests.load(Ordering::SeqCst), DOWNLOAD_MAX_ATTEMPTS);
        assert!(
            !dir.join("loopback-test.onnx").exists(),
            "a failed download never installs a file"
        );

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reads one request's headers from the socket, accumulating until the blank line
    /// that ends them (headers may straddle TCP segments).
    async fn read_request_headers(sock: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let read = sock.read(&mut chunk).await.unwrap();
            if read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test]
    async fn download_resumes_a_midstream_cut_via_range() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        // 2 KiB payload; the first answer delivers half of it and cuts the connection.
        let payload = vec![0x7E_u8; 2048];
        let (first_half, second_half) = payload.split_at(1024);
        let first_half = first_half.to_vec();
        let second_half = second_half.to_vec();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = std::sync::Arc::new(AtomicUsize::new(0));
        let requests_server = requests.clone();

        let server = tokio::spawn(async move {
            // Attempt 1: headers claim the full 2048 bytes, body stops at 1024.
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_request_headers(&mut sock).await;
            requests_server.fetch_add(1, Ordering::SeqCst);
            let header =
                "HTTP/1.1 200 OK\r\nContent-Length: 2048\r\nConnection: close\r\n\r\n".to_string();
            sock.write_all(header.as_bytes()).await.unwrap();
            sock.write_all(&first_half).await.unwrap();
            drop(sock); // mid-stream cut: the retry must resume from byte 1024.

            // Attempt 2: must carry `Range: bytes=1024-` and get the tail as a 206.
            let (mut sock, _) = listener.accept().await.unwrap();
            let request = read_request_headers(&mut sock).await;
            requests_server.fetch_add(1, Ordering::SeqCst);
            assert!(
                request.to_ascii_lowercase().contains("range: bytes=1024-"),
                "retry must resume from the bytes on disk, got: {request}"
            );
            let header = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1024-2047/2048\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                second_half.len()
            );
            sock.write_all(header.as_bytes()).await.unwrap();
            sock.write_all(&second_half).await.unwrap();
        });

        let dir = temp_dir("resume_midstream");
        let mgr = ModelManager::with_dir(&dir);
        let spec = loopback_spec(format!("http://{addr}/weights/test.onnx"));
        let installed = mgr
            .download_spec_with_progress(&spec, |_, _| {})
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(&installed).unwrap(),
            payload,
            "resumed download must reassemble the full file"
        );
        assert_eq!(
            requests.load(Ordering::SeqCst),
            2,
            "a mid-stream cut must be resumed, not restarted"
        );

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn download_adopts_an_abandoned_part_from_a_crashed_run() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let payload = vec![0x33_u8; 2048];
        let (_first_half, second_half) = payload.split_at(1024);
        let second_half = second_half.to_vec();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let saw_range = std::sync::Arc::new(AtomicUsize::new(0));
        let saw_range_server = saw_range.clone();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let request = read_request_headers(&mut sock).await;
            if request.to_ascii_lowercase().contains("range: bytes=1024-") {
                saw_range_server.fetch_add(1, Ordering::SeqCst);
            }
            let header = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1024-2047/2048\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                second_half.len()
            );
            sock.write_all(header.as_bytes()).await.unwrap();
            sock.write_all(&second_half).await.unwrap();
        });

        let dir = temp_dir("resume_orphan");
        // A part left behind by a run that crashed ~2 minutes ago: too fresh for the
        // stale sweep, quiet enough to adopt.
        let orphan = dir.join("loopback-test.onnx.999.0.part");
        std::fs::write(&orphan, &payload[..1024]).unwrap();
        let quiet = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .saturating_sub(120);
        std::fs::File::open(&orphan)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(quiet))
            .unwrap();

        let mut seen_first = false;
        let mgr = ModelManager::with_dir(&dir);
        let spec = loopback_spec(format!("http://{addr}/weights/test.onnx"));
        let installed = mgr
            .download_spec_with_progress(&spec, |done, total| {
                // Progress must report the adopted prefix, not restart at zero.
                if !seen_first && done == 1024 && total == 2048 {
                    seen_first = true;
                }
            })
            .await
            .unwrap();

        assert_eq!(std::fs::read(&installed).unwrap(), payload);
        assert_eq!(saw_range.load(Ordering::SeqCst), 1, "must resume via Range");
        assert!(seen_first, "progress starts at the adopted offset");
        assert!(
            !orphan.exists(),
            "the adopted part is consumed by the rename"
        );

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn server_ignoring_range_restarts_the_download_cleanly() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let payload = vec![0x5C_u8; 2048];
        let payload_server = payload.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // Answers 200 with the whole file even though the client asked for a range.
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_request_headers(&mut sock).await;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload_server.len()
            );
            sock.write_all(header.as_bytes()).await.unwrap();
            sock.write_all(&payload_server).await.unwrap();
        });

        let dir = temp_dir("resume_ignored");
        // An adopted part full of stale bytes that must not survive a non-respecting peer.
        let orphan = dir.join("loopback-test.onnx.999.0.part");
        std::fs::write(&orphan, vec![0x00_u8; 512]).unwrap();
        let quiet = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .saturating_sub(120);
        std::fs::File::open(&orphan)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(quiet))
            .unwrap();

        let mgr = ModelManager::with_dir(&dir);
        let spec = loopback_spec(format!("http://{addr}/weights/test.onnx"));
        let installed = mgr
            .download_spec_with_progress(&spec, |_, _| {})
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(&installed).unwrap(),
            payload,
            "a 200 answer replaces the adopted part instead of appending to it"
        );

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn download_restarts_cleanly_when_the_server_rejects_the_resume_with_416() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let payload = vec![0x9A_u8; 2048];
        let payload_server = payload.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = std::sync::Arc::new(AtomicUsize::new(0));
        let saw_unsatisfiable_range = std::sync::Arc::new(AtomicUsize::new(0));
        let saw_plain_restart = std::sync::Arc::new(AtomicUsize::new(0));
        let (range_server, restart_server) =
            (saw_unsatisfiable_range.clone(), saw_plain_restart.clone());
        let requests_server = requests.clone();

        let server = tokio::spawn(async move {
            // Answer 1: the client resumed the stale partial, and the peer says that range
            // can never be satisfied (the file it serves ends at or before our offset).
            let (mut sock, _) = listener.accept().await.unwrap();
            let request = read_request_headers(&mut sock).await;
            requests_server.fetch_add(1, Ordering::SeqCst);
            assert!(
                request.to_ascii_lowercase().contains("range: bytes=2048-"),
                "the stale partial must be offered as a resume, got: {request}"
            );
            range_server.fetch_add(1, Ordering::SeqCst);
            let header = "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */2048\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = sock.write_all(header.as_bytes()).await;

            // Answer 2: with the rejected partial gone the retry must come back with a plain
            // request from zero and receive the whole file.
            let (mut sock, _) = listener.accept().await.unwrap();
            let request = read_request_headers(&mut sock).await;
            requests_server.fetch_add(1, Ordering::SeqCst);
            assert!(
                !request.to_ascii_lowercase().contains("range:"),
                "the restart must not carry a range, got: {request}"
            );
            restart_server.fetch_add(1, Ordering::SeqCst);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload_server.len()
            );
            sock.write_all(header.as_bytes()).await.unwrap();
            sock.write_all(&payload_server).await.unwrap();
        });

        let dir = temp_dir("resume_416");
        // A partial a crashed run left *after* its body completed but before the rename:
        // unpinned size means the over-long guard cannot reclaim it, and quiet ≥30 s makes
        // it adoptable — precisely the state whose resume the server can only answer 416.
        let orphan = dir.join("loopback-test.onnx.999.0.part");
        std::fs::write(&orphan, &payload).unwrap();
        let quiet = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .saturating_sub(120);
        std::fs::File::open(&orphan)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(quiet))
            .unwrap();

        let mgr = ModelManager::with_dir(&dir);
        let spec = loopback_spec(format!("http://{addr}/weights/test.onnx"));
        let installed = mgr
            .download_spec_with_progress(&spec, |_, _| {})
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(&installed).unwrap(),
            payload,
            "a 416-refused resume must fall back to a clean full download"
        );
        assert_eq!(saw_unsatisfiable_range.load(Ordering::SeqCst), 1);
        assert_eq!(saw_plain_restart.load(Ordering::SeqCst), 1);
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        assert!(
            !orphan.exists(),
            "the 416-refused partial must be discarded, not kept for the next run to re-adopt"
        );

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn digest_mismatch_is_never_retried() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let payload = vec![0x42_u8; 2048];
        let payload_server = payload.clone();
        let wrong_sha = "0".repeat(64);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = std::sync::Arc::new(AtomicUsize::new(0));
        let requests_server = requests.clone();

        // Wrong digest is a deterministic refusal: the client must ask exactly once, and
        // this server would hang forever on a second request if it did.
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = sock.read(&mut req_buf).await.unwrap();
            requests_server.fetch_add(1, Ordering::SeqCst);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload_server.len()
            );
            sock.write_all(header.as_bytes()).await.unwrap();
            sock.write_all(&payload_server).await.unwrap();
        });

        let dir = temp_dir("no_retry_sha");
        let mgr = ModelManager::with_dir(&dir);
        let mut spec = loopback_spec(format!("http://{addr}/weights/test.onnx"));
        spec.sha256 = wrong_sha;
        let err = mgr
            .download_spec_with_progress(&spec, |_, _| {})
            .await
            .unwrap_err();

        assert!(err.to_string().contains("SHA-256 mismatch"), "got: {err}");
        assert!(
            !err.to_string().contains("after"),
            "a fatal failure must not read as a bounded retry"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cleanup_partial_downloads_reclaims_only_stale_parts() {
        let dir = temp_dir("part_sweep");

        // Stale orphan (old mtime), fresh in-flight part, an installed model, and a file
        // that does not belong to the hub at all.
        let stale_part = dir.join("model.onnx.111.0.part");
        std::fs::write(&stale_part, vec![0u8; 2000]).unwrap();
        let stale_time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .saturating_sub(7 * 60 * 60);
        std::fs::File::open(&stale_part)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(stale_time))
            .unwrap();

        let fresh_part = dir.join("model.onnx.222.0.part");
        std::fs::write(&fresh_part, vec![0u8; 500]).unwrap();
        std::fs::write(dir.join("model.onnx"), vec![0u8; 4096]).unwrap();
        std::fs::write(dir.join("notes.txt"), b"leave me alone").unwrap();

        let mgr = ModelManager::with_dir(&dir);
        let sweep = mgr
            .cleanup_partial_downloads(Duration::from_secs(60 * 60))
            .await
            .unwrap();

        assert_eq!(sweep.reclaimed_files, 1);
        assert_eq!(sweep.reclaimed_bytes, 2000);
        assert_eq!(sweep.remaining_files, 1);
        assert!(!stale_part.exists());
        assert!(fresh_part.exists(), "a fresh part may be a live download");
        assert!(dir.join("model.onnx").exists());
        assert!(
            dir.join("notes.txt").exists(),
            "foreign files are never touched"
        );

        // Sweeping a missing directory is not a failure.
        let missing =
            std::env::temp_dir().join(format!("tinycut_hub_missing_{}", std::process::id()));
        let mgr_missing = ModelManager::with_dir(&missing);
        let sweep_missing = mgr_missing
            .cleanup_partial_downloads(Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(sweep_missing, PartialDownloadSweep::default());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn available_disk_bytes_reports_the_models_volume() {
        let dir = temp_dir("disk_space");
        let available = available_disk_bytes(&dir);
        if cfg!(unix) {
            // A temp dir on a mounted volume always answers; anything else is a bug.
            let available = available.expect("statvfs should answer for an existing dir");
            assert!(available > 0);
        }
        // An unreadable path answers `None` (best-effort skip), never an error or 0.
        assert_eq!(
            available_disk_bytes(Path::new("/definitely/not/a/real/tinycut/path")),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn required_download_bytes_adds_headroom_and_saturates() {
        assert_eq!(required_download_bytes(0), DISK_SPACE_HEADROOM_BYTES);
        assert_eq!(
            required_download_bytes(1_000_000),
            1_000_000 + DISK_SPACE_HEADROOM_BYTES
        );
        // A catalogued size near u64::MAX must not wrap into a tiny requirement.
        assert_eq!(required_download_bytes(u64::MAX), u64::MAX);
    }

    #[test]
    fn format_bytes_human_reads_like_an_error_message_should() {
        assert_eq!(format_bytes_human(512), "512 B");
        assert_eq!(format_bytes_human(1_500_000), "1.5 MB");
        assert_eq!(format_bytes_human(3_200_000_000), "3.2 GB");
    }

    /// A manifest pinning one loopback artifact with the given catalogued size, so the
    /// download pre-flight sees a controlled `size_bytes` without touching the real catalog.
    fn sized_manifest(size_bytes: u64) -> tinycut_core_domain::ModelManifest {
        use tinycut_core_domain::{DeviceTier, ModelArtifact};
        tinycut_core_domain::ModelManifest {
            generated_at_unix: 1_700_000_000,
            models: vec![ModelArtifact {
                model_type: ModelType::FaceDetector,
                tier: DeviceTier::Mobile,
                version: "yunet-test".into(),
                download_url: "http://127.0.0.1:9/never-reached.onnx".into(),
                sha256: String::new(),
                size_bytes,
            }],
        }
    }

    #[tokio::test]
    async fn download_refuses_up_front_when_the_volume_cannot_hold_the_file() {
        let dir = temp_dir("disk_space_refuse");
        let mgr = ModelManager::with_dir(&dir);
        // A size no real volume can hold; the refusal must happen before any request.
        let manifest = sized_manifest(u64::MAX / 2);

        let err = mgr
            .ensure_model_from_manifest_with_progress(ModelType::FaceDetector, &manifest, |_, _| {})
            .await
            .unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("not enough disk space"),
            "expected an actionable disk-space refusal, got: {message}"
        );
        assert!(
            message.contains("TINYCUT_MODELS_DIR"),
            "the refusal must name the override env var: {message}"
        );
        // Nothing was written: no .part file, no final file.
        assert!(
            std::fs::read_dir(&dir).unwrap().next().is_none(),
            "a refused download must not leave files behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn download_precheck_passes_when_the_volume_has_room() {
        let dir = temp_dir("disk_space_room");
        let mgr = ModelManager::with_dir(&dir);
        // A catalogued size any real workspace volume clears; the download then fails on
        // the unreachable loopback port, which proves the pre-flight let it through.
        let manifest = sized_manifest(4096);

        if available_disk_bytes(&dir).is_none() {
            // Platform cannot answer; the check is a no-op and there is nothing to assert.
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let err = mgr
            .ensure_model_from_manifest_with_progress(ModelType::FaceDetector, &manifest, |_, _| {})
            .await
            .unwrap_err();
        let message = err.to_string();
        assert!(
            !message.contains("not enough disk space"),
            "a roomy volume must never trip the pre-flight: {message}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
