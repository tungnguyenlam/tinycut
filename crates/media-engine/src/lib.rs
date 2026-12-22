use serde::{Deserialize, Serialize};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tinycut_core_domain::{AudioRedactMode, AudioRedactRange, DomainError, DomainResult, MediaRef};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct AudioProxySpec {
    pub sample_rate_hz: u32,
    pub bitrate_kbps: u32,
    pub channels: u8,
}

impl Default for AudioProxySpec {
    fn default() -> Self {
        Self {
            sample_rate_hz: 16_000,
            bitrate_kbps: 48,
            channels: 1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VideoProxySpec {
    pub max_height: u32,
    pub target_fps: f32,
}

impl Default for VideoProxySpec {
    fn default() -> Self {
        Self {
            max_height: 720,
            target_fps: 12.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub frame_index: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Streaming RGBA frame iterator backed by a child `ffmpeg` process.
/// Reads one frame at a time from `ffmpeg`'s stdout pipe, keeping memory O(1)
/// with respect to video duration.
pub struct SampledFrameStream {
    child: Child,
    reader: BufReader<ChildStdout>,
    width: u32,
    height: u32,
    frame_bytes: usize,
    frame_step: f64,
    yielded_count: u64,
    finished: bool,
    /// The frame rate the stream's frames are timestamped at, see
    /// [`Self::effective_fps`].
    effective_fps: f32,
}

/// The frame rate assumed when neither the media ref nor a fresh container probe can
/// name one. Mirrors the [`FfmpegMediaExtractor::resolve_export_fps`] fallback every UI export
/// path already uses, so a CFR-normalized stream and the writer downstream of it always agree on
/// the same rate.
pub const UNPROBED_FPS_FALLBACK: f32 = 30.0;

/// Ceiling on any frame rate read from container metadata — `avg_frame_rate` **and**
/// `r_frame_rate`, both at ingest ([`FfmpegMediaExtractor::probe_media`]) and at export-probe
/// time ([`FfmpegMediaExtractor::probe_video_stream_fps`]) — before the rate is allowed to
/// drive the CFR `-vf fps=` resampler. No real capture or edit workflow exceeds 240 fps, but a
/// mistagged timebase or VFR tick rate (e.g. a screen capture tagged `90000/1`) would make the
/// CFR filter synthesize an unbounded frame count: an export that never finishes and fills the
/// disk. A rate above the cap reads as *unknown*, so the next-best reading or the shared
/// fallback answers instead — the cap must guard the preferred `avg_frame_rate` reading too,
/// not just the `r_frame_rate` fallback, or the guard never fires on the value that wins.
pub const MAX_PROBED_VIDEO_FPS: f32 = 240.0;

impl SampledFrameStream {
    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// The frame rate the yielded frames' `frame_index` values count at.
    ///
    /// For [`FfmpegMediaExtractor::stream_all_frames_rgba`] this is always the rate the frames
    /// were CFR-normalized to — the media ref's own fps, a fresh container probe of it, or
    /// [`UNPROBED_FPS_FALLBACK`] — never `0`, so an encoder downstream can stamp frames at
    /// exactly the rate `frame_index` implies. For
    /// [`FfmpegMediaExtractor::stream_sampled_frames_rgba`] it is the media ref's fps when
    /// that is a usable number and `0.0` when it is not (the sampled stream indexes decoded
    /// frames, so an unknown rate changes nothing there).
    pub fn effective_fps(&self) -> f32 {
        self.effective_fps
    }
}

impl Iterator for SampledFrameStream {
    type Item = DomainResult<DecodedFrame>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished || self.frame_bytes == 0 {
            return None;
        }

        let mut buf = vec![0u8; self.frame_bytes];
        match self.reader.read_exact(&mut buf) {
            Ok(()) => {
                let frame_index = ((self.yielded_count as f64) * self.frame_step).round() as u64;
                self.yielded_count += 1;
                Some(Ok(DecodedFrame {
                    frame_index,
                    width: self.width,
                    height: self.height,
                    rgba: buf,
                }))
            }
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                self.finished = true;
                match self.child.wait() {
                    Ok(status) if status.success() => None,
                    Ok(status) => Some(Err(DomainError::Media(format!(
                        "ffmpeg frame stream exited with {status}"
                    )))),
                    Err(wait_err) => Some(Err(DomainError::Media(format!(
                        "failed waiting for ffmpeg frame stream: {wait_err}"
                    )))),
                }
            }
            Err(e) => {
                self.finished = true;
                let _ = self.child.kill();
                let _ = self.child.wait();
                Some(Err(DomainError::Media(format!(
                    "failed reading RGBA frame from ffmpeg: {e}"
                ))))
            }
        }
    }
}

impl Drop for SampledFrameStream {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.finished = true;
        }
    }
}

/// Zero-Leak margin (ms) grown onto **both** ends of every spoken-PII censor window before the
/// FFmpeg filtergraph is built.
///
/// ASR word timings hug the vowel of a digit, so muting or beeping exactly at a cue's
/// `start_ms` / `end_ms` can still let the leading consonant or trailing sibilant of a spoken
/// phone or card number through. 150 ms mirrors the pad `tinycut_ai_audio` applies around VAD
/// speech windows so cue bounds and censor bounds agree.
pub const AUDIO_REDACT_ZERO_LEAK_PAD_MS: u64 = 150;

/// Normalizes a Smart Auto-Cut keep plan `(start_ms, end_ms)` for an FFmpeg render: drops
/// empty/reversed ranges, sorts chronologically, and merges overlapping or touching ranges
/// into one. Every keep-range consumer applies this one rule — the cut EDL / cut FCPXML /
/// censor-report exporters and the smart-cut video/audio renders alike — so an unsorted or
/// overlapping plan still renders (and exports) exactly the media its union describes:
/// no segment duplicated where two ranges overlap, no out-of-order concat, and no zero-length
/// entry, matching what the NLE formats promise the same plan produces.
///
/// Concatenating an un-normalized plan would splice overlapping spans twice — an audible
/// stutter where the ranges intersect — or reorder segments the plan never meant to move.
pub fn normalize_keep_ranges_ms(keep_ranges_ms: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut keeps: Vec<(u64, u64)> = keep_ranges_ms
        .iter()
        .copied()
        .filter(|&(s, e)| e > s)
        .collect();
    keeps.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(keeps.len());
    for (s, e) in keeps {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    merged
}

/// The one sub-frame sliver rule for every keep-plan consumer: normalizes with
/// [`normalize_keep_ranges_ms`], then drops any surviving range shorter than one video frame
/// at `fps` (`ceil(1000 / fps)` ms, at least 1 ms).
///
/// A keep range shorter than one frame cannot be rendered as video content at the export's
/// rate: the jump-cut concat would splice an empty (or zero-frame) video segment, and the
/// burn-in / alpha-mask / censor-report paths would each describe a different fragment of it
/// than the plain jump-cut export plays. Applying the floor here — with the same resolved rate
/// ([`FfmpegMediaExtractor::resolve_export_fps`]: ref fps → container probe →
/// [`UNPROBED_FPS_FALLBACK`]) — makes every export path drop the same slivers, so one project
/// produces one timeline in every format. A non-finite or non-positive `fps` falls back to the
/// shared [`UNPROBED_FPS_FALLBACK`] rather than collapsing the floor to zero (or to infinity).
pub fn apply_keep_range_frame_floor(
    keep_ranges_ms: &[(u64, u64)],
    fps: f32,
) -> Vec<(u64, u64)> {
    let fps = if fps.is_finite() && fps > 0.0 {
        fps as f64
    } else {
        UNPROBED_FPS_FALLBACK as f64
    };
    let min_frame_ms = ((1000.0 / fps).ceil() as u64).max(1);
    normalize_keep_ranges_ms(keep_ranges_ms)
        .into_iter()
        .filter(|&(start_ms, end_ms)| end_ms.saturating_sub(start_ms) >= min_frame_ms)
        .collect()
}

/// Grows every censor window by `pad_ms` on both sides (clamped at 0), drops windows with no
/// length, and coalesces windows that overlap or touch once grown.
///
/// A coalesced window keeps [`AudioRedactMode::Beep`] when any constituent is a beep: the 1 kHz
/// tone replaces the speech outright, so it is never less protective than a mute, and folding a
/// run of back-to-back cues into one window keeps the generated FFmpeg expression compact.
///
/// The result is sorted by `(start_ms, end_ms)`. Pass `pad_ms = 0` to only normalize and merge.
pub fn pad_audio_redaction_ranges(
    ranges: &[AudioRedactRange],
    pad_ms: u64,
) -> Vec<AudioRedactRange> {
    let mut grown: Vec<(u64, u64, AudioRedactMode)> = ranges
        .iter()
        .filter(|r| r.end_ms > r.start_ms)
        .map(|r| {
            (
                r.start_ms.saturating_sub(pad_ms),
                r.end_ms.saturating_add(pad_ms),
                r.mode,
            )
        })
        .collect();
    if grown.is_empty() {
        return Vec::new();
    }
    grown.sort_by_key(|(start, end, _)| (*start, *end));

    let mut merged: Vec<(u64, u64, AudioRedactMode)> = Vec::with_capacity(grown.len());
    for (start, end, mode) in grown {
        match merged.last_mut() {
            Some(last) if start <= last.1 => {
                last.1 = last.1.max(end);
                if mode == AudioRedactMode::Beep {
                    last.2 = AudioRedactMode::Beep;
                }
            }
            _ => merged.push((start, end, mode)),
        }
    }

    merged
        .into_iter()
        .map(|(start_ms, end_ms, mode)| AudioRedactRange {
            start_ms,
            end_ms,
            mode,
        })
        .collect()
}

/// Builds an FFmpeg audio filtergraph for spoken PII redactions on input `[1:a]`,
/// outputting the redacted stream as `[aout]`, using the default
/// [`AUDIO_REDACT_ZERO_LEAK_PAD_MS`] zero-leak margin.
///
/// - Returns `None` if no valid ranges remain.
/// - Mutes `[1:a]` during all ranges (`Mute` and `Beep`).
/// - If any `AudioRedactMode::Beep` ranges are present, overlays a 1000 Hz censor tone
///   gated strictly to the `Beep` ranges and mixes it with the muted source audio.
pub fn build_audio_redaction_filter(ranges: &[AudioRedactRange]) -> Option<String> {
    build_audio_redaction_filter_with_pad(ranges, AUDIO_REDACT_ZERO_LEAK_PAD_MS)
}

/// [`build_audio_redaction_filter`] with an explicit zero-leak margin, so callers (and tests)
/// can widen or disable the censor lead-in / lead-out around each armed cue.
pub fn build_audio_redaction_filter_with_pad(
    ranges: &[AudioRedactRange],
    pad_ms: u64,
) -> Option<String> {
    build_audio_redaction_filter_for("[1:a]", "[aout]", ranges, pad_ms)
}

fn build_audio_redaction_filter_for(
    input_pad: &str,
    output_pad: &str,
    ranges: &[AudioRedactRange],
    pad_ms: u64,
) -> Option<String> {
    let valid = pad_audio_redaction_ranges(ranges, pad_ms);
    if valid.is_empty() {
        return None;
    }

    let format_between = |r: &AudioRedactRange| -> String {
        let start_s = r.start_ms as f64 / 1000.0;
        let end_s = r.end_ms as f64 / 1000.0;
        format!("between(t,{start_s:.3},{end_s:.3})")
    };

    let all_expr = valid
        .iter()
        .map(format_between)
        .collect::<Vec<_>>()
        .join("+");

    let beep_exprs: Vec<String> = valid
        .iter()
        .filter(|r| r.mode == AudioRedactMode::Beep)
        .map(format_between)
        .collect();

    if beep_exprs.is_empty() {
        Some(format!(
            "{input_pad}asetpts=PTS-STARTPTS,volume=enable='{all_expr}':volume=0{output_pad}"
        ))
    } else {
        let beep_expr = beep_exprs.join("+");
        Some(format!(
            "{input_pad}asetpts=PTS-STARTPTS,volume=enable='{all_expr}':volume=0[muted];\
             aevalsrc=0.22*sin(2*PI*1000*t):s=48000:c=stereo,volume=enable='not({beep_expr})':volume=0[beep];\
             [muted][beep]amix=inputs=2:duration=first:dropout_transition=0:normalize=0{output_pad}"
        ))
    }
}

/// Strict audio-presence probe: `Ok(Some(codec))` when the file has an audio
/// stream, `Ok(None)` only when `ffprobe` inspected the file and confirmed it
/// has **no** audio stream, and `Err` when the probe itself could not run —
/// a missing or broken `ffprobe`, a non-UTF-8 path, or a file `ffprobe` could
/// not read (absent, corrupt, or not media at all).
///
/// Callers that decide whether an export carries audio must treat `Err` as
/// *unknown* and surface it. Reading a failed probe as `false` ("no audio")
/// silently converts a video-with-audio into a silent export: the two states
/// are indistinguishable at a `bool` call site, and only one of them is real.
pub fn probe_audio_stream_presence(ffprobe_bin: &str, path: &Path) -> DomainResult<Option<String>> {
    let path_str = path
        .to_str()
        .ok_or_else(|| DomainError::Media(format!("non-UTF-8 media path: {}", path.display())))?;
    let out = detached_stdin(Command::new(ffprobe_bin))
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            path_str,
        ])
        .output()
        .map_err(|e| toolchain_spawn_error(ffprobe_bin, FFPROBE_BIN_ENV, &e))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr);
        let detail = detail.trim();
        return Err(DomainError::Media(format!(
            "could not probe {} for an audio stream ({ffprobe_bin} exited with {}){}",
            path_str,
            out.status,
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        )));
    }
    let codec = String::from_utf8_lossy(&out.stdout)
        .trim()
        .to_ascii_lowercase();
    Ok((!codec.is_empty()).then_some(codec))
}

fn is_mp4_copyable_audio_codec(codec: &str) -> bool {
    matches!(codec, "aac" | "mp3" | "ac3" | "eac3" | "alac")
}

fn probe_has_audio_stream(ffprobe_bin: &str, path: &Path) -> bool {
    probe_audio_stream_presence(ffprobe_bin, path)
        .ok()
        .flatten()
        .is_some()
}

fn derive_ffprobe_bin(ffmpeg_bin: &str) -> String {
    let path = Path::new(ffmpeg_bin);
    match path.file_name().and_then(|n| n.to_str()) {
        Some("ffmpeg") => path
            .with_file_name("ffprobe")
            .to_string_lossy()
            .into_owned(),
        Some("ffmpeg.exe") => path
            .with_file_name("ffprobe.exe")
            .to_string_lossy()
            .into_owned(),
        _ => "ffprobe".into(),
    }
}

/// Streaming RGBA video writer backed by a child `ffmpeg` process.
/// Accepts raw RGBA frames over stdin and encodes MP4 (with optional copied/redacted/cut audio)
/// or transparent alpha-channel overlay videos (`.mov` / `.webm`).
pub struct FrameVideoWriter {
    child: Option<Child>,
    stdin: Option<BufWriter<ChildStdin>>,
    stderr_thread: Option<std::thread::JoinHandle<String>>,
    expected_frame_bytes: usize,
    output_path: PathBuf,
    /// `(len, mtime)` of a file already at `output_path` when the encoder spawned,
    /// so cleanup can tell "this run created or modified the file" from "the encoder
    /// failed before touching it and an older file is still intact".
    pre_existing_output: Option<(u64, SystemTime)>,
    /// Cleared only when `finish()` fully succeeds. While set, dropping the writer
    /// removes the half-written output file: `-y` means the encoder already owns the
    /// chosen path, so a failed or abandoned export must never leave a truncated,
    /// unplayable clip behind under the name the user picked for a good one.
    discard_output_on_drop: bool,
}

impl FrameVideoWriter {
    fn prepare_output(width: u32, height: u32, fps: f32, output_path: &Path) -> DomainResult<&str> {
        if width == 0 || height == 0 {
            return Err(DomainError::Media(
                "video writer requires non-zero width and height".into(),
            ));
        }
        if !fps.is_finite() || fps <= 0.0 {
            return Err(DomainError::Media(
                "video writer requires positive finite fps".into(),
            ));
        }
        let output_str = output_path
            .to_str()
            .ok_or_else(|| DomainError::Media("non-UTF-8 output path".into()))?;
        if let Some(parent) = output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                DomainError::Media(format!(
                    "failed to create output directory {}: {e}",
                    parent.display()
                ))
            })?;
        }
        Ok(output_str)
    }

    fn spawn_pipe_writer(
        ffmpeg_bin: &str,
        args: &[String],
        width: u32,
        height: u32,
        output_path: &Path,
    ) -> DomainResult<Self> {
        let pre_existing_output = std::fs::metadata(output_path)
            .ok()
            .and_then(|md| Some((md.len(), md.modified().ok()?)));
        let mut child = Command::new(ffmpeg_bin)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| toolchain_spawn_error(ffmpeg_bin, FFMPEG_BIN_ENV, &e))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| DomainError::Media("failed to open ffmpeg stdin pipe".into()))?;

        // Drain stderr continuously on a background thread so FFmpeg can never deadlock
        // on a full stderr pipe buffer while Rust writes RGBA frames to stdin.
        let stderr_thread = child.stderr.take().map(|mut err_pipe| {
            std::thread::spawn(move || {
                let mut buf = String::new();
                let _ = err_pipe.read_to_string(&mut buf);
                buf
            })
        });

        Ok(Self {
            child: Some(child),
            stdin: Some(BufWriter::new(stdin)),
            stderr_thread,
            expected_frame_bytes: (width as usize) * (height as usize) * 4,
            output_path: output_path.to_path_buf(),
            pre_existing_output,
            discard_output_on_drop: true,
        })
    }

    fn collect_stderr(&mut self) -> String {
        self.stderr_thread
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default()
    }

    pub fn new(
        ffmpeg_bin: &str,
        width: u32,
        height: u32,
        fps: f32,
        audio_source: Option<&Path>,
        output_path: &Path,
    ) -> DomainResult<Self> {
        Self::new_with_audio_redactions_and_keep_ranges(
            ffmpeg_bin,
            width,
            height,
            fps,
            audio_source,
            &[],
            &[],
            output_path,
        )
    }

    pub fn new_with_audio_redactions(
        ffmpeg_bin: &str,
        width: u32,
        height: u32,
        fps: f32,
        audio_source: Option<&Path>,
        audio_redactions: &[AudioRedactRange],
        output_path: &Path,
    ) -> DomainResult<Self> {
        Self::new_with_audio_redactions_and_keep_ranges(
            ffmpeg_bin,
            width,
            height,
            fps,
            audio_source,
            audio_redactions,
            &[],
            output_path,
        )
    }

    /// Opens a streaming MP4 writer that muxes audio from `audio_source`, optionally applying
    /// `audio_redactions` (in source timeline coordinates) and trimming/concatenating audio to
    /// `keep_ranges_ms` (for unified Privacy Shield + Smart Auto-Cut export).
    ///
    /// The audio presence decision rides the strict [`probe_audio_stream_presence`] check, the
    /// same one every jump-cut export uses: a probe that could not run refuses the export with
    /// an actionable error instead of silently muxing `-an`, so a burn-in export of a
    /// video-with-audio can never quietly ship without its (redacted) audio track.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_audio_redactions_and_keep_ranges(
        ffmpeg_bin: &str,
        width: u32,
        height: u32,
        fps: f32,
        audio_source: Option<&Path>,
        audio_redactions: &[AudioRedactRange],
        keep_ranges_ms: &[(u64, u64)],
        output_path: &Path,
    ) -> DomainResult<Self> {
        let ffprobe_bin = derive_ffprobe_bin(ffmpeg_bin);
        let audio_with_probe = match audio_source {
            Some(path) => Some((path, probe_audio_stream_presence(&ffprobe_bin, path)?)),
            None => None,
        };
        Self::new_with_audio_redactions_inner(
            ffmpeg_bin,
            width,
            height,
            fps,
            audio_with_probe,
            audio_redactions,
            keep_ranges_ms,
            output_path,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_audio_redactions_inner(
        ffmpeg_bin: &str,
        width: u32,
        height: u32,
        fps: f32,
        audio_source: Option<(&Path, Option<String>)>,
        audio_redactions: &[AudioRedactRange],
        keep_ranges_ms: &[(u64, u64)],
        output_path: &Path,
    ) -> DomainResult<Self> {
        let output_str = Self::prepare_output(width, height, fps, output_path)?;

        let size = format!("{width}x{height}");
        let fps_str = format!("{fps:.6}");
        let mut args: Vec<String> = vec![
            "-y".into(),
            "-v".into(),
            "error".into(),
            "-f".into(),
            "rawvideo".into(),
            "-pix_fmt".into(),
            "rgba".into(),
            "-s".into(),
            size,
            "-r".into(),
            fps_str,
            "-i".into(),
            "pipe:0".into(),
        ];

        // The one keep-plan rule (drop degenerate, sort, merge overlaps/touching) so a
        // hand-built or overlapping plan cannot splice the same audio twice.
        let valid_keep_ranges: Vec<(u64, u64)> = normalize_keep_ranges_ms(keep_ranges_ms);

        if let Some((audio_path, audio_codec)) = audio_source {
            let audio_str = audio_path
                .to_str()
                .ok_or_else(|| DomainError::Media("non-UTF-8 audio source path".into()))?;
            args.extend(["-i".into(), audio_str.into()]);

            let has_audio_stream = audio_codec.is_some();
            if has_audio_stream && !valid_keep_ranges.is_empty() {
                let mut filter_parts: Vec<String> = Vec::new();
                let k = valid_keep_ranges.len();
                let base_pad = if let Some(red_filter) = build_audio_redaction_filter_for(
                    "[1:a]",
                    "[ared]",
                    audio_redactions,
                    AUDIO_REDACT_ZERO_LEAK_PAD_MS,
                ) {
                    filter_parts.push(red_filter);
                    "[ared]"
                } else {
                    filter_parts.push("[1:a]asetpts=PTS-STARTPTS[anorm]".into());
                    "[anorm]"
                };
                if k > 1 {
                    let split_labels: String = (0..k).map(|i| format!("[asrc{i}]")).collect();
                    filter_parts.push(format!("{base_pad}asplit={k}{split_labels}"));
                }
                for (i, &(start_ms, end_ms)) in valid_keep_ranges.iter().enumerate() {
                    let start_s = start_ms as f64 / 1000.0;
                    let end_s = end_ms as f64 / 1000.0;
                    let in_pad = if k > 1 {
                        format!("[asrc{i}]")
                    } else {
                        base_pad.to_string()
                    };
                    filter_parts.push(format!(
                        "{in_pad}atrim=start={start_s:.6}:end={end_s:.6},asetpts=PTS-STARTPTS[a{i}]"
                    ));
                }
                let concat_inputs: String = (0..k).map(|i| format!("[a{i}]")).collect();
                filter_parts.push(format!("{concat_inputs}concat=n={k}:v=0:a=1[aout]"));
                args.extend([
                    "-filter_complex".into(),
                    filter_parts.join(";"),
                    "-map".into(),
                    "0:v:0".into(),
                    "-map".into(),
                    "[aout]".into(),
                    "-c:a".into(),
                    "aac".into(),
                    "-b:a".into(),
                    "192k".into(),
                ]);
            } else if has_audio_stream
                && let Some(filter) = build_audio_redaction_filter(audio_redactions)
            {
                args.extend([
                    "-filter_complex".into(),
                    filter,
                    "-map".into(),
                    "0:v:0".into(),
                    "-map".into(),
                    "[aout]".into(),
                    "-c:a".into(),
                    "aac".into(),
                    "-b:a".into(),
                    "192k".into(),
                ]);
            } else if let Some(ref codec) = audio_codec {
                args.extend(["-map".into(), "0:v:0".into(), "-map".into(), "1:a?".into()]);
                if is_mp4_copyable_audio_codec(codec) {
                    args.extend(["-c:a".into(), "copy".into()]);
                } else {
                    args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
                }
            } else {
                args.extend(["-map".into(), "0:v:0".into(), "-an".into()]);
            }
        }

        if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            args.extend(["-vf".into(), "pad=ceil(iw/2)*2:ceil(ih/2)*2".into()]);
        }

        args.extend([
            "-c:v".into(),
            "libx264".into(),
            "-preset".into(),
            "veryfast".into(),
            "-crf".into(),
            "18".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-movflags".into(),
            "+faststart".into(),
            output_str.into(),
        ]);

        Self::spawn_pipe_writer(ffmpeg_bin, &args, width, height, output_path)
    }

    /// Opens a transparent alpha-channel video writer accepting raw RGBA frames over stdin.
    /// Encodes VP9 (`yuva420p`) when `output_path` ends with `.webm`, or lossless PNG-in-MOV (`rgba`) otherwise.
    pub fn new_alpha_mask(
        ffmpeg_bin: &str,
        width: u32,
        height: u32,
        fps: f32,
        output_path: &Path,
    ) -> DomainResult<Self> {
        let output_str = Self::prepare_output(width, height, fps, output_path)?;

        let size = format!("{width}x{height}");
        let fps_str = format!("{fps:.6}");
        let mut args: Vec<String> = vec![
            "-y".into(),
            "-v".into(),
            "error".into(),
            "-f".into(),
            "rawvideo".into(),
            "-pix_fmt".into(),
            "rgba".into(),
            "-s".into(),
            size,
            "-r".into(),
            fps_str,
            "-i".into(),
            "pipe:0".into(),
        ];

        let is_webm = output_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("webm"));

        if is_webm {
            args.extend([
                "-c:v".into(),
                "libvpx-vp9".into(),
                "-pix_fmt".into(),
                "yuva420p".into(),
                "-auto-alt-ref".into(),
                "0".into(),
            ]);
        } else {
            args.extend([
                "-c:v".into(),
                "png".into(),
                "-pix_fmt".into(),
                "rgba".into(),
            ]);
        }

        args.push(output_str.into());
        Self::spawn_pipe_writer(ffmpeg_bin, &args, width, height, output_path)
    }

    /// Writes a single raw RGBA frame (`width * height * 4` bytes) to the encoder pipe.
    pub fn write_frame_rgba(&mut self, rgba: &[u8]) -> DomainResult<()> {
        if rgba.len() != self.expected_frame_bytes {
            return Err(DomainError::Media(format!(
                "frame byte length {} does not match expected {}",
                rgba.len(),
                self.expected_frame_bytes
            )));
        }
        let write_res = {
            let stdin = self
                .stdin
                .as_mut()
                .ok_or_else(|| DomainError::Media("video writer is already finished".into()))?;
            stdin.write_all(rgba)
        };
        if let Err(e) = write_res {
            drop(self.stdin.take());
            if let Some(mut child) = self.child.take() {
                let _ = child.wait();
            }
            let stderr = self.collect_stderr();
            let detail = stderr.trim();
            return Err(DomainError::Media(if detail.is_empty() {
                format!("failed writing RGBA frame to ffmpeg: {e}")
            } else {
                format!("failed writing RGBA frame to ffmpeg ({e}): {detail}")
            }));
        }
        Ok(())
    }

    /// Flushes remaining frames, closes stdin, and waits for `ffmpeg` to finalize the output file.
    pub fn finish(mut self) -> DomainResult<()> {
        let flush_err = if let Some(mut stdin) = self.stdin.take() {
            let res = stdin.flush();
            drop(stdin);
            res.err()
        } else {
            None
        };
        let mut child = self
            .child
            .take()
            .ok_or_else(|| DomainError::Media("video writer is already finished".into()))?;
        let status = child
            .wait()
            .map_err(|e| DomainError::Media(format!("failed waiting for ffmpeg writer: {e}")))?;
        let stderr = self.collect_stderr();
        if !status.success() {
            return Err(DomainError::Media(format!(
                "ffmpeg video writer exited with {}: {}",
                status,
                stderr.trim()
            )));
        }
        if let Some(e) = flush_err {
            return Err(DomainError::Media(format!(
                "failed flushing ffmpeg stdin pipe: {e}"
            )));
        }
        // The only path that leaves a file on disk: a fully finalized export.
        self.discard_output_on_drop = false;
        Ok(())
    }
}

impl Drop for FrameVideoWriter {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
        if self.discard_output_on_drop {
            // Failed frame write, failed/non-finalized finish, or an abandoned
            // writer (export cancelled or errored upstream): never leave the
            // truncated output behind under the user's chosen filename. But an
            // encoder that died before opening the output (a missing codec, a
            // bad argument) leaves any pre-existing file bit-for-bit intact —
            // that one is not ours to delete.
            let untouched = match self.pre_existing_output {
                Some((len, mtime)) => std::fs::metadata(&self.output_path)
                    .map(|md| md.len() == len && md.modified().ok() == Some(mtime))
                    .unwrap_or(false),
                None => false,
            };
            if !untouched {
                let _ = std::fs::remove_file(&self.output_path);
            }
        }
    }
}

fn fnv1a_128_hex(parts: &[&[u8]]) -> String {
    const FNV_OFFSET_BASIS: u128 = 0x6c62272e07bb0142_62b821756295c58d;
    const FNV_PRIME: u128 = 0x0000000001000000_000000000000013b;
    let mut hash = FNV_OFFSET_BASIS;
    for part in parts {
        for &b in *part {
            hash ^= b as u128;
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    format!("{hash:032x}")
}

/// Default ceiling on the number of preview proxies kept on disk.
///
/// The cache key folds in the source file's size *and* mtime, so re-exporting or
/// re-encoding a clip mints a brand-new `preview_<hash>.mp4` and orphans the old
/// one. Unbounded, a long project silently fills the disk.
const PREVIEW_PROXY_CACHE_MAX_ENTRIES: usize = 12;

/// Default ceiling on total preview-proxy cache size, in bytes (4 GiB).
const PREVIEW_PROXY_CACHE_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Age after which an orphaned `.tmp.mp4` is considered abandoned by its build.
/// Long enough that a slow concurrent encode is never disturbed.
const PREVIEW_PROXY_STALE_TMP_MAX_AGE: Duration = Duration::from_secs(6 * 60 * 60);

/// Bounds applied when sweeping the on-disk preview proxy cache.
///
/// A zero `max_entries` clears the cache, which is the escape hatch for a
/// user-facing "free up space" action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewCachePolicy {
    /// Keep at most this many `preview_*.mp4` files; the oldest-built go first.
    pub max_entries: usize,
    /// Never keep more than this many bytes of proxies in total.
    pub max_total_bytes: u64,
    /// Delete `.preview_*.tmp.mp4` leftovers older than this. Defaults to 6 hours
    /// so an interrupted encode's temp file is reclaimed without racing a live one.
    pub stale_tmp_max_age: Duration,
}

impl Default for PreviewCachePolicy {
    fn default() -> Self {
        Self {
            max_entries: PREVIEW_PROXY_CACHE_MAX_ENTRIES,
            max_total_bytes: PREVIEW_PROXY_CACHE_MAX_BYTES,
            stale_tmp_max_age: PREVIEW_PROXY_STALE_TMP_MAX_AGE,
        }
    }
}

/// Outcome of a [`sweep_preview_proxy_cache`] pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PreviewCacheSweep {
    /// Proxy files deleted to get back under the policy.
    pub evicted_entries: usize,
    /// Bytes reclaimed by [`Self::evicted_entries`].
    pub evicted_bytes: u64,
    /// Abandoned `.preview_*.tmp.mp4` files deleted.
    pub reclaimed_tmp_files: usize,
    /// Bytes reclaimed by [`Self::reclaimed_tmp_files`].
    pub reclaimed_tmp_bytes: u64,
    /// `preview_*.mp4` files still on disk after the sweep.
    pub remaining_entries: usize,
    /// Bytes still occupied by proxies after the sweep.
    pub remaining_bytes: u64,
}

impl PreviewCacheSweep {
    /// Total bytes this sweep freed, proxies and temp files alike.
    pub fn freed_bytes(&self) -> u64 {
        self.evicted_bytes.saturating_add(self.reclaimed_tmp_bytes)
    }
}

fn is_preview_entry(file_name: &str) -> bool {
    file_name.starts_with("preview_") && file_name.ends_with(".mp4")
}

fn is_preview_tmp(file_name: &str) -> bool {
    file_name.starts_with(".preview_") && file_name.ends_with(".tmp.mp4")
}

fn is_waveform_tmp(file_name: &str) -> bool {
    file_name.starts_with(".waveform_") && file_name.ends_with(".tmp.json")
}

/// A proxy or temp file found while scanning the cache directory.
struct CacheFile {
    path: PathBuf,
    bytes: u64,
    modified: Option<SystemTime>,
}

fn scan_cache_dir(
    cache_dir: &Path,
) -> DomainResult<(Vec<CacheFile>, Vec<CacheFile>, Vec<CacheFile>)> {
    let mut entries = Vec::new();
    let mut temps = Vec::new();
    let mut waveform_temps = Vec::new();

    let read_dir = match std::fs::read_dir(cache_dir) {
        Ok(rd) => rd,
        // No cache yet is not a failure; a "free up space" action may run before
        // the first proxy is ever built.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((entries, temps, waveform_temps));
        }
        Err(e) => {
            return Err(DomainError::Media(format!(
                "failed to read preview cache dir {}: {e}",
                cache_dir.display()
            )));
        }
    };

    for item in read_dir {
        // A single unreadable directory entry must not abort the whole sweep.
        let Ok(item) = item else { continue };
        let path = item.path();
        let Ok(meta) = item.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };

        let file = CacheFile {
            bytes: meta.len(),
            modified: meta.modified().ok(),
            path,
        };

        if is_preview_tmp(&name) {
            temps.push(file);
        } else if is_waveform_tmp(&name) {
            waveform_temps.push(file);
        } else if is_preview_entry(&name) {
            entries.push(file);
        }
        // Anything else — including finished `waveform_*.json` caches, which are
        // bounded by the number of media paths ever opened and are a few KB each —
        // belongs to the cache layout or the user; leave it alone here.
    }

    Ok((entries, temps, waveform_temps))
}

/// Brings the on-disk preview proxy cache back within `policy`.
///
/// Evicts oldest `preview_*.mp4` files until both the entry count and the total
/// size fit, then reclaims `.preview_*.tmp.mp4` leftovers older than
/// `policy.stale_tmp_max_age` — those are orphans of an encode that never reached
/// its atomic rename, and without this they leak forever. The same rule reclaims
/// orphaned `.waveform_*.tmp.json` waveform-cache temps.
///
/// Ordering is by mtime, i.e. when a proxy was *built*. A cache hit deliberately
/// leaves the file untouched, so returning to an old clip does not protect it;
/// that keeps the hit path free of writes.
///
/// `protect` names a path that must survive the sweep, so a build in progress can
/// keep the file it is about to return. Files that cannot be deleted are skipped
/// rather than failing the sweep: cache eviction is best-effort housekeeping.
pub fn sweep_preview_proxy_cache(
    cache_dir: &Path,
    policy: &PreviewCachePolicy,
    protect: Option<&Path>,
) -> DomainResult<PreviewCacheSweep> {
    let (mut entries, temps, waveform_temps) = scan_cache_dir(cache_dir)?;
    let mut sweep = PreviewCacheSweep::default();

    // Oldest first so eviction reclaims the least recently built proxy; the path
    // breaks ties deterministically when a filesystem cannot distinguish two writes.
    entries.sort_by(|a, b| {
        a.modified
            .cmp(&b.modified)
            .then_with(|| a.path.cmp(&b.path))
    });

    let mut total_bytes: u64 = entries.iter().map(|f| f.bytes).sum();
    let mut remaining = entries.len();
    let mut idx = 0usize;
    while idx < entries.len() {
        if remaining <= policy.max_entries && total_bytes <= policy.max_total_bytes {
            break;
        }

        let victim = &entries[idx];
        idx += 1;
        // The caller is about to hand this path back; deleting it would break the
        // build, so it is skipped rather than counted as evicted.
        if protect == Some(victim.path.as_path()) {
            continue;
        }
        if std::fs::remove_file(&victim.path).is_err() {
            continue;
        }

        remaining -= 1;
        total_bytes = total_bytes.saturating_sub(victim.bytes);
        sweep.evicted_entries += 1;
        sweep.evicted_bytes = sweep.evicted_bytes.saturating_add(victim.bytes);
    }

    let now = SystemTime::now();
    for temp in temps.iter().chain(waveform_temps.iter()) {
        let Some(modified) = temp.modified else {
            continue;
        };
        // An unreadable or future-dated mtime means "leave it alone".
        let Ok(age) = now.duration_since(modified) else {
            continue;
        };
        if age < policy.stale_tmp_max_age {
            continue;
        }
        if std::fs::remove_file(&temp.path).is_err() {
            continue;
        }
        sweep.reclaimed_tmp_files += 1;
        sweep.reclaimed_tmp_bytes = sweep.reclaimed_tmp_bytes.saturating_add(temp.bytes);
    }

    sweep.remaining_entries = remaining;
    sweep.remaining_bytes = total_bytes;
    Ok(sweep)
}

/// Point-in-time disk footprint of the preview proxy cache directory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PreviewCacheUsage {
    /// `preview_*.mp4` proxy files currently on disk.
    pub proxy_files: usize,
    /// Bytes those proxies occupy.
    pub proxy_bytes: u64,
    /// Orphaned or in-flight `.preview_*.tmp.mp4` / `.waveform_*.tmp.json` temps.
    pub temp_files: usize,
    /// Bytes those temp files occupy.
    pub temp_bytes: u64,
}

/// Reports what the preview proxy cache currently occupies on disk.
///
/// Finished `waveform_*.json` rows are deliberately not counted: they are a few KB
/// each, bounded by the number of media paths ever opened, and neither the automatic
/// sweep nor [`purge_preview_proxy_cache`] removes them — the figure must not
/// suggest it does.
pub fn preview_cache_usage(cache_dir: &Path) -> DomainResult<PreviewCacheUsage> {
    let (entries, temps, waveform_temps) = scan_cache_dir(cache_dir)?;
    Ok(PreviewCacheUsage {
        proxy_files: entries.len(),
        proxy_bytes: entries.iter().map(|f| f.bytes).sum(),
        temp_files: temps.len() + waveform_temps.len(),
        temp_bytes: temps
            .iter()
            .chain(waveform_temps.iter())
            .map(|f| f.bytes)
            .sum(),
    })
}

/// The user-triggered "free up space" purge: deletes **every** `preview_*.mp4`
/// proxy and every preview/waveform temp file regardless of age — including a
/// temp an encode is still writing, so a build racing this purge fails and
/// rebuilds on next open instead of shipping a half-written proxy — while keeping
/// the finished `waveform_*.json` rows (a few KB each, and re-decoding their audio
/// to rebuild them would cost more than they save).
pub fn purge_preview_proxy_cache(cache_dir: &Path) -> DomainResult<PreviewCacheSweep> {
    sweep_preview_proxy_cache(
        cache_dir,
        &PreviewCachePolicy {
            max_entries: 0,
            max_total_bytes: 0,
            // Zero age reclaims every temp, not just the 6-hour-stale orphans.
            stale_tmp_max_age: Duration::ZERO,
        },
        None,
    )
}

/// Bumped whenever the on-disk waveform cache layout changes; a file written by an
/// older build is treated as a miss and rewritten instead of decoded.
/// v2: peaks are now normalized by a robust high percentile instead of the global
/// maximum, so a cached v1 row (flattened by one loud transient) is never re-served.
const WAVEFORM_CACHE_VERSION: u32 = 2;

/// The bucket-peak percentile [`compute_waveform_peaks`] normalizes against. A single
/// loud transient (a mic click, a door slam, a clipped sample) no longer sets the scale
/// for the whole lane: buckets are divided by this high percentile of the raw bucket
/// peaks and clamped, so the loudest buckets saturate at 1.0 while normal speech keeps
/// a readable height. At 0.98 a handful of outlier buckets in a 64–256-bucket lane
/// cannot move the reference; on tiny bucket counts the index collapses onto the
/// maximum, preserving the old behaviour exactly.
const WAVEFORM_NORMALIZE_PERCENTILE: f32 = 0.98;

/// Pure bucket-peak computation + robust normalization for [`FfmpegMediaExtractor::extract_waveform_peaks`],
/// split out so the normalization rule is unit-testable without decoding a media file.
///
/// `pcm` is 16kHz mono; each bucket holds the maximum absolute sample of its slice.
/// The returned peaks are in `[0.0, 1.0]`, normalized by the
/// [`WAVEFORM_NORMALIZE_PERCENTILE`] percentile of the raw bucket peaks (clamped, so
/// outlier buckets saturate at 1.0 instead of squashing everything else toward zero).
fn compute_waveform_peaks(pcm: &[f32], num_buckets: usize) -> Vec<f32> {
    let mut peaks = vec![0.0_f32; num_buckets];
    if pcm.is_empty() || num_buckets == 0 {
        return peaks;
    }
    let len = pcm.len();
    for (slot, p) in peaks.iter_mut().enumerate() {
        let start = (slot * len) / num_buckets;
        let mut end = ((slot + 1) * len) / num_buckets;
        if end <= start {
            end = (start + 1).min(len);
        }
        *p = pcm[start..end]
            .iter()
            .fold(0.0_f32, |acc, &sample| acc.max(sample.abs()));
    }

    let global_max = peaks.iter().copied().fold(0.0_f32, f32::max);
    if global_max <= 0.0 {
        return peaks;
    }
    let mut sorted = peaks.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let ref_idx = (((num_buckets - 1) as f32) * WAVEFORM_NORMALIZE_PERCENTILE).round() as usize;
    let reference = sorted[ref_idx.min(num_buckets - 1)].max(0.0);
    // A reference of 0 (pathological) falls back to the global maximum, the historical scale.
    let scale = if reference > 0.0 {
        reference
    } else {
        global_max
    };
    for p in &mut peaks {
        *p = (*p / scale).clamp(0.0, 1.0);
    }
    peaks
}

/// On-disk payload of a cached waveform peak row.
///
/// The media file's size and mtime are stored *inside* the payload rather than in the
/// file name, so one media path always owns exactly one `waveform_<hash>.json` file:
/// re-encoding a clip, or reopening the Studio at a different bucket count, overwrites
/// the same file instead of orphaning a new one. Cache growth is therefore bounded by
/// the number of distinct media paths ever opened, at a few KB each.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct WaveformCacheFile {
    version: u32,
    media_path: String,
    size_bytes: u64,
    mtime_nanos: u64,
    num_buckets: usize,
    peaks: Vec<f32>,
}

fn waveform_cache_key(media_path: &str) -> String {
    fnv1a_128_hex(&[media_path.as_bytes()])
}

fn waveform_cache_path(cache_dir: &Path, media_path: &str) -> PathBuf {
    cache_dir.join(format!("waveform_{}.json", waveform_cache_key(media_path)))
}

/// `(size, mtime_nanos)` stamp of a media file, used to invalidate a cached waveform row
/// when the source is replaced. `None` when the file cannot be stat'd.
fn media_stamp(media_path: &str) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(media_path).ok()?;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    Some((meta.len(), mtime_nanos))
}

/// Returns the cached peaks for `media` only when the cache file was written by the
/// current layout *and* still describes this exact media file at this exact bucket
/// count. Anything else — missing file, corrupt JSON, replaced media, a stale bucket
/// count, a peak outside `[0.0, 1.0]` — is a miss, never a wrong picture.
fn load_cached_waveform_peaks(
    cache_dir: &Path,
    media: &MediaRef,
    num_buckets: usize,
) -> Option<Vec<f32>> {
    let (size_bytes, mtime_nanos) = media_stamp(&media.path)?;
    let raw = std::fs::read(waveform_cache_path(cache_dir, &media.path)).ok()?;
    let cached: WaveformCacheFile = serde_json::from_slice(&raw).ok()?;
    if cached.version != WAVEFORM_CACHE_VERSION {
        return None;
    }
    if cached.media_path != media.path {
        return None;
    }
    if cached.size_bytes != size_bytes || cached.mtime_nanos != mtime_nanos {
        return None;
    }
    if cached.num_buckets != num_buckets || cached.peaks.len() != num_buckets {
        return None;
    }
    if !cached
        .peaks
        .iter()
        .all(|p| p.is_finite() && (0.0..=1.0).contains(p))
    {
        return None;
    }
    Some(cached.peaks)
}

/// Best-effort cache write: a cache directory that cannot be created or a temp file
/// that cannot be renamed simply means the next open recomputes the peaks, so no
/// write failure is ever surfaced as an extraction failure.
fn store_cached_waveform_peaks(
    cache_dir: &Path,
    media: &MediaRef,
    num_buckets: usize,
    peaks: &[f32],
) {
    let Some((size_bytes, mtime_nanos)) = media_stamp(&media.path) else {
        return;
    };
    let payload = WaveformCacheFile {
        version: WAVEFORM_CACHE_VERSION,
        media_path: media.path.clone(),
        size_bytes,
        mtime_nanos,
        num_buckets,
        peaks: peaks.to_vec(),
    };
    let Ok(json) = serde_json::to_vec(&payload) else {
        return;
    };
    if std::fs::create_dir_all(cache_dir).is_err() {
        return;
    }
    let tmp_path = cache_dir.join(format!(
        ".waveform_{}_{}.tmp.json",
        waveform_cache_key(&media.path),
        Uuid::new_v4()
    ));
    if std::fs::write(&tmp_path, &json).is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return;
    }
    // Atomic swap: a reader either sees the old row or the new one, never a torn file.
    if std::fs::rename(&tmp_path, waveform_cache_path(cache_dir, &media.path)).is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
}

/// Smart Proxy Offloading & local media extraction interface.
/// Native implementations will bind AVFoundation (Apple), MediaExtractor (Android),
/// and symphonia / LGPL FFmpeg (Desktop).
pub trait MediaExtractor: Send + Sync {
    fn probe_media(&self, path: &Path) -> DomainResult<MediaRef>;
    fn extract_pcm_16k(&self, media: &MediaRef) -> DomainResult<Vec<f32>>;
    fn build_opus_proxy(&self, media: &MediaRef, spec: &AudioProxySpec) -> DomainResult<Vec<u8>>;
    fn build_vision_proxy(&self, media: &MediaRef, spec: &VideoProxySpec) -> DomainResult<Vec<u8>>;
    fn slice_audio_clip(
        &self,
        media: &MediaRef,
        start_ms: u64,
        end_ms: u64,
    ) -> DomainResult<Vec<u8>>;
}

/// Environment override for the `ffmpeg` executable: a non-empty value replaces the bare
/// `ffmpeg` PATH lookup for every media operation, so a custom or bundled install can be
/// pointed at without rebuilding.
pub const FFMPEG_BIN_ENV: &str = "TINYCUT_FFMPEG_BIN";
/// Environment override for the `ffprobe` executable (see [`FFMPEG_BIN_ENV`]).
pub const FFPROBE_BIN_ENV: &str = "TINYCUT_FFPROBE_BIN";

/// Resolves one toolchain binary from its environment override: the value is trimmed, an
/// unset/empty/blank value falls back to the bare PATH name, so a stray `TINYCUT_FFMPEG_BIN=`
/// never turns every media call into a spawn of the empty string.
fn resolve_toolchain_bin(env_value: Option<String>, fallback: &str) -> String {
    env_value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// Prepares a one-shot `ffmpeg` invocation: `-nostdin` (as the first argument) keeps ffmpeg
/// itself from ever reaching for the terminal, and an explicit `/dev/null` stdin guarantees the
/// child cannot inherit the app's console — or a launcher's still-open pipe — where an
/// interactive prompt (a missing `-y`, a keypress confirmation) would block the export or let
/// ffmpeg swallow the user's keystrokes. Every batch `ffmpeg` call in TinyCut is a pure
/// transformation with no user to answer, so all of them go through here. The raw-video frame
/// writer keeps its piped stdin — that pipe *is* its frame feed — and never uses this helper.
fn ffmpeg_one_shot(bin: &str) -> Command {
    let mut cmd = Command::new(bin);
    cmd.arg("-nostdin").stdin(Stdio::null());
    cmd
}

/// Detaches stdin from a one-shot tool call that cannot take `-nostdin` — `ffprobe` rejects it
/// as an unknown option, and the shared `-version` diagnostic runs either binary — so the child
/// still never inherits the caller's console.
fn detached_stdin(mut cmd: Command) -> Command {
    cmd.stdin(Stdio::null());
    cmd
}

/// Maps a process-spawn failure to an actionable [`DomainError`]: a missing binary names the
/// environment override that can point TinyCut at it, so a machine without FFmpeg on PATH
/// reads as install-or-configure instructions instead of a bare `os error 2`.
fn toolchain_spawn_error(bin: &str, env_key: &str, e: &io::Error) -> DomainError {
    if e.kind() == io::ErrorKind::NotFound {
        DomainError::Media(format!(
            "{bin} executable not found: install FFmpeg (https://ffmpeg.org) and keep it on PATH, or set {env_key} to its full path"
        ))
    } else {
        DomainError::Media(format!("failed to spawn {bin}: {e}"))
    }
}

/// Resolution state of one configured toolchain binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainBinaryStatus {
    /// The configured binary name or path exactly as TinyCut would spawn it.
    pub bin: String,
    /// `true` when the binary can be located: a configured path that exists, or a bare name
    /// found on `PATH`.
    pub resolved: bool,
    /// First line of `<bin> -version`, when the binary spawned and exited successfully.
    pub version: Option<String>,
}

/// Snapshot of both halves of the FFmpeg toolchain, for a diagnostics surface that can
/// explain a media failure before the user hits one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FfmpegToolchainStatus {
    pub ffmpeg: ToolchainBinaryStatus,
    pub ffprobe: ToolchainBinaryStatus,
}

/// `true` when `bin` is locatable: an explicit path (contains a separator) must exist as a
/// file; a bare name is searched across every `PATH` directory.
fn find_toolchain_on_path(bin: &str) -> bool {
    if bin.contains('/') || bin.contains('\\') {
        return Path::new(bin).is_file();
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(bin).is_file())
}

fn probe_toolchain_version(bin: &str) -> Option<String> {
    let output = detached_stdin(Command::new(bin))
        .arg("-version")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
}

/// Desktop LGPL FFmpeg / ffprobe media extractor.
#[derive(Debug, Clone)]
pub struct FfmpegMediaExtractor {
    pub ffmpeg_bin: String,
    pub ffprobe_bin: String,
}

impl Default for FfmpegMediaExtractor {
    /// Builds the extractor from [`FFMPEG_BIN_ENV`] / [`FFPROBE_BIN_ENV`] when set,
    /// otherwise from the bare `ffmpeg` / `ffprobe` PATH names.
    fn default() -> Self {
        Self {
            ffmpeg_bin: resolve_toolchain_bin(std::env::var(FFMPEG_BIN_ENV).ok(), "ffmpeg"),
            ffprobe_bin: resolve_toolchain_bin(std::env::var(FFPROBE_BIN_ENV).ok(), "ffprobe"),
        }
    }
}

impl FfmpegMediaExtractor {
    /// Reports whether each configured binary can be found and captures its version banner.
    /// A missing binary surfaces here as `resolved: false` instead of only later, as a spawn
    /// failure inside an unrelated media operation.
    pub fn toolchain_status(&self) -> FfmpegToolchainStatus {
        let status_for = |bin: &str| ToolchainBinaryStatus {
            bin: bin.to_string(),
            resolved: find_toolchain_on_path(bin),
            version: probe_toolchain_version(bin),
        };
        FfmpegToolchainStatus {
            ffmpeg: status_for(&self.ffmpeg_bin),
            ffprobe: status_for(&self.ffprobe_bin),
        }
    }
}

#[derive(Debug, Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    format: Option<FfprobeFormat>,
}

#[derive(Debug, Deserialize)]
struct FfprobeDisposition {
    attached_pic: Option<u8>,
}

#[derive(Debug, Deserialize)]
struct FfprobeSideData {
    rotation: Option<i32>,
}

#[derive(Debug, Deserialize)]
struct FfprobeStreamTags {
    rotate: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    r_frame_rate: Option<String>,
    avg_frame_rate: Option<String>,
    disposition: Option<FfprobeDisposition>,
    #[serde(default)]
    side_data_list: Vec<FfprobeSideData>,
    tags: Option<FfprobeStreamTags>,
}

impl FfprobeStream {
    fn is_attached_pic(&self) -> bool {
        self.disposition
            .as_ref()
            .and_then(|d| d.attached_pic)
            .unwrap_or(0)
            != 0
    }

    fn rotation_degrees(&self) -> i32 {
        if let Some(rot) = self.side_data_list.iter().find_map(|sd| sd.rotation) {
            return rot;
        }
        self.tags
            .as_ref()
            .and_then(|t| t.rotate.as_deref())
            .and_then(|s| s.trim().parse::<i32>().ok())
            .unwrap_or(0)
    }
}

/// The one container reading that every path stamping or verifying a `MediaRef` shares: the
/// first non-attached-picture video stream, with a 90°/270° display matrix applied — the
/// orientation FFmpeg's auto-rotating decode emits — and both frame rates capped at
/// [`MAX_PROBED_VIDEO_FPS`]. A mistagged average must not be ingested into the workspace ref,
/// because `resolve_export_fps` trusts a ref's own fps verbatim and would otherwise feed the
/// mistag straight into the CFR resampler on every later export. `None` = no usable video
/// stream: callers map it to an unprobed ref, never to a guessed reading.
fn video_stream_reading(parsed: &FfprobeOutput) -> Option<(u32, u32, f32)> {
    let video = parsed
        .streams
        .iter()
        .find(|s| s.codec_type.as_deref() == Some("video") && !s.is_attached_pic())?;
    let raw_w = video.width.unwrap_or(0);
    let raw_h = video.height.unwrap_or(0);
    let rot = video.rotation_degrees().abs() % 180;
    // FFmpeg auto-rotates decoded video frames according to displaymatrix/rotate tags.
    let (w, h) = if rot == 90 {
        (raw_h, raw_w)
    } else {
        (raw_w, raw_h)
    };
    let avg =
        parse_fps(video.avg_frame_rate.as_deref()).filter(|&rate| rate <= MAX_PROBED_VIDEO_FPS);
    let r_fps =
        parse_fps(video.r_frame_rate.as_deref()).filter(|&rate| rate <= MAX_PROBED_VIDEO_FPS);
    Some((w, h, avg.or(r_fps).unwrap_or(30.0)))
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
}

fn parse_fps(rate: Option<&str>) -> Option<f32> {
    let raw = rate?;
    if let Some((num, den)) = raw.split_once('/') {
        let n: f32 = num.parse().ok()?;
        let d: f32 = den.parse().ok()?;
        if d > 0.0 && n > 0.0 {
            return Some(n / d);
        }
        None
    } else {
        let val: f32 = raw.parse().ok()?;
        (val > 0.0).then_some(val)
    }
}

impl FfmpegMediaExtractor {
    pub fn new(ffmpeg_bin: impl Into<String>, ffprobe_bin: impl Into<String>) -> Self {
        Self {
            ffmpeg_bin: ffmpeg_bin.into(),
            ffprobe_bin: ffprobe_bin.into(),
        }
    }

    fn run_ffmpeg_bytes(&self, args: &[&str]) -> DomainResult<Vec<u8>> {
        let output = ffmpeg_one_shot(&self.ffmpeg_bin)
            .args(args)
            .output()
            .map_err(|e| toolchain_spawn_error(&self.ffmpeg_bin, FFMPEG_BIN_ENV, &e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(DomainError::Media(format!(
                "ffmpeg exited with {}: {}",
                output.status,
                stderr.trim()
            )));
        }
        Ok(output.stdout)
    }

    /// Streams sampled RGBA video frames one frame at a time via a piped `ffmpeg` child process,
    /// keeping memory O(1) with respect to video duration.
    ///
    /// Like the burn-in stream, a mistagged-dimensions ref is refused by
    /// [`Self::refuse_mistagged_dims`] before the child spawns: the `scale=` filter would
    /// otherwise stretch the decode to the ref's declared aspect and the detectors would run on
    /// the distorted image.
    pub fn stream_sampled_frames_rgba(
        &self,
        media: &MediaRef,
        sample_fps: f32,
        max_width: u32,
    ) -> DomainResult<SampledFrameStream> {
        if media.width == 0 || media.height == 0 {
            return Err(DomainError::Media("media has no video dimensions".into()));
        }
        if !sample_fps.is_finite() || sample_fps <= 0.0 {
            return Err(DomainError::Media(
                "sample_fps must be positive and finite".into(),
            ));
        }
        // The same pixels defence the burn-in stream carries: a mistagged-dimensions ref would
        // stretch the decode to the ref's declared aspect and the detectors would run on the
        // distorted image — a missed face is an unblurred face.
        self.refuse_mistagged_dims(media, "before scanning")?;
        let effective_max_w = if max_width == 0 {
            media.width
        } else {
            max_width
        };
        let target_w = media.width.min(effective_max_w).max(2) & !1;
        let target_h = (((media.height as f64) * (target_w as f64) / (media.width as f64)).round()
            as u32)
            .max(2)
            & !1;
        // Avoid duplicating frames (and inflating frame_index) when source FPS < sample_fps.
        let effective_sample_fps = if media.fps.is_finite() && media.fps > 0.0 {
            sample_fps.min(media.fps)
        } else {
            sample_fps
        };
        let vf = format!("fps={effective_sample_fps:.6},scale={target_w}:{target_h}");

        let mut child = ffmpeg_one_shot(&self.ffmpeg_bin)
            .args([
                "-v",
                "error",
                "-i",
                &media.path,
                "-vf",
                &vf,
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "pipe:1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| toolchain_spawn_error(&self.ffmpeg_bin, FFMPEG_BIN_ENV, &e))?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| DomainError::Media("failed to open ffmpeg stdout pipe".into()))?;
        let frame_bytes = (target_w as usize) * (target_h as usize) * 4;
        let frame_step = if media.fps.is_finite() && media.fps > 0.0 {
            (media.fps as f64 / effective_sample_fps as f64).max(1.0)
        } else {
            1.0
        };

        Ok(SampledFrameStream {
            child,
            reader: BufReader::new(stdout),
            width: target_w,
            height: target_h,
            frame_bytes,
            frame_step,
            yielded_count: 0,
            finished: false,
            effective_fps: if media.fps.is_finite() && media.fps > 0.0 {
                media.fps
            } else {
                0.0
            },
        })
    }

    /// Best-effort probe of a file's average video frame rate: `avg_frame_rate` first, then
    /// `r_frame_rate`, with [`MAX_PROBED_VIDEO_FPS`] applied to **both** readings so a
    /// mis-tagged stream cannot make a CFR filter synthesize an unbounded frame count.
    /// A rate above the cap reads as unknown and the next-best reading answers, so a
    /// mistagged `avg_frame_rate` of `90000/1` falls through to a sane `r_frame_rate`
    /// instead of driving `-vf fps=90000`.
    ///
    /// `None` means *unknown* — a missing or broken `ffprobe`, an unreadable file, or a stream
    /// that reports no usable rate (`0/0` on some variable-frame-rate captures) — never an
    /// error: callers that already have a rate fallback ([`UNPROBED_FPS_FALLBACK`]) treat it
    /// as "use the fallback", the same verdict a failed rate parse gets at ingest.
    pub fn probe_video_stream_fps(&self, path: &Path) -> Option<f32> {
        let path_str = path.to_str()?;
        let out = detached_stdin(Command::new(&self.ffprobe_bin))
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=avg_frame_rate,r_frame_rate",
                "-of",
                "default=noprint_wrappers=1",
                path_str,
            ])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut avg = None;
        let mut base = None;
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("avg_frame_rate=") {
                avg = parse_fps(Some(v.trim())).filter(|&rate| rate <= MAX_PROBED_VIDEO_FPS);
            } else if let Some(v) = line.strip_prefix("r_frame_rate=") {
                base = parse_fps(Some(v.trim())).filter(|&rate| rate <= MAX_PROBED_VIDEO_FPS);
            }
        }
        avg.filter(|f| f.is_finite() && *f > 0.0)
            .or(base)
            .filter(|f| f.is_finite() && *f > 0.0)
    }

    /// Streams full-resolution, CFR-normalized RGBA video frames one frame at a time for burn-in export.
    ///
    /// The one frame-rate rule shared by every export path that stamps frames by index: the
    /// media ref's own `fps` when that is a usable number, otherwise a fresh
    /// [`Self::probe_video_stream_fps`] reading of the container, otherwise
    /// [`UNPROBED_FPS_FALLBACK`]. Never `0` and never the source's native pace: a 25 fps
    /// source exported through an `fps: 0` workspace ref must still CFR-normalize at a rate
    /// the writer downstream encodes at, or keep-span decisions run against the wrong clock
    /// and the audio track drifts further out of sync at every cut.
    ///
    /// "Usable" also means **within [`MAX_PROBED_VIDEO_FPS`]**. This function is the last line
    /// of defence for the CFR frame-count guard: the rate it returns is the one
    /// [`Self::stream_all_frames_rgba`] feeds straight into `-vf fps=`, so an over-cap rate
    /// here synthesizes an unbounded frame count (the "export that never finishes and fills
    /// the disk" bomb the cap exists to prevent). The cap is applied at ingest
    /// ([`Self::probe_media`]) and at probe time ([`Self::probe_video_stream_fps`]), but a
    /// MediaRef does not have to come from either — the web project importer accepts a file's
    /// `fps` verbatim, so a hand-edited or mistagged project (`fps: 90000`) would otherwise
    /// reach this branch and win. An over-cap ref fps therefore reads as *unknown* and falls
    /// through to a fresh container probe (which recovers the true rate when the container is
    /// sane) and then the shared fallback — the same verdict a mistagged container reading
    /// gets, so the guard fires on the value that actually drives CFR, not just on the probe.
    ///
    /// Every frame-index consumer — the burn-in decode stream ([`Self::stream_all_frames_rgba`]),
    /// the alpha-mask matte export, and the cut-EDL timecodes — must resolve the rate through
    /// this one function. Resolving it separately per path is how a mask once drifted 20%
    /// against its burn-in video: the stream probed the container (25 fps) while the matte
    /// caller fell back to a bare 30 fps for the same unprobed ref.
    pub fn resolve_export_fps(&self, media: &MediaRef) -> f32 {
        if media.fps.is_finite()
            && media.fps > 0.0
            && media.fps <= MAX_PROBED_VIDEO_FPS
        {
            media.fps
        } else {
            self.probe_video_stream_fps(Path::new(&media.path))
                .unwrap_or(UNPROBED_FPS_FALLBACK)
        }
    }

    /// The display dimensions a fresh [`Self::probe_media`] would stamp for `path` — the same
    /// single reading ([`video_stream_reading`]), minus the rate. `None` means *unknown*: an
    /// unrunnable ffprobe, an unreadable file, or a video stream with no usable dimensions.
    /// Callers verifying a persisted ref against this must read unknown as "cannot check",
    /// never as a mismatch — a missing ffprobe must not break an export whose ref is fine.
    fn probe_video_stream_dims(&self, path: &Path) -> Option<(u32, u32)> {
        let path_str = path.to_str()?;
        let output = detached_stdin(Command::new(&self.ffprobe_bin))
            .args([
                "-v",
                "error",
                "-print_format",
                "json",
                "-show_format",
                "-show_streams",
                path_str,
            ])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let parsed: FfprobeOutput = serde_json::from_slice(&output.stdout).ok()?;
        let (w, h, _) = video_stream_reading(&parsed)?;
        // A stream reporting no usable dimensions reads as unknown, like every other probe
        // failure: the zero-dimension export guards already refuse such a ref outright.
        if w == 0 || h == 0 {
            None
        } else {
            Some((w, h))
        }
    }

    /// Refuses a media ref whose recorded display dimensions contradict a fresh container probe.
    ///
    /// The one pixels defence shared by both decode choke points — the burn-in stream
    /// ([`Self::stream_all_frames_rgba`]) and the sampled scan stream
    /// ([`Self::stream_sampled_frames_rgba`]): the rawvideo pipe carries no header and the
    /// sampled stream's `scale=` filter stretches to the ref's declared aspect, so a ref whose
    /// dimensions were hand-edited, carried over from an older workspace, or predate a same-path
    /// file replacement corrupts the decode either way — a sheared export, or a distorted scan
    /// whose detectors lose recall on exactly the shapes they exist to catch. Best-effort like
    /// every other probe-backed check: an unrunnable ffprobe reads as *unknown* and must never
    /// break a flow whose ref is fine. Rotation-aware for free — the reading is
    /// [`Self::probe_video_stream_dims`], the same display dimensions `probe_media` stamps fresh
    /// refs with.
    fn refuse_mistagged_dims(&self, media: &MediaRef, purpose: &str) -> DomainResult<()> {
        if let Some((actual_w, actual_h)) = self.probe_video_stream_dims(Path::new(&media.path))
            && (actual_w != media.width || actual_h != media.height)
        {
            return Err(DomainError::Media(format!(
                "{}'s video stream is {actual_w}x{actual_h} but the project records {}x{}; \
                 re-import the media so its dimensions are refreshed {purpose}",
                media.path, media.width, media.height
            )));
        }
        Ok(())
    }

    /// The `-vf fps=` normalization is **always** applied, at [`Self::resolve_export_fps`]'s
    /// rate. [`SampledFrameStream::effective_fps`] reports the rate actually applied so the
    /// writer downstream encodes at exactly the rate `frame_index` counts.
    pub fn stream_all_frames_rgba(&self, media: &MediaRef) -> DomainResult<SampledFrameStream> {
        if media.width == 0 || media.height == 0 {
            return Err(DomainError::Media("media has no video dimensions".into()));
        }

        // The rawvideo pipe carries no header: the `frame_bytes` computed from the media ref
        // below are the only thing keeping the stream aligned, so a ref whose width/height was
        // hand-edited, carried over from an older workspace, or predates a same-path file
        // replacement misaligns every frame after the first — the export "succeeds" and writes
        // a garbled video. The fps cap defends the ref-supplied *rate* this way; this defends
        // the ref-supplied *pixels*.
        self.refuse_mistagged_dims(media, "before exporting")?;

        let effective_fps = self.resolve_export_fps(media);

        let mut args: Vec<String> =
            vec!["-v".into(), "error".into(), "-i".into(), media.path.clone()];
        args.extend(["-vf".into(), format!("fps={effective_fps:.6}")]);
        args.extend([
            "-f".into(),
            "rawvideo".into(),
            "-pix_fmt".into(),
            "rgba".into(),
            "pipe:1".into(),
        ]);

        let mut child = ffmpeg_one_shot(&self.ffmpeg_bin)
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| toolchain_spawn_error(&self.ffmpeg_bin, FFMPEG_BIN_ENV, &e))?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| DomainError::Media("failed to open ffmpeg stdout pipe".into()))?;
        let frame_bytes = (media.width as usize) * (media.height as usize) * 4;

        Ok(SampledFrameStream {
            child,
            reader: BufReader::new(stdout),
            width: media.width,
            height: media.height,
            frame_bytes,
            frame_step: 1.0,
            yielded_count: 0,
            finished: false,
            effective_fps,
        })
    }

    /// Extracts sampled RGBA video frames for Vision Privacy Shield keyframe analysis.
    /// Backwards-compatible wrapper that collects from `stream_sampled_frames_rgba`.
    pub fn extract_sampled_frames_rgba(
        &self,
        media: &MediaRef,
        sample_fps: f32,
        max_width: u32,
    ) -> DomainResult<Vec<DecodedFrame>> {
        self.stream_sampled_frames_rgba(media, sample_fps, max_width)?
            .collect()
    }

    /// Generates (and caches by deterministic hash of path + file size + mtime) a
    /// WebView-compatible MP4 preview proxy (`H.264 yuv420p + AAC + faststart`, max width 1280px).
    /// Writes atomically via a temporary file + rename, and sweeps the cache back within
    /// [`PreviewCachePolicy::default`] first so repeated re-encodes cannot grow it without bound.
    pub fn build_preview_proxy(&self, media: &MediaRef, cache_dir: &Path) -> DomainResult<PathBuf> {
        self.build_preview_proxy_with_policy(media, cache_dir, &PreviewCachePolicy::default())
    }

    /// [`Self::build_preview_proxy`] with an explicit cache policy.
    ///
    /// The sweep runs before encoding so the disk is reclaimed *before* the new proxy is
    /// written, and `final_path` is protected so the file about to be returned (already
    /// present on a cache hit) is never evicted underneath the caller.
    pub fn build_preview_proxy_with_policy(
        &self,
        media: &MediaRef,
        cache_dir: &Path,
        policy: &PreviewCachePolicy,
    ) -> DomainResult<PathBuf> {
        let meta = std::fs::metadata(&media.path)
            .map_err(|e| DomainError::Media(format!("failed to stat media {}: {e}", media.path)))?;
        let file_size = meta.len();
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);

        let key = fnv1a_128_hex(&[
            media.path.as_bytes(),
            &file_size.to_le_bytes(),
            &mtime_nanos.to_le_bytes(),
        ]);

        std::fs::create_dir_all(cache_dir).map_err(|e| {
            DomainError::Media(format!(
                "failed to create preview cache dir {}: {e}",
                cache_dir.display()
            ))
        })?;

        let final_path = cache_dir.join(format!("preview_{key}.mp4"));

        // Best-effort housekeeping: a proxy that fails to evict is still a working proxy,
        // so a sweep error must never fail the build.
        let _ = sweep_preview_proxy_cache(cache_dir, policy, Some(&final_path));

        if std::fs::metadata(&final_path)
            .map(|m| m.is_file() && m.len() > 0)
            .unwrap_or(false)
        {
            return Ok(final_path);
        }

        let tmp_path = cache_dir.join(format!(".preview_{key}_{}.tmp.mp4", Uuid::new_v4()));
        let tmp_str = tmp_path
            .to_str()
            .ok_or_else(|| DomainError::Media("non-UTF-8 preview proxy temp path".into()))?;

        let output = ffmpeg_one_shot(&self.ffmpeg_bin)
            .args([
                "-y",
                "-v",
                "error",
                "-i",
                &media.path,
                "-vf",
                "scale='trunc(min(1280,iw)/2)*2':-2",
                "-pix_fmt",
                "yuv420p",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "24",
                "-movflags",
                "+faststart",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
                "-f",
                "mp4",
                tmp_str,
            ])
            .output()
            .map_err(|e| {
                let _ = std::fs::remove_file(&tmp_path);
                toolchain_spawn_error(&self.ffmpeg_bin, FFMPEG_BIN_ENV, &e)
            })?;

        if !output.status.success() {
            let _ = std::fs::remove_file(&tmp_path);
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(DomainError::Media(format!(
                "ffmpeg preview proxy exited with {}: {}",
                output.status,
                stderr.trim()
            )));
        }

        std::fs::rename(&tmp_path, &final_path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            DomainError::Media(format!(
                "failed to finalize preview proxy {}: {e}",
                final_path.display()
            ))
        })?;

        Ok(final_path)
    }

    /// Computes `num_buckets` normalized peak amplitudes in `[0.0, 1.0]` from 16kHz mono PCM
    /// for real timeline waveform rendering.
    pub fn extract_waveform_peaks(
        &self,
        media: &MediaRef,
        num_buckets: usize,
    ) -> DomainResult<Vec<f32>> {
        if num_buckets == 0 {
            return Ok(Vec::new());
        }
        let pcm = self.extract_pcm_16k(media)?;
        Ok(compute_waveform_peaks(&pcm, num_buckets))
    }

    /// [`Self::extract_waveform_peaks`] with a persistent on-disk cache in `cache_dir`
    /// (the same directory the preview proxies live in).
    ///
    /// Reopening a project otherwise re-decodes the whole audio track through ffmpeg for
    /// every Studio launch; the cache makes the second and later opens a single small JSON
    /// read. A row is reused only when it still matches the media file's size, mtime, and
    /// requested bucket count exactly, so a replaced clip or a new bucket count can never
    /// paint a stale waveform. Cache writes are best-effort: a failure to write leaves the
    /// computed peaks intact and only costs the next open its hit.
    pub fn extract_waveform_peaks_cached(
        &self,
        media: &MediaRef,
        num_buckets: usize,
        cache_dir: &Path,
    ) -> DomainResult<Vec<f32>> {
        if num_buckets == 0 {
            return Ok(Vec::new());
        }
        if let Some(peaks) = load_cached_waveform_peaks(cache_dir, media, num_buckets) {
            return Ok(peaks);
        }
        let peaks = self.extract_waveform_peaks(media, num_buckets)?;
        store_cached_waveform_peaks(cache_dir, media, num_buckets, &peaks);
        Ok(peaks)
    }

    /// Returns `true` if `path` contains at least one audio stream according to `ffprobe`.
    /// Best-effort audio-stream check: a probe that could not run (missing
    /// `ffprobe`, unreadable file) reads as `false`. Exports that include or
    /// drop the audio track use [`FfmpegMediaExtractor::audio_stream_presence`],
    /// which surfaces a failed probe instead.
    pub fn has_audio_stream(&self, path: &Path) -> bool {
        probe_has_audio_stream(&self.ffprobe_bin, path)
    }

    /// Strict audio-stream check: `Ok(Some(codec))` when the file has an audio
    /// stream, `Ok(None)` when `ffprobe` confirmed it has none, and `Err` when
    /// the probe itself could not run — never a silent "no audio" for a
    /// failed probe.
    pub fn audio_stream_presence(&self, path: &Path) -> DomainResult<Option<String>> {
        probe_audio_stream_presence(&self.ffprobe_bin, path)
    }

    /// Opens a streaming `FrameVideoWriter` configured with this extractor's `ffmpeg` binary.
    pub fn open_video_writer(
        &self,
        width: u32,
        height: u32,
        fps: f32,
        audio_source: Option<&Path>,
        output_path: &Path,
    ) -> DomainResult<FrameVideoWriter> {
        self.open_video_writer_with_audio_redactions(
            width,
            height,
            fps,
            audio_source,
            &[],
            output_path,
        )
    }

    /// Opens a streaming `FrameVideoWriter` with optional spoken PII audio redactions (mute/beep).
    pub fn open_video_writer_with_audio_redactions(
        &self,
        width: u32,
        height: u32,
        fps: f32,
        audio_source: Option<&Path>,
        audio_redactions: &[AudioRedactRange],
        output_path: &Path,
    ) -> DomainResult<FrameVideoWriter> {
        self.open_video_writer_with_audio_redactions_and_keep_ranges(
            width,
            height,
            fps,
            audio_source,
            audio_redactions,
            &[],
            output_path,
        )
    }

    /// Opens a streaming `FrameVideoWriter` with optional spoken PII audio redactions AND Smart
    /// Auto-Cut `keep_ranges_ms` audio trimming/concatenation.
    #[allow(clippy::too_many_arguments)]
    pub fn open_video_writer_with_audio_redactions_and_keep_ranges(
        &self,
        width: u32,
        height: u32,
        fps: f32,
        audio_source: Option<&Path>,
        audio_redactions: &[AudioRedactRange],
        keep_ranges_ms: &[(u64, u64)],
        output_path: &Path,
    ) -> DomainResult<FrameVideoWriter> {
        // Strict presence check (never a silent "no audio" for a failed probe): this writer
        // decides whether the export includes or drops the audio track, exactly the case
        // [`probe_audio_stream_presence`] documents must refuse rather than guess.
        let audio_with_probe = match audio_source {
            Some(path) => Some((path, probe_audio_stream_presence(&self.ffprobe_bin, path)?)),
            None => None,
        };
        FrameVideoWriter::new_with_audio_redactions_inner(
            &self.ffmpeg_bin,
            width,
            height,
            fps,
            audio_with_probe,
            audio_redactions,
            keep_ranges_ms,
            output_path,
        )
    }

    /// Opens a streaming transparent alpha-channel overlay video writer (`.mov` PNG/RGBA or `.webm` VP9/YUVA).
    pub fn open_alpha_mask_writer(
        &self,
        width: u32,
        height: u32,
        fps: f32,
        output_path: &Path,
    ) -> DomainResult<FrameVideoWriter> {
        FrameVideoWriter::new_alpha_mask(&self.ffmpeg_bin, width, height, fps, output_path)
    }

    /// Exports a Smart Auto-Cut jump-cut MP4 containing only `keep_ranges_ms`, optionally applying
    /// `audio_redactions` (in source timeline coordinates) before trimming and concatenating.
    ///
    /// The audio track is included when the source really has one: the `ffprobe` presence check
    /// distinguishes a confirmed silent file from a probe that could not run, and a failed probe
    /// (missing `ffprobe`, unreadable file) refuses the export with an actionable error instead
    /// of silently shipping a video with its audio dropped.
    pub fn export_smart_cut_video(
        &self,
        media: &MediaRef,
        keep_ranges_ms: &[(u64, u64)],
        audio_redactions: &[AudioRedactRange],
        output_path: &Path,
    ) -> DomainResult<PathBuf> {
        if media.width == 0 || media.height == 0 {
            return Err(DomainError::Media(
                "export_smart_cut_video requires a video stream (non-zero width/height)".into(),
            ));
        }
        // The one keep-plan rule for every export path — normalize, then the shared frame
        // floor (`apply_keep_range_frame_floor`) — with the rate resolved through the same
        // one rule (`resolve_export_fps`) as the burn-in stream and the matte. Reading the raw
        // `media.fps` here once collapsed the floor to 1 ms for an unprobed ref (`fps: 0`),
        // letting the jump-cut export accept sub-frame keep plans every other path drops —
        // concatenating empty video segments or shipping audio-only slivers.
        let valid_ranges = apply_keep_range_frame_floor(keep_ranges_ms, self.resolve_export_fps(media));
        if valid_ranges.is_empty() {
            return Err(DomainError::Media(
                "export_smart_cut_video requires at least one valid keep range".into(),
            ));
        }

        let output_str = output_path
            .to_str()
            .ok_or_else(|| DomainError::Media("non-UTF-8 output path".into()))?;
        if let Some(parent) = output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                DomainError::Media(format!(
                    "failed to create output directory {}: {e}",
                    parent.display()
                ))
            })?;
        }

        // A probe that cannot run is an error, not "no audio": silently
        // dropping the audio track of a video-with-audio is worse than
        // refusing the export with an actionable message.
        let has_audio = self
            .audio_stream_presence(Path::new(&media.path))
            .map_err(|e| {
                DomainError::Media(format!(
                    "cannot decide whether {} keeps its audio track: {e}",
                    media.path
                ))
            })?
            .is_some();
        let k = valid_ranges.len();
        let mut filter_parts: Vec<String> = Vec::new();
        let mut audio_base = "[0:a]".to_string();

        if has_audio {
            if let Some(audio_filter) = build_audio_redaction_filter_for(
                "[0:a]",
                "[ared]",
                audio_redactions,
                AUDIO_REDACT_ZERO_LEAK_PAD_MS,
            ) {
                filter_parts.push(audio_filter);
                audio_base = "[ared]".to_string();
            } else {
                filter_parts.push("[0:a]asetpts=PTS-STARTPTS[anorm]".into());
                audio_base = "[anorm]".to_string();
            }
            if k > 1 {
                let split_labels: String = (0..k).map(|i| format!("[asrc{i}]")).collect();
                filter_parts.push(format!("{audio_base}asplit={k}{split_labels}"));
            }
        }

        filter_parts.push("[0:v]setpts=PTS-STARTPTS[vnorm]".into());
        if k > 1 {
            let vsplit_labels: String = (0..k).map(|i| format!("[vsrc{i}]")).collect();
            filter_parts.push(format!("[vnorm]split={k}{vsplit_labels}"));
        }

        for (i, &(start_ms, end_ms)) in valid_ranges.iter().enumerate() {
            let start_s = start_ms as f64 / 1000.0;
            let end_s = end_ms as f64 / 1000.0;
            let vin = if k > 1 {
                format!("[vsrc{i}]")
            } else {
                "[vnorm]".to_string()
            };
            filter_parts.push(format!(
                "{vin}trim=start={start_s:.6}:end={end_s:.6},setpts=PTS-STARTPTS[v{i}]"
            ));
            if has_audio {
                let audio_in = if k > 1 {
                    format!("[asrc{i}]")
                } else {
                    audio_base.clone()
                };
                filter_parts.push(format!(
                    "{audio_in}atrim=start={start_s:.6}:end={end_s:.6},asetpts=PTS-STARTPTS[a{i}]"
                ));
            }
        }

        let needs_even_pad = !media.width.is_multiple_of(2) || !media.height.is_multiple_of(2);
        let v_concat_pad = if needs_even_pad { "[vcat]" } else { "[vout]" };
        if has_audio {
            let concat_inputs: String = (0..k).map(|i| format!("[v{i}][a{i}]")).collect();
            filter_parts.push(format!(
                "{concat_inputs}concat=n={k}:v=1:a=1{v_concat_pad}[aout]"
            ));
        } else {
            let concat_inputs: String = (0..k).map(|i| format!("[v{i}]")).collect();
            filter_parts.push(format!("{concat_inputs}concat=n={k}:v=1:a=0{v_concat_pad}"));
        }
        if needs_even_pad {
            filter_parts.push("[vcat]pad=ceil(iw/2)*2:ceil(ih/2)*2[vout]".into());
        }

        let filter_complex = filter_parts.join(";");
        let mut args: Vec<String> = vec![
            "-y".into(),
            "-v".into(),
            "error".into(),
            "-i".into(),
            media.path.clone(),
            "-filter_complex".into(),
            filter_complex,
            "-map".into(),
            "[vout]".into(),
        ];
        if has_audio {
            args.extend(["-map".into(), "[aout]".into()]);
        }
        args.extend([
            "-c:v".into(),
            "libx264".into(),
            "-preset".into(),
            "veryfast".into(),
            "-crf".into(),
            "18".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
        ]);
        if has_audio {
            args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
        }
        args.extend(["-movflags".into(), "+faststart".into(), output_str.into()]);

        let output = ffmpeg_one_shot(&self.ffmpeg_bin)
            .args(&args)
            .output()
            .map_err(|e| toolchain_spawn_error(&self.ffmpeg_bin, FFMPEG_BIN_ENV, &e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(DomainError::Media(format!(
                "ffmpeg smart-cut export exited with {}: {}",
                output.status,
                stderr.trim()
            )));
        }

        Ok(output_path.to_path_buf())
    }

    /// Exports the keep ranges of an **audio-only** file (podcast / music bed / voice memo) with
    /// the same Smart Auto-Cut + spoken-PII censor semantics as [`export_smart_cut_video`]: every
    /// keep range is trimmed from the source audio, redaction ranges are beeped/muted with the
    /// zero-leak padding applied before the trim, and the ranges are concatenated into one file.
    ///
    /// The output codec follows the output file's extension: `.mp3` → LAME, `.m4a`/`.mp4`/`.aac`
    /// → AAC, `.wav` → PCM; anything else is refused up front instead of failing inside ffmpeg.
    /// A file whose audio absence `ffprobe` **confirmed** is refused before any encoding work;
    /// a probe that could not run (missing `ffprobe`, unreadable file) is surfaced as its own
    /// actionable error, never mislabeled "no audio stream".
    pub fn export_smart_cut_audio(
        &self,
        media: &MediaRef,
        keep_ranges_ms: &[(u64, u64)],
        audio_redactions: &[AudioRedactRange],
        output_path: &Path,
    ) -> DomainResult<PathBuf> {
        // Only a *confirmed* absence of an audio stream is refused here; a
        // probe that could not run is surfaced as its own actionable error
        // instead of mislabeling it "no audio stream".
        match self.audio_stream_presence(Path::new(&media.path)) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err(DomainError::Media(
                    "export_smart_cut_audio requires a file with an audio stream".into(),
                ));
            }
            Err(e) => return Err(e),
        }

        let output_ext = output_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        let codec_args: &[&str] = match output_ext.as_str() {
            "mp3" => &["-c:a", "libmp3lame", "-b:a", "192k"],
            "m4a" | "mp4" | "aac" => &["-c:a", "aac", "-b:a", "192k"],
            "wav" => &["-c:a", "pcm_s16le"],
            _ => {
                return Err(DomainError::Media(format!(
                    "unsupported audio export extension '.{output_ext}': use .mp3, .m4a, .mp4, .aac, or .wav"
                )));
            }
        };

        // The one keep-plan rule for every export path: an unsorted or overlapping plan is
        // sorted and merged here too, so the audio concat can never play an overlapping span
        // twice or splice segments out of order — and the shared frame floor drops the same
        // sub-frame slivers the jump-cut *video* export drops, so one project produces one
        // timeline in both formats. An audio-only ref has no video stream to probe, so the
        // rate resolves through the same chain (`resolve_export_fps`) to the shared fallback.
        let valid_ranges =
            apply_keep_range_frame_floor(keep_ranges_ms, self.resolve_export_fps(media));
        if valid_ranges.is_empty() {
            return Err(DomainError::Media(
                "export_smart_cut_audio requires at least one valid keep range".into(),
            ));
        }

        let output_str = output_path
            .to_str()
            .ok_or_else(|| DomainError::Media("non-UTF-8 output path".into()))?;
        if let Some(parent) = output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                DomainError::Media(format!(
                    "failed to create output directory {}: {e}",
                    parent.display()
                ))
            })?;
        }

        // Censor first (on source timestamps, with the zero-leak margin), then trim each keep
        // range from the redacted audio so a beep can never survive inside a kept span.
        let mut filter_parts: Vec<String> = Vec::new();
        let mut audio_base = "[0:a]".to_string();
        if let Some(audio_filter) = build_audio_redaction_filter_for(
            "[0:a]",
            "[ared]",
            audio_redactions,
            AUDIO_REDACT_ZERO_LEAK_PAD_MS,
        ) {
            filter_parts.push(audio_filter);
            audio_base = "[ared]".to_string();
        }

        let k = valid_ranges.len();
        if k > 1 {
            let split_labels: String = (0..k).map(|i| format!("[asrc{i}]")).collect();
            filter_parts.push(format!("{audio_base}asplit={k}{split_labels}"));
        }
        for (i, &(start_ms, end_ms)) in valid_ranges.iter().enumerate() {
            let start_s = start_ms as f64 / 1000.0;
            let end_s = end_ms as f64 / 1000.0;
            let audio_in = if k > 1 {
                format!("[asrc{i}]")
            } else {
                audio_base.clone()
            };
            filter_parts.push(format!(
                "{audio_in}atrim=start={start_s:.6}:end={end_s:.6},asetpts=PTS-STARTPTS[a{i}]"
            ));
        }
        let concat_inputs: String = (0..k).map(|i| format!("[a{i}]")).collect();
        filter_parts.push(format!("{concat_inputs}concat=n={k}:v=0:a=1[aout]"));

        let mut args: Vec<String> = vec![
            "-y".into(),
            "-v".into(),
            "error".into(),
            "-i".into(),
            media.path.clone(),
            "-filter_complex".into(),
            filter_parts.join(";"),
            "-map".into(),
            "[aout]".into(),
        ];
        args.extend(codec_args.iter().map(|a| a.to_string()));
        if matches!(output_ext.as_str(), "m4a" | "mp4") {
            args.extend(["-movflags".into(), "+faststart".into()]);
        }
        args.push(output_str.into());

        let output = ffmpeg_one_shot(&self.ffmpeg_bin)
            .args(&args)
            .output()
            .map_err(|e| toolchain_spawn_error(&self.ffmpeg_bin, FFMPEG_BIN_ENV, &e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(DomainError::Media(format!(
                "ffmpeg smart-cut audio export exited with {}: {}",
                output.status,
                stderr.trim()
            )));
        }

        Ok(output_path.to_path_buf())
    }

    /// Extracts a single decoded RGBA frame at `frame_index`, downscaled to at most `max_width`
    /// while preserving aspect ratio (with even dimensions).
    pub fn extract_single_frame_rgba(
        &self,
        media: &MediaRef,
        frame_index: u64,
        max_width: u32,
    ) -> DomainResult<DecodedFrame> {
        if media.width == 0 || media.height == 0 {
            return Err(DomainError::Media("media has no video dimensions".into()));
        }
        let effective_max_w = if max_width == 0 {
            media.width
        } else {
            max_width
        };
        let target_w = media.width.min(effective_max_w).max(2) & !1;
        let target_h = (((media.height as f64) * (target_w as f64) / (media.width as f64)).round()
            as u32)
            .max(2)
            & !1;

        // The frame-index→timestamp conversion rides the one shared rate rule too: an unprobed
        // ref must seek at the container's probed rate, never a bare 30 fps fallback — the same
        // per-path divergence that once made a matte drift 20% against its burn-in video. A
        // wrong clock here seeks the whitelist-face embedding and the hard-negative crop to the
        // wrong frame of an unprobed ref (a stranger's face, or bare background).
        let fps = self.resolve_export_fps(media) as f64;
        let secs = frame_index as f64 / fps;
        let secs_str = format!("{secs:.6}");
        let vf = format!("scale={target_w}:{target_h}");

        let rgba = self.run_ffmpeg_bytes(&[
            "-v",
            "error",
            "-ss",
            &secs_str,
            "-i",
            &media.path,
            "-frames:v",
            "1",
            "-vf",
            &vf,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ])?;

        let expected_bytes = (target_w as usize) * (target_h as usize) * 4;
        if rgba.len() != expected_bytes {
            return Err(DomainError::Media(format!(
                "extracted single frame byte length {} does not match expected {}",
                rgba.len(),
                expected_bytes
            )));
        }

        Ok(DecodedFrame {
            frame_index,
            width: target_w,
            height: target_h,
            rgba,
        })
    }
}

impl MediaExtractor for FfmpegMediaExtractor {
    fn probe_media(&self, path: &Path) -> DomainResult<MediaRef> {
        let path_str = path
            .to_str()
            .ok_or_else(|| DomainError::Media("non-UTF-8 media path".into()))?;
        let output = detached_stdin(Command::new(&self.ffprobe_bin))
            .args([
                "-v",
                "error",
                "-print_format",
                "json",
                "-show_format",
                "-show_streams",
                path_str,
            ])
            .output()
            .map_err(|e| toolchain_spawn_error(&self.ffprobe_bin, FFPROBE_BIN_ENV, &e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(DomainError::Media(format!(
                "ffprobe failed: {}",
                stderr.trim()
            )));
        }

        let parsed: FfprobeOutput = serde_json::from_slice(&output.stdout)
            .map_err(|e| DomainError::Media(format!("invalid ffprobe json: {e}")))?;

        // The stream reading borrows all of `parsed`, so it runs before the `format` field is
        // partially moved out for the duration below.
        let (width, height, fps) = video_stream_reading(&parsed).unwrap_or((0, 0, 0.0));

        let duration_ms = parsed
            .format
            .and_then(|f| f.duration)
            .and_then(|d| d.parse::<f64>().ok())
            .map(|secs| (secs * 1000.0).round() as u64)
            .unwrap_or(0);

        Ok(MediaRef {
            id: Uuid::new_v4(),
            path: path_str.to_string(),
            duration_ms,
            width,
            height,
            fps,
        })
    }

    fn extract_pcm_16k(&self, media: &MediaRef) -> DomainResult<Vec<f32>> {
        let bytes = self.run_ffmpeg_bytes(&[
            "-v",
            "error",
            "-i",
            &media.path,
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-f",
            "f32le",
            "pipe:1",
        ])?;

        let samples = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect();
        Ok(samples)
    }

    fn build_opus_proxy(&self, media: &MediaRef, spec: &AudioProxySpec) -> DomainResult<Vec<u8>> {
        let ar = spec.sample_rate_hz.to_string();
        let ac = spec.channels.to_string();
        let bitrate = format!("{}k", spec.bitrate_kbps);
        self.run_ffmpeg_bytes(&[
            "-v",
            "error",
            "-i",
            &media.path,
            "-vn",
            "-ac",
            &ac,
            "-ar",
            &ar,
            "-c:a",
            "libopus",
            "-b:a",
            &bitrate,
            "-f",
            "ogg",
            "pipe:1",
        ])
    }

    fn build_vision_proxy(&self, media: &MediaRef, spec: &VideoProxySpec) -> DomainResult<Vec<u8>> {
        let vf = format!(
            "fps={:.3},scale=-2:'trunc(min(ih\\,{})/2)*2'",
            spec.target_fps, spec.max_height
        );
        self.run_ffmpeg_bytes(&[
            "-v",
            "error",
            "-i",
            &media.path,
            "-an",
            "-vf",
            &vf,
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "28",
            "-movflags",
            "frag_keyframe+empty_moov",
            "-f",
            "mp4",
            "pipe:1",
        ])
    }

    fn slice_audio_clip(
        &self,
        media: &MediaRef,
        start_ms: u64,
        end_ms: u64,
    ) -> DomainResult<Vec<u8>> {
        if end_ms <= start_ms {
            return Err(DomainError::Media(
                "end_ms must be greater than start_ms".into(),
            ));
        }
        let start_s = format!("{:.3}", start_ms as f64 / 1000.0);
        let dur_s = format!("{:.3}", (end_ms - start_ms) as f64 / 1000.0);
        self.run_ffmpeg_bytes(&[
            "-v",
            "error",
            "-ss",
            &start_s,
            "-t",
            &dur_s,
            "-i",
            &media.path,
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "libopus",
            "-b:a",
            "48k",
            "-f",
            "ogg",
            "pipe:1",
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_extract_pcm_and_slice_with_ffmpeg() {
        let tmp_wav = std::env::temp_dir().join(format!("tinycut_test_{}.wav", Uuid::new_v4()));
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                tmp_wav.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg must be installed to run media-engine tests");
        assert!(status.success());

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor
            .probe_media(&tmp_wav)
            .expect("probe should succeed");
        assert!(media.duration_ms >= 900 && media.duration_ms <= 1100);

        let pcm = extractor
            .extract_pcm_16k(&media)
            .expect("pcm extraction should succeed");
        assert!(pcm.len() >= 15_000 && pcm.len() <= 17_000);

        let proxy = extractor
            .build_opus_proxy(&media, &AudioProxySpec::default())
            .expect("opus proxy should succeed");
        assert!(proxy.starts_with(b"OggS"));

        let clip = extractor
            .slice_audio_clip(&media, 100, 600)
            .expect("slice should succeed");
        assert!(clip.starts_with(b"OggS"));

        let _ = std::fs::remove_file(&tmp_wav);
    }

    /// RMS amplitude of 16 kHz mono PCM inside `[from_ms, to_ms)`.
    fn rms_window(pcm: &[f32], from_ms: u64, to_ms: u64) -> f32 {
        const SAMPLE_RATE: usize = 16_000;
        let start = (from_ms as usize * SAMPLE_RATE) / 1000;
        let end = (((to_ms as usize * SAMPLE_RATE) / 1000).min(pcm.len())).max(start);
        if end <= start {
            return 0.0;
        }
        let sum_sq: f64 = pcm[start..end]
            .iter()
            .map(|&v| f64::from(v) * f64::from(v))
            .sum();
        (sum_sq / (end - start) as f64).sqrt() as f32
    }

    fn generate_test_video(path: &Path, width: u32, height: u32, fps: u32, duration_s: u32) {
        let src = format!("testsrc=duration={duration_s}:size={width}x{height}:rate={fps}");
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &src,
                "-f",
                "lavfi",
                "-i",
                &format!("sine=frequency=440:duration={duration_s}"),
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
                path.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg must be installed to generate test video");
        assert!(status.success(), "ffmpeg failed to generate test video");
    }

    #[test]
    fn stream_sampled_and_all_frames_from_generated_video() {
        let tmp_mp4 = std::env::temp_dir().join(format!("tinycut_stream_{}.mp4", Uuid::new_v4()));
        generate_test_video(&tmp_mp4, 160, 120, 10, 1);

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor
            .probe_media(&tmp_mp4)
            .expect("probe should succeed");
        assert_eq!(media.width, 160);
        assert_eq!(media.height, 120);

        // Stream sampled frames at 5fps, max width 80
        let stream = extractor
            .stream_sampled_frames_rgba(&media, 5.0, 80)
            .expect("stream_sampled_frames_rgba should succeed");
        assert_eq!(stream.width(), 80);
        assert_eq!(stream.height(), 60);

        let mut streamed_count = 0usize;
        for frame_res in stream {
            let frame = frame_res.expect("frame decode should succeed");
            assert_eq!(frame.width, 80);
            assert_eq!(frame.height, 60);
            assert_eq!(frame.rgba.len(), 80 * 60 * 4);
            streamed_count += 1;
        }
        assert!(
            (4..=6).contains(&streamed_count),
            "expected ~5 sampled frames, got {streamed_count}"
        );

        // Verify backwards-compatible extract_sampled_frames_rgba collects the same count
        let collected = extractor
            .extract_sampled_frames_rgba(&media, 5.0, 80)
            .expect("extract_sampled_frames_rgba should succeed");
        assert_eq!(collected.len(), streamed_count);

        // Verify early drop cleanly terminates child process
        {
            let mut early_stream = extractor
                .stream_all_frames_rgba(&media)
                .expect("stream_all_frames_rgba should succeed");
            let first = early_stream
                .next()
                .expect("should yield first frame")
                .expect("first frame should decode");
            assert_eq!(first.frame_index, 0);
            assert_eq!(first.width, 160);
            assert_eq!(first.height, 120);
            assert_eq!(first.rgba.len(), 160 * 120 * 4);
        }

        // Verify full-fps stream yields all frames
        let all_frames: Vec<DecodedFrame> = extractor
            .stream_all_frames_rgba(&media)
            .expect("stream_all_frames_rgba should succeed")
            .collect::<DomainResult<Vec<_>>>()
            .expect("all frames should decode");
        assert!(
            (8..=12).contains(&all_frames.len()),
            "expected ~10 full frames, got {}",
            all_frames.len()
        );

        let _ = std::fs::remove_file(&tmp_mp4);
    }

    /// An unprobed media ref (`fps: 0`/NaN from an older workspace build) must not silently
    /// decode at the source's native pace: `stream_all_frames_rgba` CFR-normalizes at the
    /// container's probed rate and reports it, so the burn-in writer downstream stamps frames
    /// at exactly the rate `frame_index` counts.
    #[test]
    fn stream_all_frames_rgba_cfr_normalizes_a_media_ref_with_unprobed_fps() {
        let tmp_mp4 = std::env::temp_dir().join(format!("tinycut_unprobed_fps_{}.mp4", Uuid::new_v4()));
        generate_test_video(&tmp_mp4, 160, 120, 10, 2);

        let extractor = FfmpegMediaExtractor::default();
        let mut media = extractor
            .probe_media(&tmp_mp4)
            .expect("probe should succeed");
        assert_eq!(extractor.probe_video_stream_fps(&tmp_mp4), Some(10.0));

        for bad_fps in [0.0_f32, f32::NAN, -5.0] {
            media.fps = bad_fps;
            let stream = extractor
                .stream_all_frames_rgba(&media)
                .expect("stream should open even with an unprobed ref fps");
            assert!(
                (stream.effective_fps() - 10.0).abs() < 1e-3,
                "expected the probed 10 fps, got {}",
                stream.effective_fps()
            );
            let frames = stream
                .collect::<DomainResult<Vec<_>>>()
                .expect("frames should decode");
            assert!(
                (18..=22).contains(&frames.len()),
                "expected ~20 CFR frames for a 2s/10fps source, got {}",
                frames.len()
            );
            for (i, frame) in frames.iter().enumerate() {
                assert_eq!(frame.frame_index, i as u64, "frame indices must stay contiguous");
            }
        }

        let _ = std::fs::remove_file(&tmp_mp4);
    }

    /// When the container rate cannot be probed either (broken ffprobe), the stream must still
    /// CFR-normalize — at the shared 30 fps fallback — instead of emitting source-paced frames
    /// the writer would stamp at a different rate.
    #[test]
    fn stream_all_frames_rgba_falls_back_to_shared_30fps_when_the_probe_cannot_run() {
        let tmp_mp4 = std::env::temp_dir().join(format!("tinycut_no_probe_{}.mp4", Uuid::new_v4()));
        generate_test_video(&tmp_mp4, 160, 120, 10, 1);

        let extractor = FfmpegMediaExtractor::new("ffmpeg", "tinycut-definitely-not-ffprobe");
        assert_eq!(
            extractor.probe_video_stream_fps(&tmp_mp4),
            None,
            "a missing ffprobe must read as unknown, not an error"
        );

        let mut media = FfmpegMediaExtractor::default()
            .probe_media(&tmp_mp4)
            .expect("probe should succeed");
        media.fps = 0.0;

        // 1s of 10 fps source content must be resampled to ~30 CFR frames when the rate
        // cannot be probed, so the writer's 30 fps timestamps stay truthful.
        let stream = extractor
            .stream_all_frames_rgba(&media)
            .expect("stream should open with an unrunnable probe too");
        assert_eq!(stream.effective_fps(), UNPROBED_FPS_FALLBACK);
        let frames = stream
            .collect::<DomainResult<Vec<_>>>()
            .expect("frames should decode");
        assert!(
            (28..=32).contains(&frames.len()),
            "expected ~30 CFR-normalized frames, got {}",
            frames.len()
        );

        let _ = std::fs::remove_file(&tmp_mp4);
    }

    /// A workspace ref whose `width`/`height` was hand-edited, carried over from an older
    /// workspace build, or simply predates a same-path file replacement must not decode into a
    /// garbled export: the rawvideo pipe carries no header, so `frame_bytes` derived from the
    /// ref is the only thing keeping the stream aligned, and a disagreeing container silently
    /// shears every frame after the first while the export still "succeeds". The stream must
    /// refuse loudly — the same defence the ref-supplied fps already has at
    /// [`MAX_PROBED_VIDEO_FPS`], applied to the ref-supplied pixels.
    #[test]
    fn stream_all_frames_rgba_refuses_a_mistagged_ref_dimensions() {
        let tmp_mp4 =
            std::env::temp_dir().join(format!("tinycut_dims_mismatch_{}.mp4", Uuid::new_v4()));
        generate_test_video(&tmp_mp4, 160, 120, 10, 1);

        let extractor = FfmpegMediaExtractor::default();
        let mut media = extractor
            .probe_media(&tmp_mp4)
            .expect("probe should succeed");
        assert_eq!((media.width, media.height), (160, 120));

        // A hand-edited workspace JSON: the file is 160x120, the ref claims 640x360.
        media.width = 640;
        media.height = 360;
        match extractor.stream_all_frames_rgba(&media) {
            Ok(_) => panic!("a mistagged-dimensions ref must fail loudly, not decode garbage"),
            Err(e) => {
                let msg = e.to_string();
                assert!(
                    msg.contains("160x120"),
                    "the error must name the container's real dims: {msg}"
                );
                assert!(
                    msg.contains("640x360"),
                    "the error must name the recorded dims: {msg}"
                );
                assert!(msg.contains("re-import"), "the error must say how to fix it: {msg}");
            }
        }

        let _ = std::fs::remove_file(&tmp_mp4);
    }

    /// The scan-side decode choke point must carry the same pixels defence as the export side:
    /// a mistagged-dimensions ref makes the `scale=` filter stretch the decode to the ref's
    /// declared aspect, so the detectors run on a distorted image and lose recall on exactly the
    /// shapes they exist to catch — a missed face is an unblurred face. The scan must refuse the
    /// ref loudly instead of scanning a stretched copy.
    #[test]
    fn stream_sampled_frames_rgba_refuses_a_mistagged_ref_dimensions() {
        let tmp_mp4 = std::env::temp_dir()
            .join(format!("tinycut_scan_dims_mismatch_{}.mp4", Uuid::new_v4()));
        generate_test_video(&tmp_mp4, 160, 120, 10, 1);

        let extractor = FfmpegMediaExtractor::default();
        let mut media = extractor
            .probe_media(&tmp_mp4)
            .expect("probe should succeed");
        assert_eq!((media.width, media.height), (160, 120));

        // A hand-edited workspace JSON: the file is 160x120, the ref claims 640x360.
        media.width = 640;
        media.height = 360;
        match extractor.stream_sampled_frames_rgba(&media, 6.0, 320) {
            Ok(_) => panic!("a mistagged-dimensions ref must fail loudly, not scan a stretched copy"),
            Err(e) => {
                let msg = e.to_string();
                assert!(
                    msg.contains("160x120"),
                    "the error must name the container's real dims: {msg}"
                );
                assert!(
                    msg.contains("640x360"),
                    "the error must name the recorded dims: {msg}"
                );
                assert!(msg.contains("re-import"), "the error must say how to fix it: {msg}");
            }
        }

        let _ = std::fs::remove_file(&tmp_mp4);
    }

    /// The scan-side dims guard is best-effort like every other probe-backed check: an unrunnable
    /// ffprobe reads as *unknown* and must never break a scan whose ref is fine — even when the
    /// ref's dimensions are in fact mistagged, an undetectable mistag must not block the scan.
    #[test]
    fn stream_sampled_frames_rgba_dims_guard_tolerates_an_unrunnable_probe() {
        let tmp_mp4 =
            std::env::temp_dir().join(format!("tinycut_scan_no_probe_{}.mp4", Uuid::new_v4()));
        generate_test_video(&tmp_mp4, 160, 120, 10, 1);

        let extractor = FfmpegMediaExtractor::new("ffmpeg", "tinycut-definitely-not-ffprobe");
        let mut media = FfmpegMediaExtractor::default()
            .probe_media(&tmp_mp4)
            .expect("probe should succeed");
        media.width = 640;
        media.height = 360;

        let stream = extractor
            .stream_sampled_frames_rgba(&media, 5.0, 80)
            .expect("stream should open with an unrunnable probe too");
        assert_eq!(stream.width(), 80);

        let _ = std::fs::remove_file(&tmp_mp4);
    }

    /// [`video_stream_reading`] is the one container reading that stamps fresh refs (via
    /// `probe_media`) and verifies persisted ones (via `probe_video_stream_dims` → the
    /// `stream_all_frames_rgba` guard), so its rotation swap, attached-pic skip, and fps cap
    /// are contract, not implementation detail.
    #[test]
    fn video_stream_reading_applies_rotation_skips_attached_pics_and_caps_rates() {
        let reading = |json: &str| -> Option<(u32, u32, f32)> {
            let parsed: FfprobeOutput = serde_json::from_str(json).expect("valid ffprobe json");
            video_stream_reading(&parsed)
        };

        // A 90° display matrix decodes auto-rotated: the ref records portrait display dims.
        assert_eq!(
            reading(r#"{"streams":[{"codec_type":"video","width":1920,"height":1080,"side_data_list":[{"rotation":-90}],"avg_frame_rate":"30/1"}],"format":{}}"#),
            Some((1080, 1920, 30.0))
        );
        // 270° swaps the same way; 180° does not (dimensions unchanged).
        assert_eq!(
            reading(r#"{"streams":[{"codec_type":"video","width":1920,"height":1080,"tags":{"rotate":"270"}}],"format":{}}"#),
            Some((1080, 1920, 30.0))
        );
        assert_eq!(
            reading(r#"{"streams":[{"codec_type":"video","width":1920,"height":1080,"side_data_list":[{"rotation":180}]}],"format":{}}"#),
            Some((1920, 1080, 30.0))
        );
        // An album-art thumbnail stream ahead of the real video must not be read as the dims.
        assert_eq!(
            reading(r#"{"streams":[{"codec_type":"video","width":512,"height":512,"disposition":{"attached_pic":1}},{"codec_type":"video","width":640,"height":360,"avg_frame_rate":"25/1"}],"format":{}}"#),
            Some((640, 360, 25.0))
        );
        // An over-cap mistagged average falls through to the sane second reading, exactly as
        // `probe_media` always did.
        assert_eq!(
            reading(r#"{"streams":[{"codec_type":"video","width":320,"height":240,"avg_frame_rate":"90000/1","r_frame_rate":"30/1"}],"format":{}}"#),
            Some((320, 240, 30.0))
        );
        // An audio-only container has no video reading at all.
        assert_eq!(reading(r#"{"streams":[{"codec_type":"audio"}],"format":{}}"#), None);
    }

    /// The `stream_all_frames_rgba` dims guard must read the container exactly the way
    /// `probe_media` stamps refs — display-matrix rotation included — or every rotated phone
    /// clip (stored landscape, displayed portrait) would be refused as a "mistag" on export.
    /// A ref matching the rotated reading passes; the pre-rotation storage dims a hand-edit
    /// would carry are refused loudly.
    #[cfg(unix)]
    #[test]
    fn stream_all_frames_rgba_dims_guard_is_rotation_aware() {
        let (dir, script) = write_fake_ffprobe(
            r#"{"streams":[{"codec_type":"video","width":1920,"height":1080,"side_data_list":[{"rotation":-90}],"avg_frame_rate":"30/1"}],"format":{}}"#,
        );
        let extractor = FfmpegMediaExtractor::new("ffmpeg", script.to_str().unwrap());
        let media_path = "/tmp/tinycut-rotated-phone.mp4";
        let media_ref = |w: u32, h: u32| MediaRef {
            id: Uuid::new_v4(),
            path: media_path.to_string(),
            duration_ms: 1_000,
            width: w,
            height: h,
            fps: 30.0,
        };

        // The display dims `probe_media` would stamp for this container.
        assert_eq!(
            extractor.probe_video_stream_dims(std::path::Path::new(media_path)),
            Some((1080, 1920))
        );
        assert!(
            extractor
                .stream_all_frames_rgba(&media_ref(1080, 1920))
                .is_ok(),
            "a portrait ref matching the rotated container reading must not be refused"
        );

        // The pre-rotation storage dims: the guard refuses loudly.
        match extractor.stream_all_frames_rgba(&media_ref(1920, 1080)) {
            Ok(_) => panic!("a pre-rotation mistag must fail loudly, not decode garbage"),
            Err(e) => {
                let msg = e.to_string();
                assert!(msg.contains("1080x1920"), "error must name the real dims: {msg}");
                assert!(msg.contains("1920x1080"), "error must name the recorded dims: {msg}");
            }
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    /// [`Self::resolve_export_fps`] is the single frame-rate rule every frame-index export path
    /// (burn-in decode, alpha-mask matte, cut-EDL timecodes) must share: the ref's own fps when
    /// usable, else the container probe, else the shared fallback — the same verdict
    /// `stream_all_frames_rgba` applies, so a matte can never be resolved at a different rate
    /// than the video it mattes.
    #[test]
    fn resolve_export_fps_shares_one_rate_rule_across_every_frame_index_consumer() {
        let tmp_mp4 = std::env::temp_dir().join(format!("tinycut_resolve_fps_{}.mp4", Uuid::new_v4()));
        generate_test_video(&tmp_mp4, 160, 120, 10, 1);

        let extractor = FfmpegMediaExtractor::default();
        let mut media = extractor
            .probe_media(&tmp_mp4)
            .expect("probe should succeed");

        // A usable ref fps wins verbatim, probe never consulted.
        for good_fps in [30.0_f32, 23.976, 0.5] {
            media.fps = good_fps;
            assert_eq!(
                extractor.resolve_export_fps(&media),
                good_fps,
                "a usable ref fps must be preserved untouched"
            );
        }

        // An unprobed ref reads the container: the matte resolves the same 10 fps the burn-in
        // stream CFR-normalizes at, never the bare 30 fps fallback.
        for bad_fps in [0.0_f32, f32::NAN, -5.0] {
            media.fps = bad_fps;
            assert_eq!(
                extractor.resolve_export_fps(&media),
                10.0,
                "an unprobed ref must resolve the container's probed rate"
            );
        }

        // Only when the probe itself cannot run does the shared fallback answer.
        let blind = FfmpegMediaExtractor::new("ffmpeg", "tinycut-definitely-not-ffprobe");
        media.fps = 0.0;
        assert_eq!(
            blind.resolve_export_fps(&media),
            UNPROBED_FPS_FALLBACK,
            "an unrunnable probe must fall back to the shared rate"
        );
        media.path = "/tmp/tinycut-definitely-missing.mp4".into();
        assert_eq!(
            extractor.resolve_export_fps(&media),
            UNPROBED_FPS_FALLBACK,
            "a missing file must read as unknown rate, not an error"
        );

        let _ = std::fs::remove_file(&tmp_mp4);
    }

    /// The CFR frame-count guard must fire on the rate that actually drives `-vf fps=`, not
    /// only on the probe: a MediaRef whose `fps` was persisted over the cap reaches
    /// [`Self::resolve_export_fps`] verbatim (the web project importer accepts a file's `fps`
    /// with nothing but a `> 0` check, so a hand-edited or mistagged `fps: 90000` project is a
    /// real input). An over-cap ref fps must read as *unknown* — a sane container recovers its
    /// true rate, an unsane one falls to the shared fallback — never an unbounded CFR frame
    /// count, which is exactly the "export that never finishes and fills the disk" bomb
    /// [`MAX_PROBED_VIDEO_FPS`] exists to prevent.
    #[cfg(unix)]
    #[test]
    fn resolve_export_fps_caps_an_over_cap_ref_fps_before_it_reaches_the_cfr_resampler() {
        let media_path = std::path::Path::new("/tmp/tinycut-overcap-ref.mp4");
        let media_ref = |fps: f32| MediaRef {
            id: Uuid::new_v4(),
            path: media_path.to_str().unwrap().to_string(),
            duration_ms: 1_000,
            width: 320,
            height: 240,
            fps,
        };

        // A sane container recovers the true rate even though the ref fps is mistagged over
        // the cap: the over-cap ref reads as unknown and the probe answers 25, instead of the
        // ref's 90000 winning and feeding `-vf fps=90000`.
        let (dir, script) = write_fake_ffprobe("avg_frame_rate=25/1\nr_frame_rate=25/1");
        let extractor = FfmpegMediaExtractor::new("ffmpeg", script.to_str().unwrap());
        assert_eq!(
            extractor.resolve_export_fps(&media_ref(90_000.0)),
            25.0,
            "an over-cap ref fps must fall through to the container's true rate, not win verbatim"
        );

        // A container that is mistagged too reads as unknown, so the shared fallback answers
        // instead of an unbounded rate.
        let (dir2, script2) =
            write_fake_ffprobe("avg_frame_rate=90000/1\nr_frame_rate=90000/1");
        let blind = FfmpegMediaExtractor::new("ffmpeg", script2.to_str().unwrap());
        assert_eq!(
            blind.resolve_export_fps(&media_ref(1.0e9)),
            UNPROBED_FPS_FALLBACK,
            "an over-cap ref fps against an unsane container must read as unknown, not an unbounded rate"
        );

        // A legitimate rate exactly at the cap is still usable and preserved verbatim: the cap
        // is a ceiling on mistags, not a reason to distrust a sane ref.
        assert_eq!(
            extractor.resolve_export_fps(&media_ref(MAX_PROBED_VIDEO_FPS)),
            MAX_PROBED_VIDEO_FPS,
            "a rate at the cap is usable and must be preserved untouched"
        );

        for d in [dir, dir2] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// Writes an executable fake `ffprobe` shell script that echoes a fixed body, so the
    /// probe paths can be exercised against a mistagged container without crafting a real
    /// file whose metadata misbehaves.
    #[cfg(unix)]
    fn write_fake_ffprobe(body: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tinycut_fake_ffprobe_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir for fake ffprobe");
        let script = dir.join("fake-ffprobe.sh");
        std::fs::write(&script, format!("#!/bin/sh\ncat <<'TINYCUT_EOF'\n{body}\nTINYCUT_EOF\n"))
            .expect("write fake ffprobe");
        let mut perms = std::fs::metadata(&script).expect("stat fake ffprobe").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).expect("chmod fake ffprobe");
        (dir, script)
    }

    /// A mistagged container rate must not survive the probe: `avg_frame_rate` is the
    /// *preferred* reading, so a sanity cap guarding only the `r_frame_rate` fallback never
    /// fires on the value actually fed to `-vf fps=` — a VFR capture tagged `90000/1` would
    /// make the CFR filter synthesize 90,000 frames per second of media and the export
    /// would never finish. The cap must guard both readings.
    #[cfg(unix)]
    #[test]
    fn probe_video_stream_fps_caps_a_mistagged_average_rate_on_both_readings() {
        let media_path = std::path::Path::new("/tmp/tinycut-mistagged.mp4");

        // A mistagged average falls through to the sane r_frame_rate instead of winning.
        let (dir, script) = write_fake_ffprobe("avg_frame_rate=90000/1\nr_frame_rate=30/1");
        let extractor = FfmpegMediaExtractor::new("ffmpeg", script.to_str().unwrap());
        assert_eq!(
            extractor.probe_video_stream_fps(media_path),
            Some(30.0),
            "a mistagged avg_frame_rate must be capped, not trusted verbatim"
        );

        // A legitimate rate at the cap passes through untouched.
        let (dir2, script) = write_fake_ffprobe("avg_frame_rate=240/1\nr_frame_rate=240/1");
        let extractor = FfmpegMediaExtractor::new("ffmpeg", script.to_str().unwrap());
        assert_eq!(
            extractor.probe_video_stream_fps(media_path),
            Some(MAX_PROBED_VIDEO_FPS)
        );

        // Both readings mistagged reads as unknown, so the shared fallback answers instead.
        let (dir3, script) = write_fake_ffprobe("avg_frame_rate=90000/1\nr_frame_rate=500/1");
        let extractor = FfmpegMediaExtractor::new("ffmpeg", script.to_str().unwrap());
        assert_eq!(
            extractor.probe_video_stream_fps(media_path),
            None,
            "a fully mistagged container must read as unknown, not an unbounded rate"
        );
        let media = MediaRef {
            id: Uuid::new_v4(),
            path: media_path.to_str().unwrap().to_string(),
            duration_ms: 1_000,
            width: 320,
            height: 240,
            fps: 0.0,
        };
        assert_eq!(
            extractor.resolve_export_fps(&media),
            UNPROBED_FPS_FALLBACK,
            "an unprobed ref against a mistagged container must resolve the shared fallback"
        );
        for d in [dir, dir2, dir3] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// The same cap must hold at ingest: `resolve_export_fps` trusts a ref's own fps
    /// verbatim, so a mistagged average that got persisted into the workspace would
    /// re-enter the CFR resampler on every later export even with the probe fixed.
    #[cfg(unix)]
    #[test]
    fn probe_media_ingest_caps_a_mistagged_average_rate() {
        let body = r#"{"streams":[{"codec_type":"video","width":320,"height":240,"avg_frame_rate":"90000/1","r_frame_rate":"30/1"}],"format":{"duration":"2.0"}}"#;
        let (dir, script) = write_fake_ffprobe(body);
        let extractor = FfmpegMediaExtractor::new("ffmpeg", script.to_str().unwrap());
        let media = extractor
            .probe_media(std::path::Path::new("/tmp/tinycut-mistagged.mp4"))
            .expect("probe should succeed against the fake ffprobe");
        assert_eq!(
            media.fps, 30.0,
            "ingest must cap a mistagged avg_frame_rate and fall through to r_frame_rate"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn waveform_normalization_survives_a_single_loud_transient() {
        // 64 buckets of 16 samples: alternating quiet/normal "speech" amplitudes,
        // with one bucket carrying a full-scale click (mic pop / door slam).
        let mut pcm = Vec::new();
        for b in 0..64usize {
            let amp = if b == 40 {
                1.0
            } else if b % 2 == 0 {
                0.2
            } else {
                0.35
            };
            for _ in 0..16 {
                pcm.push(amp);
            }
        }

        let peaks = compute_waveform_peaks(&pcm, 64);
        assert_eq!(peaks.len(), 64);
        assert!(peaks.iter().all(|&p| (0.0..=1.0).contains(&p)));

        // The click bucket saturates at 1.0 and stays the tallest bar.
        assert!((peaks[40] - 1.0).abs() < 1e-6);
        // Normal speech keeps a readable height instead of being flattened to
        // 0.2 / 1.0 = 0.2 and 0.35 by the old global-maximum normalization.
        for (b, &peak) in peaks.iter().enumerate() {
            if b == 40 {
                continue;
            }
            let expected = if b % 2 == 0 { 0.2_f32 } else { 0.35 };
            let scaled = expected / 0.35; // reference is the loudest normal bucket
            assert!(
                (peak - scaled).abs() < 1e-4,
                "bucket {b}: expected {scaled}, got {peak}"
            );
            assert!(peak >= 0.5, "bucket {b} flattened to {peak}");
        }
    }

    #[test]
    fn waveform_normalization_keeps_legacy_behaviour_for_uniform_and_silent_audio() {
        // Uniform speech-like peaks: every bucket equals the maximum, so the
        // percentile reference is the maximum itself and the loudest bucket is 1.0.
        let mut pcm = Vec::new();
        for b in 0..32usize {
            let amp = if b % 4 == 0 { 1.0 } else { 0.5 };
            for _ in 0..16 {
                pcm.push(amp);
            }
        }
        let peaks = compute_waveform_peaks(&pcm, 32);
        let max_peak = peaks.iter().copied().fold(0.0_f32, f32::max);
        assert!((max_peak - 1.0).abs() < 1e-6);
        for (b, p) in peaks.iter().enumerate() {
            let expected = if b % 4 == 0 { 1.0 } else { 0.5 };
            assert!((p - expected).abs() < 1e-6, "bucket {b}: {p}");
        }

        // Silence stays a flat zero lane.
        let silent = vec![0.0_f32; 640];
        assert!(
            compute_waveform_peaks(&silent, 64)
                .iter()
                .all(|&p| p == 0.0)
        );

        // More buckets than samples never panics: every bucket still gets a value.
        let sparse: Vec<f32> = (0..4).map(|i| i as f32 / 4.0).collect();
        let many = compute_waveform_peaks(&sparse, 16);
        assert_eq!(many.len(), 16);
        assert!(many.iter().all(|&p| (0.0..=1.0).contains(&p)));
        assert!((many.iter().copied().fold(0.0_f32, f32::max) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn extract_waveform_peaks_returns_expected_length_and_range() {
        let tmp_wav = std::env::temp_dir().join(format!("tinycut_peaks_{}.wav", Uuid::new_v4()));
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                tmp_wav.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg must be installed");
        assert!(status.success());

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor
            .probe_media(&tmp_wav)
            .expect("probe should succeed");

        let empty = extractor
            .extract_waveform_peaks(&media, 0)
            .expect("0 buckets should succeed");
        assert!(empty.is_empty());

        let peaks = extractor
            .extract_waveform_peaks(&media, 64)
            .expect("waveform peaks should succeed");
        assert_eq!(peaks.len(), 64);
        assert!(peaks.iter().all(|&p| (0.0..=1.0).contains(&p)));
        let max_peak = peaks.iter().copied().fold(0.0_f32, f32::max);
        assert!(
            (max_peak - 1.0).abs() < 1e-4,
            "expected normalized max 1.0, got {max_peak}"
        );

        let _ = std::fs::remove_file(&tmp_wav);
    }

    fn sample_media_ref(path: impl Into<String>) -> MediaRef {
        MediaRef {
            id: Uuid::new_v4(),
            path: path.into(),
            duration_ms: 1_000,
            width: 16,
            height: 16,
            fps: 30.0,
        }
    }

    #[test]
    fn waveform_cache_row_validates_stamp_buckets_and_payload() {
        let tmp_dir = std::env::temp_dir().join(format!("tinycut_wf_cache_{}", Uuid::new_v4()));
        let cache_dir = tmp_dir.join("proxies");
        let media_file = tmp_dir.join("clip.bin");
        std::fs::create_dir_all(&tmp_dir).unwrap();
        std::fs::write(&media_file, b"original bytes").unwrap();
        let media = sample_media_ref(media_file.to_string_lossy().into_owned());
        let row = waveform_cache_path(&cache_dir, &media.path);

        // Nothing cached yet is a miss, not an error.
        assert!(load_cached_waveform_peaks(&cache_dir, &media, 8).is_none());

        // A stored row round-trips exactly.
        let peaks: Vec<f32> = (0..8).map(|i| i as f32 / 8.0).collect();
        store_cached_waveform_peaks(&cache_dir, &media, 8, &peaks);
        assert_eq!(
            load_cached_waveform_peaks(&cache_dir, &media, 8),
            Some(peaks.clone())
        );

        // A different bucket count is a miss, never a wrongly-sized picture.
        assert!(load_cached_waveform_peaks(&cache_dir, &media, 16).is_none());

        // A row from an older layout version is rewritten, not trusted.
        let mut stale: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&row).unwrap()).unwrap();
        stale["version"] = serde_json::json!(WAVEFORM_CACHE_VERSION + 1);
        std::fs::write(&row, serde_json::to_vec(&stale).unwrap()).unwrap();
        assert!(load_cached_waveform_peaks(&cache_dir, &media, 8).is_none());

        // Peaks outside [0.0, 1.0] or of the wrong length are corrupt, not peaks.
        let mut tampered: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&row).unwrap()).unwrap();
        tampered["version"] = serde_json::json!(WAVEFORM_CACHE_VERSION);
        tampered["peaks"] = serde_json::json!([0.0, 1.5, 3.0, -0.2]);
        std::fs::write(&row, serde_json::to_vec(&tampered).unwrap()).unwrap();
        assert!(load_cached_waveform_peaks(&cache_dir, &media, 4).is_none());

        // Replacing the media file (size or content stamp changed) invalidates the row.
        store_cached_waveform_peaks(&cache_dir, &media, 8, &peaks);
        std::fs::write(&media_file, b"a different, longer set of bytes").unwrap();
        assert!(load_cached_waveform_peaks(&cache_dir, &media, 8).is_none());

        // A corrupt (non-JSON) row is a miss, not a panic.
        store_cached_waveform_peaks(&cache_dir, &media, 8, &peaks);
        std::fs::write(&row, b"{ not json").unwrap();
        assert!(load_cached_waveform_peaks(&cache_dir, &media, 8).is_none());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn extract_waveform_peaks_cached_hits_disk_and_invalidates_replaced_media() {
        let tmp_wav = std::env::temp_dir().join(format!("tinycut_wf_e2e_{}.wav", Uuid::new_v4()));
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                tmp_wav.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg must be installed");
        assert!(status.success());

        let cache_dir =
            std::env::temp_dir().join(format!("tinycut_wf_e2e_cache_{}", Uuid::new_v4()));
        let extractor = FfmpegMediaExtractor::default();
        let media = extractor
            .probe_media(&tmp_wav)
            .expect("probe should succeed");

        let first = extractor
            .extract_waveform_peaks_cached(&media, 64, &cache_dir)
            .expect("first extraction should succeed");
        assert_eq!(first.len(), 64);

        // Exactly one cache row and no leftover temp files.
        let names: Vec<String> = std::fs::read_dir(&cache_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 1, "expected one cache row, got {names:?}");
        assert!(names[0].starts_with("waveform_") && names[0].ends_with(".json"));

        // Plant a distinctive marker row with the *valid* stamp fields kept intact:
        // a call that comes back with the marker was served from disk, not recomputed.
        let row = cache_dir.join(&names[0]);
        let mut cached: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&row).unwrap()).unwrap();
        let marker: Vec<f32> = vec![0.5; 64];
        cached["peaks"] = serde_json::to_value(&marker).unwrap();
        std::fs::write(&row, serde_json::to_vec(&cached).unwrap()).unwrap();
        let served = extractor
            .extract_waveform_peaks_cached(&media, 64, &cache_dir)
            .expect("the planted row must validate");
        assert!(
            served.iter().all(|&p| (p - 0.5).abs() < 1e-6),
            "expected the cached marker row to be served from disk"
        );

        // A different bucket count is a miss: the row is never silently reused at the
        // wrong resolution — it recomputes and overwrites the same file.
        let rerolled = extractor
            .extract_waveform_peaks_cached(&media, 32, &cache_dir)
            .expect("recompute at a new bucket count should succeed");
        assert_eq!(rerolled.len(), 32);
        let rewritten: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&row).unwrap()).unwrap();
        assert_eq!(rewritten["num_buckets"], serde_json::json!(32));
        assert_eq!(
            std::fs::read_dir(&cache_dir).unwrap().count(),
            1,
            "the same media path keeps exactly one row"
        );

        std::fs::remove_file(&tmp_wav).unwrap();
        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn preview_cache_usage_counts_proxies_and_temps_but_not_waveform_rows() {
        let cache_dir = std::env::temp_dir().join(format!("tinycut_usage_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache_dir).unwrap();

        write_aged_cache_file(&cache_dir, "preview_aaaa.mp4", 1_000, hours(2));
        write_aged_cache_file(&cache_dir, "preview_bbbb.mp4", 2_500, hours(1));
        write_aged_cache_file(&cache_dir, ".preview_orphan.tmp.mp4", 300, hours(24));
        write_aged_cache_file(&cache_dir, ".waveform_orphan.tmp.json", 100, hours(24));
        write_aged_cache_file(&cache_dir, "waveform_real.json", 2_000, hours(1));

        let usage = preview_cache_usage(&cache_dir).unwrap();
        assert_eq!(usage.proxy_files, 2);
        assert_eq!(usage.proxy_bytes, 3_500);
        assert_eq!(usage.temp_files, 2);
        assert_eq!(usage.temp_bytes, 400);

        // A cache directory that never existed is an empty cache, not an error.
        let missing =
            std::env::temp_dir().join(format!("tinycut_usage_missing_{}", Uuid::new_v4()));
        let usage = preview_cache_usage(&missing).unwrap();
        assert_eq!(usage, PreviewCacheUsage::default());

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn purge_preview_proxy_cache_empties_proxies_and_temps_but_keeps_waveform_rows() {
        let cache_dir = std::env::temp_dir().join(format!("tinycut_purge_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache_dir).unwrap();

        write_aged_cache_file(&cache_dir, "preview_aaaa.mp4", 1_000, hours(2));
        write_aged_cache_file(&cache_dir, "preview_bbbb.mp4", 2_500, hours(1));
        // A fresh temp is purged too: the user asked for the space back now.
        write_aged_cache_file(
            &cache_dir,
            ".preview_live.tmp.mp4",
            300,
            Duration::from_secs(5),
        );
        let waveform = write_aged_cache_file(&cache_dir, "waveform_real.json", 2_000, hours(1));

        let sweep = purge_preview_proxy_cache(&cache_dir).unwrap();
        assert_eq!(sweep.evicted_entries, 2);
        assert_eq!(sweep.evicted_bytes, 3_500);
        assert_eq!(sweep.reclaimed_tmp_files, 1);
        assert_eq!(sweep.reclaimed_tmp_bytes, 300);
        assert_eq!(sweep.freed_bytes(), 3_800);
        assert_eq!(sweep.remaining_entries, 0);
        assert_eq!(sweep.remaining_bytes, 0);

        assert_eq!(cache_entries(&cache_dir), vec!["waveform_real.json"]);
        assert!(
            waveform.exists(),
            "finished waveform rows survive the purge"
        );

        // Purging an empty (or never-created) cache is a no-op, not a failure.
        let again = purge_preview_proxy_cache(&cache_dir).unwrap();
        assert_eq!(again.freed_bytes(), 0);

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn sweep_reclaims_aged_waveform_temp_files() {
        let cache_dir =
            std::env::temp_dir().join(format!("tinycut_sweep_wf_tmp_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache_dir).unwrap();

        // A crashed cache write left this behind; a live write owns the fresh one.
        let orphan = write_aged_cache_file(&cache_dir, ".waveform_orphan.tmp.json", 400, hours(24));
        let fresh = write_aged_cache_file(
            &cache_dir,
            ".waveform_live.tmp.json",
            400,
            Duration::from_secs(30),
        );
        write_aged_cache_file(&cache_dir, "waveform_real.json", 200, hours(1));

        let policy = PreviewCachePolicy {
            max_entries: 10,
            max_total_bytes: u64::MAX,
            stale_tmp_max_age: hours(6),
        };
        let sweep = sweep_preview_proxy_cache(&cache_dir, &policy, None).unwrap();

        assert_eq!(sweep.reclaimed_tmp_files, 1);
        assert_eq!(sweep.reclaimed_tmp_bytes, 400);
        assert!(
            !orphan.exists(),
            "an abandoned waveform temp must be reclaimed"
        );
        assert!(
            fresh.exists(),
            "a temp file from a live write must be left alone"
        );
        assert_eq!(
            cache_entries(&cache_dir),
            vec![".waveform_live.tmp.json", "waveform_real.json"],
            "finished waveform rows are not evicted by the proxy sweep"
        );

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn build_preview_proxy_creates_and_caches_valid_mp4() {
        let tmp_dir = std::env::temp_dir().join(format!("tinycut_proxy_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_mp4 = tmp_dir.join("source.mp4");
        let cache_dir = tmp_dir.join("cache");
        generate_test_video(&src_mp4, 320, 240, 15, 1);

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor
            .probe_media(&src_mp4)
            .expect("probe should succeed");

        let proxy_path = extractor
            .build_preview_proxy(&media, &cache_dir)
            .expect("build_preview_proxy should succeed");
        assert!(proxy_path.exists());
        assert_eq!(proxy_path.extension().and_then(|e| e.to_str()), Some("mp4"));

        let probed_proxy = extractor
            .probe_media(&proxy_path)
            .expect("proxy mp4 should be valid and probeable");
        assert_eq!(probed_proxy.width, 320);
        assert_eq!(probed_proxy.height, 240);
        assert!(probed_proxy.duration_ms >= 800);

        // Second call should hit the deterministic cache and return the exact same file untouched
        let mtime_before = std::fs::metadata(&proxy_path).unwrap().modified().unwrap();
        let proxy_path_2 = extractor
            .build_preview_proxy(&media, &cache_dir)
            .expect("cached build_preview_proxy should succeed");
        assert_eq!(proxy_path, proxy_path_2);
        let mtime_after = std::fs::metadata(&proxy_path_2)
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(mtime_before, mtime_after);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    /// Writes a placeholder proxy-sized file aged by `age`, so eviction order is
    /// deterministic instead of depending on write timing.
    fn write_aged_cache_file(cache_dir: &Path, name: &str, bytes: usize, age: Duration) -> PathBuf {
        let path = cache_dir.join(name);
        std::fs::write(&path, vec![0u8; bytes]).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
        path
    }

    fn cache_entries(cache_dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(cache_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn hours(n: u64) -> Duration {
        Duration::from_secs(n * 60 * 60)
    }

    #[test]
    fn sweep_preview_proxy_cache_evicts_the_oldest_built_entries() {
        let cache_dir = std::env::temp_dir().join(format!("tinycut_sweep_lru_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache_dir).unwrap();

        // Name order is the *reverse* of age order on purpose: if eviction fell back
        // to sorting by file name instead of mtime, a different pair would survive.
        let ages = [1, 2, 3, 4, 5];
        let mut expected_survivors = Vec::new();
        for (i, age) in ages.iter().enumerate() {
            let name = format!("preview_{i:032x}.mp4");
            write_aged_cache_file(&cache_dir, &name, 10, hours(*age));
            if i < 2 {
                expected_survivors.push(name);
            }
        }

        let policy = PreviewCachePolicy {
            max_entries: 2,
            max_total_bytes: u64::MAX,
            stale_tmp_max_age: hours(6),
        };
        let sweep = sweep_preview_proxy_cache(&cache_dir, &policy, None).unwrap();

        assert_eq!(sweep.evicted_entries, 3);
        assert_eq!(sweep.evicted_bytes, 30);
        assert_eq!(sweep.remaining_entries, 2);
        assert_eq!(sweep.remaining_bytes, 20);

        let on_disk = cache_entries(&cache_dir);
        assert_eq!(
            on_disk, expected_survivors,
            "eviction must follow mtime, not file name"
        );

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn sweep_preview_proxy_cache_enforces_the_total_byte_budget() {
        let cache_dir =
            std::env::temp_dir().join(format!("tinycut_sweep_bytes_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache_dir).unwrap();

        // 4 x 40 B = 160 B against a 100 B budget: evict until it fits.
        for i in 0..4usize {
            write_aged_cache_file(
                &cache_dir,
                &format!("preview_{i:032x}.mp4"),
                40,
                hours(5 - i as u64),
            );
        }

        let policy = PreviewCachePolicy {
            max_entries: usize::MAX,
            max_total_bytes: 100,
            stale_tmp_max_age: hours(6),
        };
        let sweep = sweep_preview_proxy_cache(&cache_dir, &policy, None).unwrap();

        assert_eq!(sweep.evicted_entries, 2);
        assert_eq!(sweep.evicted_bytes, 80);
        assert_eq!(sweep.remaining_entries, 2);
        assert_eq!(sweep.remaining_bytes, 80);
        assert_eq!(cache_entries(&cache_dir).len(), 2);

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn sweep_preview_proxy_cache_never_evicts_the_protected_proxy() {
        let cache_dir =
            std::env::temp_dir().join(format!("tinycut_sweep_protect_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache_dir).unwrap();

        // The protected file is deliberately the *oldest*: it must still survive,
        // because the caller is about to hand that exact path back to the UI.
        let protected = write_aged_cache_file(&cache_dir, "preview_protected.mp4", 10, hours(9));
        write_aged_cache_file(&cache_dir, "preview_b.mp4", 10, hours(2));
        write_aged_cache_file(&cache_dir, "preview_c.mp4", 10, hours(1));

        let policy = PreviewCachePolicy {
            max_entries: 1,
            max_total_bytes: u64::MAX,
            stale_tmp_max_age: hours(6),
        };
        let sweep = sweep_preview_proxy_cache(&cache_dir, &policy, Some(&protected)).unwrap();

        assert_eq!(sweep.evicted_entries, 2);
        assert_eq!(sweep.remaining_entries, 1);
        assert!(
            protected.exists(),
            "the in-flight proxy must not be evicted"
        );
        assert_eq!(cache_entries(&cache_dir), vec!["preview_protected.mp4"]);

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn sweep_preview_proxy_cache_reclaims_only_orphaned_temp_files() {
        let cache_dir = std::env::temp_dir().join(format!("tinycut_sweep_tmp_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache_dir).unwrap();

        // A crashed encode left this behind; a concurrent encode owns the fresh one.
        let orphan = write_aged_cache_file(&cache_dir, ".preview_orphan.tmp.mp4", 500, hours(24));
        let fresh = write_aged_cache_file(
            &cache_dir,
            ".preview_live.tmp.mp4",
            500,
            Duration::from_secs(30),
        );
        write_aged_cache_file(&cache_dir, "preview_real.mp4", 10, hours(1));

        let policy = PreviewCachePolicy {
            max_entries: 10,
            max_total_bytes: u64::MAX,
            stale_tmp_max_age: hours(6),
        };
        let sweep = sweep_preview_proxy_cache(&cache_dir, &policy, None).unwrap();

        assert_eq!(sweep.reclaimed_tmp_files, 1);
        assert_eq!(sweep.reclaimed_tmp_bytes, 500);
        assert_eq!(sweep.freed_bytes(), 500);
        assert!(!orphan.exists(), "an abandoned temp file must be reclaimed");
        assert!(
            fresh.exists(),
            "a temp file from a live encode must be left alone"
        );
        assert_eq!(sweep.evicted_entries, 0);

        let on_disk = cache_entries(&cache_dir);
        assert_eq!(
            on_disk,
            vec![".preview_live.tmp.mp4", "preview_real.mp4"],
            "only the orphaned temp file should be gone"
        );

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn sweep_preview_proxy_cache_ignores_files_it_does_not_own() {
        let cache_dir =
            std::env::temp_dir().join(format!("tinycut_sweep_foreign_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache_dir).unwrap();

        let notes = cache_dir.join("notes.txt");
        std::fs::write(&notes, b"user data").unwrap();
        // A directory wearing a proxy name must not be treated as a cache entry.
        let decoy_dir = cache_dir.join("preview_decoy.mp4");
        std::fs::create_dir_all(&decoy_dir).unwrap();
        write_aged_cache_file(&cache_dir, "preview_real.mp4", 10, hours(1));

        let policy = PreviewCachePolicy {
            max_entries: 0,
            max_total_bytes: u64::MAX,
            stale_tmp_max_age: hours(6),
        };
        let sweep = sweep_preview_proxy_cache(&cache_dir, &policy, None).unwrap();

        assert_eq!(sweep.evicted_entries, 1, "max_entries=0 clears the cache");
        assert!(notes.exists(), "unrelated files must be untouched");
        assert!(decoy_dir.is_dir(), "directories must be untouched");

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn sweep_preview_proxy_cache_is_a_noop_without_a_cache_dir() {
        let cache_dir =
            std::env::temp_dir().join(format!("tinycut_sweep_missing_{}", Uuid::new_v4()));
        let sweep =
            sweep_preview_proxy_cache(&cache_dir, &PreviewCachePolicy::default(), None).unwrap();

        assert_eq!(sweep, PreviewCacheSweep::default());
        assert!(!cache_dir.exists(), "a sweep must not create the cache dir");
    }

    #[test]
    fn build_preview_proxy_sweeps_stale_cache_before_encoding() {
        let tmp_dir = std::env::temp_dir().join(format!("tinycut_proxy_sweep_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_mp4 = tmp_dir.join("source.mp4");
        let cache_dir = tmp_dir.join("cache");
        std::fs::create_dir_all(&cache_dir).unwrap();
        generate_test_video(&src_mp4, 160, 120, 15, 1);

        // Three orphans from earlier re-encodes, all older than the new proxy will be.
        for i in 0..3usize {
            write_aged_cache_file(
                &cache_dir,
                &format!("preview_orphan{i:029x}.mp4"),
                10,
                hours(10 - i as u64),
            );
        }
        let orphan_tmp = cache_dir.join(".preview_crashed.tmp.mp4");
        std::fs::write(&orphan_tmp, vec![0u8; 10]).unwrap();

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor
            .probe_media(&src_mp4)
            .expect("probe should succeed");
        let policy = PreviewCachePolicy {
            max_entries: 1,
            max_total_bytes: u64::MAX,
            stale_tmp_max_age: Duration::ZERO,
        };

        let proxy = extractor
            .build_preview_proxy_with_policy(&media, &cache_dir, &policy)
            .expect("build_preview_proxy_with_policy should succeed");

        assert!(proxy.exists());
        assert!(
            !orphan_tmp.exists(),
            "the orphaned temp file should be reclaimed"
        );
        // Sweep runs before the encode: 2 of 3 orphans go, then the new proxy lands.
        assert_eq!(
            cache_entries(&cache_dir).len(),
            2,
            "expected the newest orphan plus the new proxy"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn frame_video_writer_produces_valid_mp4_from_synthetic_frames() {
        let tmp_dir = std::env::temp_dir().join(format!("tinycut_writer_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let out_mp4 = tmp_dir.join("rendered.mp4");

        let w = 64_u32;
        let h = 48_u32;
        let fps = 10.0_f32;
        let extractor = FfmpegMediaExtractor::default();
        let mut writer = extractor
            .open_video_writer(w, h, fps, None, &out_mp4)
            .expect("open_video_writer should succeed");

        let frame_bytes = (w * h * 4) as usize;
        for i in 0..10_u8 {
            let mut frame = vec![0u8; frame_bytes];
            for px in frame.as_chunks_mut::<4>().0 {
                px[0] = i.saturating_mul(25);
                px[1] = 128;
                px[2] = 255 - i.saturating_mul(25);
                px[3] = 255;
            }
            writer
                .write_frame_rgba(&frame)
                .expect("write_frame_rgba should succeed");
        }
        writer.finish().expect("writer finish should succeed");

        assert!(out_mp4.exists());
        let probed = extractor
            .probe_media(&out_mp4)
            .expect("written mp4 should be valid and probeable");
        assert_eq!(probed.width, w);
        assert_eq!(probed.height, h);
        assert!(probed.duration_ms >= 800 && probed.duration_ms <= 1200);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn build_audio_redaction_filter_handles_empty_mute_beep_and_mixed() {
        // Empty and invalid ranges return None
        assert_eq!(build_audio_redaction_filter(&[]), None);
        assert_eq!(
            build_audio_redaction_filter(&[
                AudioRedactRange {
                    start_ms: 1000,
                    end_ms: 1000,
                    mode: AudioRedactMode::Mute,
                },
                AudioRedactRange {
                    start_ms: 2000,
                    end_ms: 1500,
                    mode: AudioRedactMode::Beep,
                },
            ]),
            None
        );

        // Mute-only ranges are grown by the zero-leak pad, sorted, and produce a single volume
        // filter without tone mixing
        let mute_only = build_audio_redaction_filter(&[
            AudioRedactRange {
                start_ms: 5000,
                end_ms: 6000,
                mode: AudioRedactMode::Mute,
            },
            AudioRedactRange {
                start_ms: 1250,
                end_ms: 2500,
                mode: AudioRedactMode::Mute,
            },
        ])
        .expect("mute-only filter should be Some");
        assert_eq!(
            mute_only,
            "[1:a]asetpts=PTS-STARTPTS,volume=enable='between(t,1.100,2.650)+between(t,4.850,6.150)':volume=0[aout]"
        );

        // Beep-only generates 1000 Hz tone gated to the padded beep range and mixed with muted source
        let beep_only = build_audio_redaction_filter(&[AudioRedactRange {
            start_ms: 500,
            end_ms: 1250,
            mode: AudioRedactMode::Beep,
        }])
        .expect("beep-only filter should be Some");
        assert!(beep_only.starts_with(
            "[1:a]asetpts=PTS-STARTPTS,volume=enable='between(t,0.350,1.400)':volume=0[muted];"
        ));
        assert!(beep_only.contains("sin(2*PI*1000*t)"));
        assert!(beep_only.contains("volume=enable='not(between(t,0.350,1.400))':volume=0[beep];"));
        assert!(beep_only.ends_with(
            "[muted][beep]amix=inputs=2:duration=first:dropout_transition=0:normalize=0[aout]"
        ));

        // Mixed ranges mute all ranges, but only gate the beep tone during Beep ranges
        let mixed = build_audio_redaction_filter(&[
            AudioRedactRange {
                start_ms: 3000,
                end_ms: 3500,
                mode: AudioRedactMode::Beep,
            },
            AudioRedactRange {
                start_ms: 1000,
                end_ms: 1500,
                mode: AudioRedactMode::Mute,
            },
            AudioRedactRange {
                start_ms: 500,
                end_ms: 500,
                mode: AudioRedactMode::Beep,
            },
        ])
        .expect("mixed filter should be Some");
        assert!(mixed.contains(
            "[1:a]asetpts=PTS-STARTPTS,volume=enable='between(t,0.850,1.650)+between(t,2.850,3.650)':volume=0[muted];"
        ));
        assert!(mixed.contains("volume=enable='not(between(t,2.850,3.650))':volume=0[beep];"));
    }

    #[test]
    fn pad_audio_redaction_ranges_grows_clamps_and_coalesces() {
        let mute = |start_ms: u64, end_ms: u64| AudioRedactRange {
            start_ms,
            end_ms,
            mode: AudioRedactMode::Mute,
        };
        let beep = |start_ms: u64, end_ms: u64| AudioRedactRange {
            start_ms,
            end_ms,
            mode: AudioRedactMode::Beep,
        };

        // Grows both ends and sorts by start
        let grown = pad_audio_redaction_ranges(&[mute(2000, 2500), mute(1000, 1500)], 150);
        assert_eq!(
            grown,
            vec![mute(850, 1650), mute(1850, 2650)],
            "windows should be padded and sorted by start_ms"
        );

        // Lead-in clamps at zero instead of underflowing
        assert_eq!(
            pad_audio_redaction_ranges(&[mute(50, 300)], 150),
            vec![mute(0, 450)]
        );

        // Zero pad only normalizes / merges: back-to-back cues collapse into one window
        assert_eq!(
            pad_audio_redaction_ranges(&[mute(1500, 2000), mute(1000, 1500)], 0),
            vec![mute(1000, 2000)]
        );

        // A run of back-to-back 500 ms cues is one window once padded, not four overlapping ones
        let spoken_digits = [
            mute(1000, 1500),
            mute(1500, 2000),
            mute(2000, 2500),
            mute(2500, 3000),
        ];
        assert_eq!(
            pad_audio_redaction_ranges(&spoken_digits, AUDIO_REDACT_ZERO_LEAK_PAD_MS),
            vec![mute(850, 3150)]
        );

        // Overlapping windows merge, and a beep constituent wins over a mute
        assert_eq!(
            pad_audio_redaction_ranges(&[mute(0, 1000), beep(900, 2000)], 0),
            vec![beep(0, 2000)]
        );
        // ... but a mute-only overlap keeps its mute rather than inventing a tone
        assert_eq!(
            pad_audio_redaction_ranges(&[mute(0, 1000), mute(500, 1500)], 0),
            vec![mute(0, 1500)]
        );

        // Empty-length and inverted windows are dropped
        assert!(pad_audio_redaction_ranges(&[mute(700, 700), mute(900, 800)], 150).is_empty());
        assert!(pad_audio_redaction_ranges(&[], 150).is_empty());
    }

    #[test]
    fn normalize_keep_ranges_drops_sorts_and_merges_through_one_rule() {
        // Sorted chronologically, degenerate spans dropped.
        assert_eq!(
            normalize_keep_ranges_ms(&[(1200, 1700), (0, 500), (900, 900), (1500, 800)]),
            vec![(0, 500), (1200, 1700)]
        );

        // Overlapping spans merge into their union instead of concatenating twice.
        assert_eq!(
            normalize_keep_ranges_ms(&[(0, 900), (300, 1200), (1100, 1700)]),
            vec![(0, 1700)]
        );

        // Touching spans merge into one contiguous range.
        assert_eq!(
            normalize_keep_ranges_ms(&[(0, 500), (500, 1000)]),
            vec![(0, 1000)]
        );

        // An enclosing span swallows the spans inside it.
        assert_eq!(
            normalize_keep_ranges_ms(&[(0, 2000), (100, 200), (500, 600)]),
            vec![(0, 2000)]
        );

        // An empty or fully degenerate plan normalizes to empty.
        assert!(normalize_keep_ranges_ms(&[]).is_empty());
        assert!(normalize_keep_ranges_ms(&[(500, 500), (900, 100)]).is_empty());
    }

    #[test]
    fn export_smart_cut_audio_renders_an_unsorted_overlapping_plan_once() {
        let tmp_dir =
            std::env::temp_dir().join(format!("tinycut_smart_cut_audio_norm_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_m4a = tmp_dir.join("source_2s.m4a");
        generate_test_audio(&src_m4a, 2);

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor
            .probe_media(&src_m4a)
            .expect("probe should succeed");

        // An unsorted, overlapping plan whose union is (0, 900) + (1200, 1700) = 1400 ms.
        // Concatenating the raw plan would play the 300 ms overlap twice (1700 ms) in the
        // caller's order; the normalized render must play the union exactly once.
        let keep_ranges = vec![(1200, 1700), (0, 500), (300, 900)];
        let out_path = extractor
            .export_smart_cut_audio(&media, &keep_ranges, &[], &tmp_dir.join("cut.m4a"))
            .expect("export_smart_cut_audio should succeed on an unnormalized plan");
        let cut_media = extractor
            .probe_media(&out_path)
            .expect("probe on smart-cut m4a should succeed");
        assert!(
            (1250..=1550).contains(&cut_media.duration_ms),
            "expected the ~1400ms union of the plan, got {}ms",
            cut_media.duration_ms
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn export_smart_cut_video_renders_an_unsorted_overlapping_plan_once() {
        let tmp_dir =
            std::env::temp_dir().join(format!("tinycut_smart_cut_video_norm_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_mp4 = tmp_dir.join("source_2s.mp4");
        generate_test_video(&src_mp4, 160, 120, 10, 2);

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor
            .probe_media(&src_mp4)
            .expect("probe should succeed");

        // Same union as the audio case: (0, 900) + (1200, 1700) = 1400 ms.
        let keep_ranges = vec![(1200, 1700), (0, 500), (300, 900)];
        let out_path = extractor
            .export_smart_cut_video(&media, &keep_ranges, &[], &tmp_dir.join("cut.mp4"))
            .expect("export_smart_cut_video should succeed on an unnormalized plan");
        let cut_media = extractor
            .probe_media(&out_path)
            .expect("probe on smart-cut mp4 should succeed");
        assert!(
            (1250..=1550).contains(&cut_media.duration_ms),
            "expected the ~1400ms union of the plan, got {}ms",
            cut_media.duration_ms
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn build_audio_redaction_filter_zero_leak_pad_widens_the_censored_audio() {
        let range = || {
            [AudioRedactRange {
                start_ms: 1000,
                end_ms: 2000,
                mode: AudioRedactMode::Mute,
            }]
        };

        // The censor window starts 150 ms before the cue and ends 150 ms after it
        let padded = build_audio_redaction_filter(&range()).expect("filter should be Some");
        assert_eq!(
            padded,
            "[1:a]asetpts=PTS-STARTPTS,volume=enable='between(t,0.850,2.150)':volume=0[aout]"
        );

        // An explicit wider pad is honored, and pad 0 reproduces the bare cue bounds
        assert!(
            build_audio_redaction_filter_with_pad(&range(), 500)
                .expect("wide pad filter should be Some")
                .contains("between(t,0.500,2.500)")
        );
        assert!(
            build_audio_redaction_filter_with_pad(&range(), 0)
                .expect("zero pad filter should be Some")
                .contains("between(t,1.000,2.000)")
        );

        // Only invalid ranges means no filter at all, pad or not
        assert_eq!(
            build_audio_redaction_filter_with_pad(
                &[AudioRedactRange {
                    start_ms: 1000,
                    end_ms: 1000,
                    mode: AudioRedactMode::Beep,
                }],
                150
            ),
            None
        );
    }

    #[test]
    fn frame_video_writer_with_audio_redactions_produces_valid_mp4_with_redacted_audio() {
        let tmp_dir =
            std::env::temp_dir().join(format!("tinycut_redact_writer_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_mp4 = tmp_dir.join("source.mp4");
        let out_mp4 = tmp_dir.join("redacted.mp4");
        let silent_src_mp4 = tmp_dir.join("video_only.mp4");
        let silent_out_mp4 = tmp_dir.join("video_only_redacted.mp4");

        let w = 64_u32;
        let h = 48_u32;
        let fps = 10_u32;
        generate_test_video(&src_mp4, w, h, fps, 2);

        let extractor = FfmpegMediaExtractor::default();
        assert!(extractor.has_audio_stream(&src_mp4));

        let redactions = vec![
            AudioRedactRange {
                start_ms: 200,
                end_ms: 600,
                mode: AudioRedactMode::Mute,
            },
            AudioRedactRange {
                start_ms: 1100,
                end_ms: 1500,
                mode: AudioRedactMode::Beep,
            },
        ];

        let mut writer = FrameVideoWriter::new_with_audio_redactions(
            &extractor.ffmpeg_bin,
            w,
            h,
            fps as f32,
            Some(&src_mp4),
            &redactions,
            &out_mp4,
        )
        .expect("new_with_audio_redactions should succeed");

        let frame = vec![128_u8; (w * h * 4) as usize];
        for _ in 0..20 {
            writer
                .write_frame_rgba(&frame)
                .expect("write_frame_rgba should succeed");
        }
        writer.finish().expect("writer finish should succeed");

        assert!(out_mp4.exists());
        assert!(extractor.has_audio_stream(&out_mp4));
        let probed = extractor
            .probe_media(&out_mp4)
            .expect("redacted mp4 should be probeable");
        assert_eq!(probed.width, w);
        assert_eq!(probed.height, h);
        assert!(probed.duration_ms >= 1800 && probed.duration_ms <= 2300);

        // Verify audio amplitudes: muted window near zero, beep window clearly audible
        let pcm = extractor
            .extract_pcm_16k(&probed)
            .expect("extract_pcm_16k on redacted mp4 should succeed");
        let peak_in = |start_s: f64, end_s: f64| -> f32 {
            let s = ((start_s * 16_000.0) as usize).min(pcm.len());
            let e = ((end_s * 16_000.0) as usize).min(pcm.len());
            pcm[s..e].iter().fold(0.0_f32, |acc, &v| acc.max(v.abs()))
        };
        assert!(
            peak_in(0.25, 0.55) < 0.01,
            "expected muted window near 0, got {}",
            peak_in(0.25, 0.55)
        );
        assert!(
            peak_in(1.15, 1.45) > 0.15,
            "expected audible beep window, got {}",
            peak_in(1.15, 1.45)
        );
        assert!(
            peak_in(0.70, 1.00) > 0.05,
            "expected preserved source audio outside redaction windows, got {}",
            peak_in(0.70, 1.00)
        );

        // Verify graceful fallback when audio_source has no audio stream
        let mut video_only_writer = extractor
            .open_video_writer(w, h, fps as f32, None, &silent_src_mp4)
            .expect("video-only writer should succeed");
        for _ in 0..10 {
            video_only_writer.write_frame_rgba(&frame).unwrap();
        }
        video_only_writer.finish().unwrap();
        assert!(!extractor.has_audio_stream(&silent_src_mp4));

        let mut fallback_writer = extractor
            .open_video_writer_with_audio_redactions(
                w,
                h,
                fps as f32,
                Some(&silent_src_mp4),
                &redactions,
                &silent_out_mp4,
            )
            .expect("writer with video-only source should gracefully fallback");
        for _ in 0..10 {
            fallback_writer.write_frame_rgba(&frame).unwrap();
        }
        fallback_writer
            .finish()
            .expect("video-only redacted fallback finish should succeed");
        assert!(silent_out_mp4.exists());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn open_alpha_mask_writer_produces_valid_rgba_mov() {
        let tmp_dir = std::env::temp_dir().join(format!("tinycut_alpha_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let out_mov = tmp_dir.join("mask.mov");

        let w = 64_u32;
        let h = 48_u32;
        let fps = 10.0_f32;
        let extractor = FfmpegMediaExtractor::default();

        let mut writer = extractor
            .open_alpha_mask_writer(w, h, fps, &out_mov)
            .expect("open_alpha_mask_writer should succeed");

        // Transparent frame with a 16x16 opaque red mask box in the top-left corner
        let mut frame = vec![0_u8; (w * h * 4) as usize];
        for y in 0..16_usize {
            for x in 0..16_usize {
                let idx = (y * (w as usize) + x) * 4;
                frame[idx] = 255;
                frame[idx + 1] = 0;
                frame[idx + 2] = 0;
                frame[idx + 3] = 255;
            }
        }
        for _ in 0..5 {
            writer
                .write_frame_rgba(&frame)
                .expect("write_frame_rgba should succeed");
        }
        writer
            .finish()
            .expect("alpha mask writer finish should succeed");

        assert!(out_mov.exists());
        let probed = extractor
            .probe_media(&out_mov)
            .expect("alpha mask mov should be probeable");
        assert_eq!(probed.width, w);
        assert_eq!(probed.height, h);

        // Verify ffprobe reports rgba pixel format and png codec
        let pix_fmt_out = Command::new(&extractor.ffprobe_bin)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=codec_name,pix_fmt",
                "-of",
                "default=noprint_wrappers=1:nokey=1",
                out_mov.to_str().unwrap(),
            ])
            .output()
            .expect("ffprobe should succeed");
        assert!(pix_fmt_out.status.success());
        let info = String::from_utf8_lossy(&pix_fmt_out.stdout);
        assert!(info.contains("png"), "expected png codec, got: {info}");
        assert!(info.contains("rgba"), "expected rgba pix_fmt, got: {info}");

        // Decode frame 0 back and confirm alpha transparency is preserved losslessly
        let decoded = extractor
            .extract_single_frame_rgba(&probed, 0, w)
            .expect("decoding alpha mov frame should succeed");
        // Pixel (4, 4) inside mask is opaque red
        let opaque_idx = (4 * (w as usize) + 4) * 4;
        assert_eq!(&decoded.rgba[opaque_idx..opaque_idx + 4], &[255, 0, 0, 255]);
        // Pixel (40, 40) outside mask is fully transparent
        let transparent_idx = (40 * (w as usize) + 40) * 4;
        assert_eq!(decoded.rgba[transparent_idx + 3], 0);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn export_smart_cut_video_trims_and_concatenates_keep_ranges() {
        let tmp_dir =
            std::env::temp_dir().join(format!("tinycut_smart_cut_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_mp4 = tmp_dir.join("source_2s.mp4");
        let cut_mp4 = tmp_dir.join("nested").join("smart_cut.mp4");
        generate_test_video(&src_mp4, 160, 120, 10, 2);

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor
            .probe_media(&src_mp4)
            .expect("probe should succeed");
        assert!(media.duration_ms >= 1800);

        // Empty keep_ranges should fail validation
        assert!(
            extractor
                .export_smart_cut_video(&media, &[], &[], &cut_mp4)
                .is_err()
        );

        // Keep two 500ms ranges (~1000ms total) with an audio beep in the first range
        let keep_ranges = vec![(0, 500), (1200, 1700)];
        let redactions = vec![AudioRedactRange {
            start_ms: 100,
            end_ms: 400,
            mode: AudioRedactMode::Beep,
        }];
        let out_path = extractor
            .export_smart_cut_video(&media, &keep_ranges, &redactions, &cut_mp4)
            .expect("export_smart_cut_video should succeed");
        assert_eq!(out_path, cut_mp4);
        assert!(out_path.exists());
        assert!(extractor.has_audio_stream(&out_path));

        let cut_media = extractor
            .probe_media(&out_path)
            .expect("probe on smart-cut mp4 should succeed");
        assert_eq!(cut_media.width, 160);
        assert_eq!(cut_media.height, 120);
        assert!(
            (850..=1200).contains(&cut_media.duration_ms),
            "expected ~1000ms cut duration, got {}ms",
            cut_media.duration_ms
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    /// Builds a clip whose first half is pure red and second half pure blue at `fps`, so a
    /// test can tell *which* decoded frame a seek landed on by sampling one pixel's color.
    fn generate_half_color_video(path: &Path, fps: u32, duration_s: u32) {
        let half = duration_s / 2;
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("color=c=red:s=160x120:r={fps}:d={half}"),
                "-f",
                "lavfi",
                "-i",
                &format!("color=c=blue:s=160x120:r={fps}:d={half}"),
                "-filter_complex",
                "[0:v][1:v]concat=n=2:v=1:a=0[v]",
                "-map",
                "[v]",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                path.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg must be installed to generate test video");
        assert!(status.success(), "ffmpeg failed to generate test video");
    }

    /// `extract_single_frame_rgba` is a frame-index consumer: its frame→timestamp conversion
    /// must resolve through the one shared rate rule, so an unprobed ref (`fps: 0`) seeks at
    /// the container's probed rate instead of a bare 30 fps fallback that lands on the wrong
    /// frame (the divergence that once made a matte drift 20% against its burn-in video).
    #[test]
    fn extract_single_frame_rgba_seeks_an_unprobed_ref_at_the_probed_rate() {
        let tmp_dir =
            std::env::temp_dir().join(format!("tinycut_halfcolor_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_mp4 = tmp_dir.join("halfcolor_2s.mp4");
        // 10 fps, 2 s: frame 15 is the first frame of the blue half (t = 1.5 s). A bare
        // 30 fps fallback would seek t = 0.5 s and hand back a red frame instead.
        generate_half_color_video(&src_mp4, 10, 2);

        let extractor = FfmpegMediaExtractor::default();
        let mut media = extractor
            .probe_media(&src_mp4)
            .expect("probe should succeed");
        assert_eq!(extractor.resolve_export_fps(&media), 10.0);

        let center_pixel = |frame: &DecodedFrame| -> [u8; 3] {
            let idx = ((frame.height / 2) as usize * (frame.width as usize)
                + (frame.width / 2) as usize)
                * 4;
            [frame.rgba[idx], frame.rgba[idx + 1], frame.rgba[idx + 2]]
        };

        media.fps = 0.0;
        let unprobed = extractor
            .extract_single_frame_rgba(&media, 15, 0)
            .expect("unprobed-ref extraction should succeed");
        let [r, _g, b] = center_pixel(&unprobed);
        assert!(
            b as u16 > r as u16 + 32,
            "frame 15 of an unprobed 10 fps ref must seek at the probed rate (blue half), got r={r} b={b}"
        );

        // A probed ref of the same clip resolves the identical frame: the fix changes only
        // the unprobed path, never the already-agreeing one.
        media.fps = 10.0;
        let probed = extractor
            .extract_single_frame_rgba(&media, 15, 0)
            .expect("probed-ref extraction should succeed");
        let [r2, _g2, b2] = center_pixel(&probed);
        assert!(
            b2 as u16 > r2 as u16 + 32,
            "frame 15 of a probed 10 fps ref must also land in the blue half, got r={r2} b={b2}"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    /// The sub-frame sliver floor is one rule for every keep-plan consumer: normalize first,
    /// then drop ranges shorter than one frame at the resolved rate. The jump-cut video, the
    /// jump-cut audio, the burn-in, the alpha-mask, and the censor-report paths all floor their
    /// plans through this function, so a sliver one export drops is dropped by all of them.
    #[test]
    fn apply_keep_range_frame_floor_is_the_one_sliver_rule() {
        // 30 fps → a 34 ms frame floor: the 20 ms sliver between two real ranges is dropped,
        // everything at or above the floor survives untouched.
        let plan = vec![(0, 500), (520, 540), (1000, 1500)];
        assert_eq!(
            apply_keep_range_frame_floor(&plan, 30.0),
            vec![(0, 500), (1000, 1500)],
            "a 20 ms sliver at 30 fps is below the 34 ms frame floor"
        );

        // A range exactly one frame long survives (>= the floor, not >).
        assert_eq!(
            apply_keep_range_frame_floor(&[(0, 34)], 30.0),
            vec![(0, 34)],
            "a 34 ms range at 30 fps is exactly one frame"
        );
        assert!(
            apply_keep_range_frame_floor(&[(0, 33)], 30.0).is_empty(),
            "33 ms at 30 fps is one sub-frame millisecond short"
        );

        // Normalization runs first: an unsorted or overlapping plan is merged before the floor
        // is measured, so a sliver touching a real range becomes part of that span rather than
        // being judged (and dropped) on its own.
        assert_eq!(
            apply_keep_range_frame_floor(&[(0, 500), (500, 515)], 30.0),
            vec![(0, 515)],
            "a sliver touching a real range merges into it before the floor applies"
        );
        assert_eq!(
            apply_keep_range_frame_floor(&[(1000, 1500), (0, 500), (490, 525)], 30.0),
            vec![(0, 525), (1000, 1500)],
            "unsorted overlapping input is sorted and merged before the floor applies"
        );
        assert_eq!(
            apply_keep_range_frame_floor(&[(0, 500), (400, 520)], 30.0),
            vec![(0, 520)],
            "an overlap extends the merged span, not the sliver"
        );

        // A non-finite or non-positive rate falls back to the shared 30 fps floor instead of
        // collapsing the floor to zero (which would re-admit every sliver) or to infinity.
        for bad_fps in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(
                apply_keep_range_frame_floor(&plan, bad_fps),
                vec![(0, 500), (1000, 1500)],
                "fps {bad_fps} must fall back to the shared {UNPROBED_FPS_FALLBACK} fps floor"
            );
        }

        // Flooring an already-floored plan is a no-op: the rule is idempotent, so applying it
        // at both the command and the renderer layers cannot compound.
        let floored = apply_keep_range_frame_floor(&plan, 30.0);
        assert_eq!(apply_keep_range_frame_floor(&floored, 30.0), floored);
    }

    /// The sub-frame sliver floor of `export_smart_cut_video` resolves its rate through the
    /// shared rule too: an unprobed ref must refuse sub-frame keep plans exactly like a
    /// probed one, instead of collapsing the floor to 1 ms and concatenating empty video
    /// segments (or shipping audio-only slivers) that every other export path quantizes away.
    #[test]
    fn export_smart_cut_video_refuses_sub_frame_slivers_on_an_unprobed_fps_ref() {
        let tmp_dir =
            std::env::temp_dir().join(format!("tinycut_sliver_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_mp4 = tmp_dir.join("source_2s.mp4");
        generate_test_video(&src_mp4, 160, 120, 10, 2);

        let extractor = FfmpegMediaExtractor::default();
        let mut media = extractor
            .probe_media(&src_mp4)
            .expect("probe should succeed");
        media.fps = 0.0;
        // The shared rule resolves the container's real 10 fps: the frame floor is 100 ms.
        assert_eq!(extractor.resolve_export_fps(&media), 10.0);

        // Every range is a sub-frame sliver at 10 fps — the plan must be refused with the
        // same actionable error a probed ref gets, not rendered from empty video segments.
        let slivers = vec![(0, 50), (200, 250)];
        let err = extractor
            .export_smart_cut_video(&media, &slivers, &[], &tmp_dir.join("slivers.mp4"))
            .expect_err("sub-frame slivers must be refused on an unprobed ref");
        assert!(
            err.to_string()
                .contains("at least one valid keep range"),
            "unexpected refusal: {err}"
        );

        // One sub-frame sliver beside one real range: the sliver is dropped by the resolved
        // floor and the surviving range renders (identically to the probed-ref behavior).
        let mixed = vec![(0, 50), (300, 1300)];
        let cut_mp4 = tmp_dir.join("nested").join("sliver_dropped.mp4");
        extractor
            .export_smart_cut_video(&media, &mixed, &[], &cut_mp4)
            .expect("the surviving range should export on an unprobed ref");
        let cut_media = extractor
            .probe_media(&cut_mp4)
            .expect("probe on the sliver-dropped mp4 should succeed");
        assert!(
            (850..=1200).contains(&cut_media.duration_ms),
            "expected ~1000ms cut duration, got {}ms",
            cut_media.duration_ms
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    fn generate_test_audio(path: &Path, duration_s: u32) {
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("sine=frequency=440:duration={duration_s}"),
                "-c:a",
                "aac",
                path.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg must be installed to generate test audio");
        assert!(status.success(), "ffmpeg failed to generate test audio");
    }

    #[test]
    fn export_smart_cut_audio_trims_censors_and_concatenates_keep_ranges() {
        let tmp_dir =
            std::env::temp_dir().join(format!("tinycut_smart_cut_audio_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_m4a = tmp_dir.join("source_2s.m4a");
        generate_test_audio(&src_m4a, 2);

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor
            .probe_media(&src_m4a)
            .expect("probe should succeed");
        assert_eq!(media.width, 0, "test fixture must be audio-only");

        // A video-only request on an audio file is not the audio path: it must still refuse,
        // while the audio path accepts the same file.
        let cut_m4a = tmp_dir.join("nested").join("smart_cut.m4a");
        assert!(
            extractor
                .export_smart_cut_audio(&media, &[], &[], &cut_m4a)
                .is_err(),
            "empty keep ranges must be refused"
        );

        let keep_ranges = vec![(0, 500), (1200, 1700)];
        let redactions = vec![AudioRedactRange {
            start_ms: 100,
            end_ms: 400,
            mode: AudioRedactMode::Beep,
        }];
        let out_path = extractor
            .export_smart_cut_audio(&media, &keep_ranges, &redactions, &cut_m4a)
            .expect("export_smart_cut_audio should succeed");
        assert_eq!(out_path, cut_m4a);
        assert!(out_path.exists());

        let cut_media = extractor
            .probe_media(&out_path)
            .expect("probe on smart-cut m4a should succeed");
        assert_eq!(cut_media.width, 0);
        assert!(
            (850..=1200).contains(&cut_media.duration_ms),
            "expected ~1000ms cut duration, got {}ms",
            cut_media.duration_ms
        );

        // An unsupported extension is refused up front, before any encoding work.
        let bogus = tmp_dir.join("smart_cut.xyz");
        let err = extractor
            .export_smart_cut_audio(&media, &keep_ranges, &[], &bogus)
            .expect_err("unsupported extension should be refused");
        assert!(
            err.to_string().contains(".xyz"),
            "error should name the rejected extension: {err}"
        );
        assert!(!bogus.exists(), "refused export must not create a file");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    /// The jump-cut audio export must drop the same sub-frame slivers the jump-cut video
    /// export drops: before the shared frame floor, `export_smart_cut_audio` kept any range
    /// ≥ 1 ms while `export_smart_cut_video` dropped anything under one frame, so one project
    /// exported to a different timeline per button — the audio file ran longer than the video
    /// and carried speech slivers the video had cut away. WAV output keeps the duration exact
    /// (no AAC encoder padding) so the 20 ms difference is unambiguous.
    #[test]
    fn export_smart_cut_audio_drops_sub_frame_slivers_like_the_video_path() {
        let tmp_dir =
            std::env::temp_dir().join(format!("tinycut_smart_cut_audio_sliver_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_m4a = tmp_dir.join("source_2s.m4a");
        generate_test_audio(&src_m4a, 2);

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor
            .probe_media(&src_m4a)
            .expect("probe should succeed");
        // An audio-only ref carries no fps: the shared chain resolves the 30 fps fallback,
        // a 34 ms frame floor.
        assert_eq!(extractor.resolve_export_fps(&media), UNPROBED_FPS_FALLBACK);

        // (520, 540) is a 20 ms sliver between two real ranges: the video path drops it, so
        // the audio path must too — the output is ~1000 ms, not ~1020 ms.
        let keep_ranges = vec![(0, 500), (520, 540), (1000, 1500)];
        let out_path = extractor
            .export_smart_cut_audio(&media, &keep_ranges, &[], &tmp_dir.join("sliver.wav"))
            .expect("export_smart_cut_audio should succeed");
        let cut_media = extractor
            .probe_media(&out_path)
            .expect("probe on the sliver-dropped wav should succeed");
        assert!(
            (990..=1010).contains(&cut_media.duration_ms),
            "expected ~1000ms cut duration (20 ms sliver dropped), got {}ms",
            cut_media.duration_ms
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn export_smart_cut_audio_refuses_media_without_audio_stream() {
        let tmp_dir =
            std::env::temp_dir().join(format!("tinycut_smart_cut_audio_noaud_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_mp4 = tmp_dir.join("silent_video.mp4");
        // Video stream only, no audio at all.
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1:size=64x64:rate=10",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                src_mp4.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg must be installed to generate test video");
        assert!(status.success());

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor
            .probe_media(&src_mp4)
            .expect("probe should succeed");
        let out = tmp_dir.join("out.m4a");
        let err = extractor
            .export_smart_cut_audio(&media, &[(0, 500)], &[], &out)
            .expect_err("audio-only export must refuse a file with no audio stream");
        assert!(
            err.to_string().contains("audio stream"),
            "error should name the missing audio stream: {err}"
        );
        assert!(!out.exists(), "refused export must not create a file");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn audio_stream_presence_separates_confirmed_silence_from_probe_failure() {
        let tmp_dir = std::env::temp_dir().join(format!("tinycut_presence_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_mp4 = tmp_dir.join("with_audio.mp4");
        generate_test_video(&src_mp4, 64, 48, 10, 1);
        let silent_mp4 = tmp_dir.join("silent.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1:size=64x64:rate=10",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                silent_mp4.to_str().unwrap(),
            ])
            .status()
            .expect("ffmpeg must be installed to generate test video");
        assert!(status.success());

        let extractor = FfmpegMediaExtractor::default();
        // A real audio stream reads as Some(codec), a confirmed silent file as None.
        assert!(matches!(
            extractor.audio_stream_presence(&src_mp4),
            Ok(Some(_))
        ));
        assert_eq!(extractor.audio_stream_presence(&silent_mp4).unwrap(), None);

        // A file ffprobe cannot read is a probe failure, never a silent "no audio".
        let missing = tmp_dir.join("missing.mp4");
        let err = extractor
            .audio_stream_presence(&missing)
            .expect_err("a nonexistent file must not read as confirmed silence");
        let msg = err.to_string();
        assert!(msg.contains("could not probe"), "{msg}");
        assert!(msg.contains("missing.mp4"), "{msg}");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn smart_cut_exports_refuse_a_broken_toolchain_instead_of_dropping_audio() {
        // A bogus ffprobe makes the presence probe unrunnable: both jump-cut
        // exports must fail with the actionable toolchain message rather than
        // silently export a video without its audio track (or mislabel the
        // probe failure "no audio stream").
        let extractor =
            FfmpegMediaExtractor::new("tinycut-missing-ffmpeg", "tinycut-missing-ffprobe");
        let media = sample_media_ref("/tmp/tinycut-presence-check.mp4");

        let tmp_dir =
            std::env::temp_dir().join(format!("tinycut_toolchain_refusal_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let out_mp4 = tmp_dir.join("cut.mp4");
        let out_m4a = tmp_dir.join("cut.m4a");

        let err = extractor
            .export_smart_cut_video(&media, &[(0, 500)], &[], &out_mp4)
            .expect_err("a video export must not proceed when audio presence is unknown");
        let msg = err.to_string();
        assert!(msg.contains("tinycut-missing-ffprobe"), "{msg}");
        assert!(msg.contains(FFPROBE_BIN_ENV), "{msg}");

        let err = extractor
            .export_smart_cut_audio(&media, &[(0, 500)], &[], &out_m4a)
            .expect_err("an audio export must not proceed when audio presence is unknown");
        let msg = err.to_string();
        assert!(
            msg.contains(FFPROBE_BIN_ENV),
            "probe failure must name the override: {msg}"
        );
        assert!(
            !msg.contains("requires a file with an audio stream"),
            "a failed probe must never be mislabeled as confirmed silence: {msg}"
        );

        assert!(!out_mp4.exists(), "refused export must not create a file");
        assert!(!out_m4a.exists(), "refused export must not create a file");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn burn_in_video_writers_refuse_a_failed_audio_probe_instead_of_silent_export() {
        // The burn-in/redacted `FrameVideoWriter` open paths decide whether the
        // export includes or drops the audio track, so they ride the same strict
        // presence rule as the jump-cut exports: an unrunnable probe must refuse
        // the export with the actionable toolchain message, never read as "no
        // audio" and quietly mux `-an` into a video-with-audio.
        let extractor =
            FfmpegMediaExtractor::new("tinycut-missing-ffmpeg", "tinycut-missing-ffprobe");

        let tmp_dir =
            std::env::temp_dir().join(format!("tinycut_writer_refusal_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let out_mp4 = tmp_dir.join("burn_in.mp4");
        let keep_mp4 = tmp_dir.join("burn_in_cut.mp4");
        let src = Path::new("/tmp/tinycut-presence-check.mp4");

        fn expect_writer_err(res: DomainResult<FrameVideoWriter>, ctx: &str) -> String {
            match res {
                Ok(_) => panic!("{ctx}"),
                Err(err) => err.to_string(),
            }
        }

        let msg = expect_writer_err(
            extractor.open_video_writer_with_audio_redactions(
                64,
                48,
                10.0,
                Some(src),
                &[],
                &out_mp4,
            ),
            "a writer must not open when audio presence is unknown",
        );
        assert!(
            msg.contains(FFPROBE_BIN_ENV),
            "probe failure must name the override: {msg}"
        );
        assert!(
            !msg.contains("requires a file with an audio stream"),
            "a failed probe must never be mislabeled as confirmed silence: {msg}"
        );
        assert!(!out_mp4.exists(), "refused writer must not create a file");

        let msg = expect_writer_err(
            extractor.open_video_writer_with_audio_redactions_and_keep_ranges(
                64,
                48,
                10.0,
                Some(src),
                &[],
                &[(0, 500)],
                &keep_mp4,
            ),
            "a keep-range writer must not open when audio presence is unknown",
        );
        assert!(
            msg.contains(FFPROBE_BIN_ENV),
            "keep-range probe failure must name the override: {msg}"
        );
        assert!(!keep_mp4.exists(), "refused writer must not create a file");

        // Even with a healthy toolchain, an audio source ffprobe cannot read is
        // a probe failure, not confirmed silence: the writer must refuse.
        let missing = tmp_dir.join("missing_audio_source.mp4");
        let default_extractor = FfmpegMediaExtractor::default();
        let msg = expect_writer_err(
            default_extractor.open_video_writer_with_audio_redactions(
                64,
                48,
                10.0,
                Some(&missing),
                &[],
                &out_mp4,
            ),
            "an unreadable audio source must not read as confirmed silence",
        );
        assert!(
            msg.contains("could not probe"),
            "unreadable audio source must surface the probe failure: {msg}"
        );
        assert!(!out_mp4.exists(), "refused writer must not create a file");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn extract_single_frame_rgba_returns_exact_scaled_rgba_bytes() {
        let tmp_mp4 =
            std::env::temp_dir().join(format!("tinycut_single_frame_{}.mp4", Uuid::new_v4()));
        generate_test_video(&tmp_mp4, 160, 120, 10, 1);

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor
            .probe_media(&tmp_mp4)
            .expect("probe should succeed");

        let frame = extractor
            .extract_single_frame_rgba(&media, 4, 80)
            .expect("extract_single_frame_rgba should succeed");
        assert_eq!(frame.frame_index, 4);
        assert_eq!(frame.width, 80);
        assert_eq!(frame.height, 60);
        assert_eq!(frame.rgba.len(), 80 * 60 * 4);
        // Synthetic testsrc frame should not be all zeros
        assert!(frame.rgba.iter().any(|&b| b != 0));

        let _ = std::fs::remove_file(&tmp_mp4);
    }

    #[test]
    fn frame_video_writer_pads_odd_dimensions_for_yuv420p() {
        let tmp_mp4 = std::env::temp_dir().join(format!("tinycut_odd_dims_{}.mp4", Uuid::new_v4()));
        let extractor = FfmpegMediaExtractor::default();
        let mut writer = extractor
            .open_video_writer(63, 45, 10.0, None, &tmp_mp4)
            .expect("writer with odd dimensions should open");
        let frame = vec![128_u8; 63 * 45 * 4];
        for _ in 0..4 {
            writer.write_frame_rgba(&frame).unwrap();
        }
        writer
            .finish()
            .expect("writer should finish cleanly with odd dimensions");

        let probed = extractor.probe_media(&tmp_mp4).unwrap();
        assert_eq!(probed.width, 64);
        assert_eq!(probed.height, 46);
        let _ = std::fs::remove_file(&tmp_mp4);
    }

    #[test]
    fn ffprobe_stream_rotation_and_attached_pic_handling() {
        let json = r#"{
            "streams": [
                {
                    "codec_type": "video",
                    "width": 500,
                    "height": 500,
                    "r_frame_rate": "90000/1",
                    "avg_frame_rate": "0/0",
                    "disposition": { "attached_pic": 1 }
                },
                {
                    "codec_type": "video",
                    "width": 1920,
                    "height": 1080,
                    "avg_frame_rate": "30/1",
                    "r_frame_rate": "30/1",
                    "side_data_list": [{ "rotation": -90 }]
                }
            ]
        }"#;
        let parsed: FfprobeOutput = serde_json::from_str(json).unwrap();
        let video = parsed
            .streams
            .iter()
            .find(|s| s.codec_type.as_deref() == Some("video") && !s.is_attached_pic())
            .expect("should skip attached_pic and find real video stream");
        assert_eq!(video.rotation_degrees().abs() % 180, 90);
        assert_eq!(video.width, Some(1920));
        assert_eq!(video.height, Some(1080));
    }

    #[test]
    fn frame_video_writer_with_audio_redactions_and_keep_ranges_produces_cut_mp4() {
        let tmp_dir =
            std::env::temp_dir().join(format!("tinycut_combined_export_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_mp4 = tmp_dir.join("src.mp4");
        let out_mp4 = tmp_dir.join("combined.mp4");
        generate_test_video(&src_mp4, 64, 48, 10, 3);

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor.probe_media(&src_mp4).unwrap();
        let keep_ranges = vec![(0, 1000), (2000, 3000)];
        let redactions = vec![AudioRedactRange {
            start_ms: 200,
            end_ms: 600,
            mode: AudioRedactMode::Beep,
        }];
        let mut writer = extractor
            .open_video_writer_with_audio_redactions_and_keep_ranges(
                media.width,
                media.height,
                media.fps,
                Some(Path::new(&media.path)),
                &redactions,
                &keep_ranges,
                &out_mp4,
            )
            .unwrap();
        for frame_res in extractor.stream_all_frames_rgba(&media).unwrap() {
            let frame = frame_res.unwrap();
            let ms = ((frame.frame_index as f64) * 1000.0 / media.fps as f64).round() as u64;
            if keep_ranges.iter().any(|&(s, e)| ms >= s && ms < e) {
                writer.write_frame_rgba(&frame.rgba).unwrap();
            }
        }
        writer.finish().unwrap();

        let out_media = extractor.probe_media(&out_mp4).unwrap();
        assert_eq!(out_media.width, 64);
        assert_eq!(out_media.height, 48);
        assert!(
            out_media.duration_ms >= 1500 && out_media.duration_ms <= 2400,
            "expected ~2000ms combined cut duration, got {}ms",
            out_media.duration_ms
        );
        assert!(extractor.has_audio_stream(&out_mp4));
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    /// End-to-end proof of the Pillar-3 zero-leak rule: a mute window grown by
    /// [`AUDIO_REDACT_ZERO_LEAK_PAD_MS`] really silences the audio *around* the cue bounds, so a
    /// spoken phone number cannot leak its leading consonant or trailing sibilant, while the
    /// surrounding audio is left untouched.
    #[test]
    fn audio_redaction_zero_leak_pad_silences_around_the_cue_bounds() {
        let tmp_dir = std::env::temp_dir().join(format!("tinycut_redact_pad_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_mp4 = tmp_dir.join("src.mp4");
        let out_mp4 = tmp_dir.join("redacted.mp4");
        generate_test_video(&src_mp4, 64, 48, 10, 3);

        let extractor = FfmpegMediaExtractor::default();
        let media = extractor.probe_media(&src_mp4).unwrap();
        let redactions = vec![AudioRedactRange {
            start_ms: 1000,
            end_ms: 2000,
            mode: AudioRedactMode::Mute,
        }];
        let mut writer = extractor
            .open_video_writer_with_audio_redactions(
                media.width,
                media.height,
                media.fps,
                Some(Path::new(&media.path)),
                &redactions,
                &out_mp4,
            )
            .unwrap();
        let frame = vec![80u8; (media.width * media.height * 4) as usize];
        for _ in 0..30 {
            writer.write_frame_rgba(&frame).unwrap();
        }
        writer.finish().unwrap();

        let out_media = extractor.probe_media(&out_mp4).unwrap();
        assert_eq!(out_media.duration_ms, media.duration_ms);
        let src_pcm = extractor.extract_pcm_16k(&media).unwrap();
        let out_pcm = extractor.extract_pcm_16k(&out_media).unwrap();
        assert!(!src_pcm.is_empty() && !out_pcm.is_empty());

        // The cue is armed at 1000-2000 ms, so the censor window is 850-2150 ms.
        let reference = rms_window(&out_pcm, 400, 800);
        assert!(
            reference > 0.01,
            "source sine should be audible, got {reference}"
        );

        for (name, from_ms, to_ms) in [
            ("cue start", 1200u64, 1800u64),
            ("padded lead-in", 880, 990),
            ("padded lead-out", 2010, 2120),
        ] {
            let leaked = rms_window(&out_pcm, from_ms, to_ms);
            assert!(
                leaked < reference * 0.01,
                "{name} of the censor window leaked audio (rms {leaked:.5} vs reference {reference:.5})"
            );
        }

        // Nothing outside the padded window is censored
        for (name, from_ms, to_ms) in [
            ("before the lead-in", 400u64, 800u64),
            ("after the lead-out", 2300, 2700),
        ] {
            let kept = rms_window(&out_pcm, from_ms, to_ms);
            let original = rms_window(&src_pcm, from_ms, to_ms);
            assert!(
                kept > original * 0.9 && kept < original * 1.1,
                "{name} should be untouched, got {kept:.5} vs source {original:.5}"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn toolchain_bin_env_override_resolution() {
        // Unset falls back to the bare PATH name.
        assert_eq!(resolve_toolchain_bin(None, "ffmpeg"), "ffmpeg");
        // An empty or blank override never turns every call into a spawn of "".
        assert_eq!(
            resolve_toolchain_bin(Some(String::new()), "ffprobe"),
            "ffprobe"
        );
        assert_eq!(
            resolve_toolchain_bin(Some("   ".into()), "ffprobe"),
            "ffprobe"
        );
        // A real value wins and is trimmed of surrounding whitespace.
        assert_eq!(
            resolve_toolchain_bin(Some("  /opt/homebrew/bin/ffmpeg ".into()), "ffmpeg"),
            "/opt/homebrew/bin/ffmpeg"
        );
    }

    #[test]
    fn missing_ffmpeg_binaries_produce_actionable_errors() {
        let extractor = FfmpegMediaExtractor::new(
            "/nonexistent-tinycut-test/ffmpeg",
            "/nonexistent-tinycut-test/ffprobe",
        );

        let err = extractor
            .run_ffmpeg_bytes(&["-version"])
            .expect_err("a missing ffmpeg must fail");
        let msg = format!("{err:?}");
        assert!(msg.contains("not found"), "unexpected error: {msg}");
        assert!(
            msg.contains(FFMPEG_BIN_ENV),
            "error must name the override: {msg}"
        );

        let err = extractor
            .probe_media(Path::new("/tmp/tinycut-missing-toolchain.mp4"))
            .expect_err("a missing ffprobe must fail");
        let msg = format!("{err:?}");
        assert!(msg.contains("not found"), "unexpected error: {msg}");
        assert!(
            msg.contains(FFPROBE_BIN_ENV),
            "error must name the override: {msg}"
        );

        // The streaming reader path reports the same actionable diagnosis.
        let media = MediaRef {
            id: Uuid::new_v4(),
            path: "/tmp/tinycut-missing-toolchain.mp4".into(),
            duration_ms: 1_000,
            width: 640,
            height: 360,
            fps: 30.0,
        };
        let err = extractor
            .stream_sampled_frames_rgba(&media, 2.0, 320)
            .err()
            .expect("a missing ffmpeg must fail");
        assert!(
            format!("{err:?}").contains(FFMPEG_BIN_ENV),
            "stream error must name the override"
        );
    }

    /// One-shot tool calls must never inherit the app's stdin: a batch `ffmpeg` spawned from a
    /// terminal could block on an interactive prompt or swallow the user's keystrokes. A fake
    /// tool script records the arguments it received and whether its stdin is already at EOF.
    #[cfg(unix)]
    #[test]
    fn one_shot_media_calls_are_non_interactive() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!("tinycut_oneshot_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        let log = tmp.join("calls.log");
        let script = tmp.join("faketool");
        let log_path = log.to_string_lossy().replace('\'', "");
        std::fs::write(
            &script,
            format!(
                "#!/usr/bin/env bash\n\
                 LOG='{log_path}'\n\
                 printf 'ARGS:%s\\n' \"$*\" >> \"$LOG\"\n\
                 if read -r -t 1 -u 0 _line 2>/dev/null; then\n\
                     echo 'STDIN:open' >> \"$LOG\"\n\
                 elif [ $? -gt 128 ]; then\n\
                     echo 'STDIN:blocked' >> \"$LOG\"\n\
                 else\n\
                     echo 'STDIN:closed' >> \"$LOG\"\n\
                 fi\n\
                 echo fake-tool-ok\n"
            ),
        )
        .expect("write fake tool script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("make fake tool executable");

        let bin = script.to_string_lossy().into_owned();
        let extractor = FfmpegMediaExtractor::new(bin.clone(), bin.clone());

        // A batch call and the shared version diagnostic both go through the fake tool.
        let out = extractor
            .run_ffmpeg_bytes(&["-f", "lavfi", "-i", "anullsrc"])
            .expect("fake tool should succeed");
        assert_eq!(String::from_utf8_lossy(&out).trim(), "fake-tool-ok");
        let version = probe_toolchain_version(&bin).expect("version probe");
        assert_eq!(version, "fake-tool-ok");

        let log_text = std::fs::read_to_string(&log).expect("call log");
        let arg_lines: Vec<&str> = log_text
            .lines()
            .filter(|line| line.starts_with("ARGS:"))
            .collect();
        assert_eq!(arg_lines.len(), 2, "unexpected call log: {log_text}");
        // ffmpeg is told up front never to read stdin; the shared -version diagnostic must not
        // pass the ffmpeg-only flag because it also runs against ffprobe.
        assert!(
            arg_lines[0].starts_with("ARGS:-nostdin "),
            "ffmpeg calls must lead with -nostdin: {log_text}"
        );
        assert!(
            !arg_lines[1].contains("-nostdin"),
            "the version probe must stay ffprobe-compatible: {log_text}"
        );
        // Neither call may inherit a stdin that can block or deliver keystrokes.
        assert_eq!(
            log_text.matches("STDIN:closed").count(),
            2,
            "one-shot calls must see /dev/null stdin: {log_text}"
        );
        assert!(
            !log_text.contains("STDIN:blocked"),
            "a one-shot call must never inherit a stdin that can block: {log_text}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn toolchain_status_reports_missing_and_present_bins() {
        let extractor = FfmpegMediaExtractor::new(
            "/nonexistent-tinycut-test/ffmpeg",
            "/nonexistent-tinycut-test/ffprobe",
        );
        let status = extractor.toolchain_status();
        assert!(!status.ffmpeg.resolved);
        assert!(!status.ffprobe.resolved);
        assert!(status.ffmpeg.version.is_none());
        assert_eq!(status.ffmpeg.bin, "/nonexistent-tinycut-test/ffmpeg");

        // A present executable resolves; a bare name is found through PATH.
        let exe = std::env::current_exe().expect("test binary path");
        let exe_extractor = FfmpegMediaExtractor::new(exe.to_string_lossy().as_ref(), "ffmpeg");
        let status = exe_extractor.toolchain_status();
        assert!(
            status.ffmpeg.resolved,
            "the running test binary must resolve"
        );
        #[cfg(unix)]
        assert!(
            find_toolchain_on_path("sh"),
            "a bare PATH name must resolve when present"
        );
        assert!(!find_toolchain_on_path("tinycut-definitely-not-a-binary"));
    }

    /// Writes an executable POSIX shell script standing in for the ffmpeg binary,
    /// so writer failure paths can be tested deterministically without a real encode.
    #[cfg(unix)]
    fn write_fake_ffmpeg(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("fake-ffmpeg.sh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write fake ffmpeg");
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&path)
            .expect("stat fake ffmpeg")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod fake ffmpeg");
        path
    }

    #[test]
    #[cfg(unix)]
    fn failed_finish_removes_partial_output() {
        let dir = std::env::temp_dir().join(format!("tinycut_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create test dir");
        let out = dir.join("out.mp4");
        // Emulates an encoder that opens the output, writes part of the clip, then fails.
        let fake = write_fake_ffmpeg(
            &dir,
            &format!(
                "out='{}'\nprintf 'partial' > \"$out\"\ncat > /dev/null\nexit 3\n",
                out.display()
            ),
        );
        let mut writer =
            FrameVideoWriter::new(fake.to_str().unwrap(), 16, 16, 30.0, None, &out).unwrap();
        writer
            .write_frame_rgba(&vec![0u8; 16 * 16 * 4])
            .expect("fake encoder reads stdin happily");
        let err = writer
            .finish()
            .expect_err("encoder exit 3 must fail the export");
        assert!(format!("{err}").contains("exited with"));
        assert!(
            !out.exists(),
            "a failed export must not leave a truncated file at the chosen path"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn abandoned_writer_removes_partial_output() {
        let dir = std::env::temp_dir().join(format!("tinycut_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create test dir");
        let out = dir.join("out.mp4");
        // Emulates an encoder holding the output open while the app abandons the export.
        let fake = write_fake_ffmpeg(
            &dir,
            &format!(
                "out='{}'\nprintf 'partial' > \"$out\"\ncat > /dev/null\nexit 0\n",
                out.display()
            ),
        );
        let mut writer =
            FrameVideoWriter::new(fake.to_str().unwrap(), 16, 16, 30.0, None, &out).unwrap();
        writer
            .write_frame_rgba(&vec![0u8; 16 * 16 * 4])
            .expect("fake encoder reads stdin happily");
        drop(writer); // never finalized: cancelled or errored upstream
        assert!(
            !out.exists(),
            "an abandoned export must not leave a partial file at the chosen path"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn failed_encoder_before_opening_output_keeps_preexisting_file() {
        let dir = std::env::temp_dir().join(format!("tinycut_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create test dir");
        let out = dir.join("out.mp4");
        std::fs::write(&out, b"previous good export").expect("seed pre-existing file");
        // Emulates an encoder that rejects its arguments before opening the output.
        let fake = write_fake_ffmpeg(&dir, "cat > /dev/null\nexit 4\n");
        let writer =
            FrameVideoWriter::new(fake.to_str().unwrap(), 16, 16, 30.0, None, &out).unwrap();
        let err = writer
            .finish()
            .expect_err("encoder exit 4 must fail the export");
        assert!(format!("{err}").contains("exited with"));
        assert_eq!(
            std::fs::read(&out).expect("pre-existing file untouched"),
            b"previous good export",
            "an encoder that never touched the output must not delete an older file"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn successful_finish_keeps_output() {
        let dir = std::env::temp_dir().join(format!("tinycut_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create test dir");
        let out = dir.join("out.mp4");
        // Emulates a successful encoder that finalizes the file as it exits.
        let fake = write_fake_ffmpeg(
            &dir,
            &format!(
                "cat > /dev/null\nprintf 'finalized' > '{}'\nexit 0\n",
                out.display()
            ),
        );
        let mut writer =
            FrameVideoWriter::new(fake.to_str().unwrap(), 16, 16, 30.0, None, &out).unwrap();
        writer
            .write_frame_rgba(&vec![0u8; 16 * 16 * 4])
            .expect("fake encoder reads stdin happily");
        writer.finish().expect("exit 0 must finalize the export");
        assert_eq!(
            std::fs::read(&out).expect("finalized output"),
            b"finalized",
            "a successful export must keep its output"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn abandoned_real_export_leaves_no_partial_file() {
        let dir = std::env::temp_dir().join(format!("tinycut_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create test dir");
        let out = dir.join("partial.mp4");
        let mut writer = FrameVideoWriter::new("ffmpeg", 64, 64, 30.0, None, &out)
            .expect("real ffmpeg must be installed to run media-engine tests");
        // Feed a few frames so the real muxer opens and starts writing, then abandon.
        for _ in 0..8 {
            writer
                .write_frame_rgba(&vec![128u8; 64 * 64 * 4])
                .expect("encoder accepts frames");
        }
        drop(writer);
        assert!(
            !out.exists(),
            "an abandoned real export must not leave a partial file behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
