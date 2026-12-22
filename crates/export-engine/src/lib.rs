use std::path::Path;
use tinycut_core_domain::{
    AudioRedactMode, AudioRedactRange, BlurStyle, CutSpan, MediaRef, NormalizedBox,
    RedactionKeyframe, RedactionKind, RedactionTrack, ShieldConfig, SubtitleStyle, Transcript,
    TranscriptSegment, WordTiming,
};
use tinycut_media_engine::{
    AUDIO_REDACT_ZERO_LEAK_PAD_MS, FfmpegMediaExtractor, apply_keep_range_frame_floor,
    normalize_keep_ranges_ms, pad_audio_redaction_ranges,
};

fn format_srt_timestamp(ms: u64) -> String {
    let hours = ms / 3_600_000;
    let rem = ms % 3_600_000;
    let minutes = rem / 60_000;
    let rem = rem % 60_000;
    let seconds = rem / 1_000;
    let millis = rem % 1_000;
    format!("{hours:02}:{minutes:02}:{seconds:02},{millis:03}")
}

/// Formats a 1/100-second offset as an ASS timestamp (`H:MM:SS.cc`), the
/// native time resolution of Advanced SubStation Alpha events.
fn format_ass_timestamp_cs(total_cs: u64) -> String {
    let hours = total_cs / 360_000;
    let rem = total_cs % 360_000;
    let minutes = rem / 6_000;
    let rem = rem % 6_000;
    let seconds = rem / 100;
    let centis = rem % 100;
    format!("{hours}:{minutes:02}:{seconds:02}.{centis:02}")
}

fn format_smpte_frames(total_frames: u64, fps_int: u64) -> String {
    let fps = fps_int.max(1);
    let frames = total_frames % fps;
    let total_secs = total_frames / fps;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3600;
    format!("{hours:02}:{mins:02}:{secs:02}:{frames:02}")
}

/// Frame rate used for timecode math: any non-finite or non-positive rate falls
/// back to 30 fps so a bogus `MediaRef::fps` cannot produce `NaN` timecodes.
fn safe_fps(fps: f32) -> f32 {
    if fps.is_finite() && fps > 0.0 {
        fps
    } else {
        30.0
    }
}

/// Nominal whole-number frame rate a timecode is labelled with (30 for 29.97),
/// so NTSC timecodes count real frames without drifting ~3.6 s/hour.
fn fps_int_of(fps: f32) -> u64 {
    safe_fps(fps).round().max(1.0) as u64
}

/// Duration of one frame in milliseconds (rounded, never 0), e.g. ~33 ms at
/// 30 fps. NLE timelines are frame-granular, so this is the floor for the
/// duration of an exported title or marker.
fn frame_duration_ms(fps: f32) -> u64 {
    let fps = safe_fps(fps) as f64;
    (1000.0 / fps).round().max(1.0) as u64
}

/// `true` when `fps` is a genuine NTSC pull-down rate that must carry 1001 semantics.
///
/// The tolerance has to stay **tight**: the exact pull-down values probes report
/// (23.976025 = 24000/1001, 29.970030 = 30000/1001, 59.940060 = 60000/1001) sit within
/// 0.001 of the nominal spellings, while a true 24.000 / 30.000 / 60.000 fps file is only
/// 0.024 / 0.03 / 0.06 away from the pull-down rates. The old ±0.05 window therefore
/// misclassified genuine 24p/30p media as NTSC and stamped a 0.1%-wrong 1001 frame grid
/// (`frameDuration="1001/24000s"`, `<ntsc>TRUE</ntsc>`) onto footage that has no pull-down,
/// making the NLE's timecode drift against the real wall clock. 0.01 sits cleanly between
/// the two clusters: every pull-down spelling is ≤ 0.001 away, every whole-number rate is
/// ≥ 0.024 away. Mirrored by ui-web's `isNtscExportFps`.
fn is_ntsc_fps(fps: f32) -> bool {
    const NTSC_RATES: [f32; 3] = [23.976, 29.97, 59.94];
    NTSC_RATES.iter().any(|&r| (fps - r).abs() < 0.01)
}

fn fcpxml_frame_duration(fps_f: f32, fps_int: u64) -> String {
    if is_ntsc_fps(fps_f) {
        format!("1001/{}s", fps_int.saturating_mul(1000))
    } else {
        format!("1/{fps_int}s")
    }
}

fn path_to_file_uri(raw_path: &str) -> String {
    let trimmed = raw_path.trim();
    if trimmed.starts_with("file://") {
        return trimmed.to_string();
    }
    let normalized = trimmed.replace('\\', "/");
    let prefixed = if normalized.starts_with('/') {
        normalized
    } else {
        format!("/{normalized}")
    };
    let mut encoded = String::with_capacity(prefixed.len() + 16);
    encoded.push_str("file://");
    for &b in prefixed.as_bytes() {
        let unreserved =
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/' | b':');
        if unreserved {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    encoded
}

fn media_dims_and_fps(media: &MediaRef) -> (u32, u32, f32, u64) {
    media_dims_and_fps_with(&FfmpegMediaExtractor::default(), media)
}

/// The frame-rate half of [`media_dims_and_fps`], resolved through the *one* frame-rate rule
/// every export path shares
/// ([`FfmpegMediaExtractor::resolve_export_fps`]: ref fps → fresh container probe → the shared
/// fallback). A bare `safe_fps(media.fps)` answered 30 fps for an unprobed ref (`fps: 0`) while
/// the CFR burn-in stream, the alpha-mask matte and the cut EDL resolved the container's real
/// rate — so redaction/subtitle timecodes written here drifted against the video they describe.
/// The probe only runs for refs whose fps is not already a usable number.
fn media_dims_and_fps_with(
    extractor: &FfmpegMediaExtractor,
    media: &MediaRef,
) -> (u32, u32, f32, u64) {
    let width = if media.width > 0 { media.width } else { 1920 };
    let height = if media.height > 0 { media.height } else { 1080 };
    let fps_f = extractor.resolve_export_fps(media);
    let fps_int = fps_int_of(fps_f);
    (width, height, fps_f, fps_int)
}

fn frame_to_ms(frame: u64, fps: f32) -> u64 {
    let safe_fps = if fps.is_finite() && fps > 0.0 {
        fps as f64
    } else {
        30.0
    };
    ((frame as f64 / safe_fps) * 1000.0).round() as u64
}

fn ms_to_frames_f(ms: u64, fps: f32) -> u64 {
    let safe_fps = if fps.is_finite() && fps > 0.0 {
        fps as f64
    } else {
        30.0
    };
    ((ms as f64 / 1000.0) * safe_fps).round() as u64
}

/// Normalizes enabled, non-empty [`CutSpan`]s into sorted, non-overlapping, merged
/// millisecond intervals — the same rule `tinycut_ai_audio::normalize_enabled_cuts` applies,
/// so redaction keyframes land on exactly the post-cut timeline the jump-cut exporters build.
fn normalize_enabled_cuts(cuts: &[CutSpan]) -> Vec<(u64, u64)> {
    let mut intervals: Vec<(u64, u64)> = cuts
        .iter()
        .filter(|c| c.enabled && c.end_ms > c.start_ms)
        .map(|c| (c.start_ms, c.end_ms))
        .collect();
    if intervals.is_empty() {
        return intervals;
    }
    intervals.sort_unstable_by_key(|&(start, end)| (start, end));
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(intervals.len());
    for (start, end) in intervals {
        if let Some(last) = merged.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

/// Milliseconds of enabled cut time that ends at or before `ts_ms` (a cut straddling `ts_ms`
/// contributes only its part before `ts_ms`).
fn removed_ms_before(ts_ms: u64, merged: &[(u64, u64)]) -> u64 {
    let mut removed = 0_u64;
    for &(start, end) in merged {
        if end <= ts_ms {
            removed = removed.saturating_add(end - start);
        } else if start < ts_ms {
            removed = removed.saturating_add(ts_ms - start);
            break;
        } else {
            break;
        }
    }
    removed
}

/// Maps redaction tracks onto the **post-cut** timeline the jump-cut exports build: every
/// keyframe's frame index is converted to milliseconds, shifted by the cut time preceding it,
/// and converted back. A keyframe that lands inside a removed span is projected to the nearer
/// surviving boundary (the last millisecond before the cut, or the first millisecond after it),
/// so a track spanning a cut keeps an anchor on both surviving sides instead of interpolating
/// a blind slide across the jump. A track whose keyframes all fall inside cuts — its object is
/// only visible on removed frames — is dropped entirely.
///
/// This is what keeps the non-destructive NLE overlays aligned when the project also carries
/// Smart Auto-Cut spans: the keyframed FCPXML/Premiere XML are applied on the *cut* timeline,
/// so unmapped keyframes would blur the wrong frames (or leak the PII the cuts do not remove).
/// With no enabled cuts the tracks are returned unchanged.
pub fn remap_redaction_tracks_for_cuts(
    tracks: &[RedactionTrack],
    cuts: &[CutSpan],
    fps: f32,
    duration_ms: u64,
) -> Vec<RedactionTrack> {
    let mut merged = normalize_enabled_cuts(cuts);
    if merged.is_empty() {
        return tracks.to_vec();
    }
    if duration_ms > 0 {
        merged = merged
            .iter()
            .map(|&(start, end)| (start.min(duration_ms), end.min(duration_ms)))
            .filter(|&(start, end)| end > start)
            .collect();
        if merged.is_empty() {
            return tracks.to_vec();
        }
    }

    let mut out = Vec::with_capacity(tracks.len());
    for track in tracks {
        // A track whose every keyframe falls inside removed spans is only ever visible on
        // frames the cut deletes — it does not exist on the post-cut timeline, so it is
        // dropped rather than pinned to a boundary it no longer belongs to.
        let all_inside_cuts = !track.keyframes.is_empty()
            && track.keyframes.iter().all(|kf| {
                let kf_ms = frame_to_ms(kf.frame_index, fps);
                merged.iter().any(|&(s, e)| kf_ms >= s && kf_ms < e)
            });
        if all_inside_cuts {
            continue;
        }
        let mut mapped: Vec<RedactionKeyframe> = Vec::with_capacity(track.keyframes.len());
        for kf in &track.keyframes {
            let kf_ms = frame_to_ms(kf.frame_index, fps);
            let target_ms = if let Some(&(cut_start, cut_end)) =
                merged.iter().find(|&&(s, e)| kf_ms >= s && kf_ms < e)
            {
                // Inside a removed span: project to the nearer surviving boundary, expressed
                // in post-cut time (the removed time before that boundary subtracted).
                match cut_start.checked_sub(1) {
                    Some(left_ms) => {
                        let left_post = left_ms - removed_ms_before(left_ms, &merged);
                        let right_post = cut_end - removed_ms_before(cut_end, &merged);
                        if kf_ms - left_ms <= cut_end - kf_ms {
                            left_post
                        } else {
                            right_post
                        }
                    }
                    // The cut reaches t=0: no surviving left boundary exists, project right.
                    None => cut_end - removed_ms_before(cut_end, &merged),
                }
            } else {
                kf_ms.saturating_sub(removed_ms_before(kf_ms, &merged))
            };
            mapped.push(RedactionKeyframe {
                frame_index: ms_to_frames_f(target_ms, fps),
                bbox: kf.bbox,
                confidence: kf.confidence,
            });
        }
        // Two keyframes projected onto the same surviving frame (or two detections that were
        // one frame apart collapsing at a boundary) keep the higher-confidence box.
        mapped.sort_by(|a, b| {
            a.frame_index
                .cmp(&b.frame_index)
                .then(b.confidence.total_cmp(&a.confidence))
        });
        mapped.dedup_by_key(|kf| kf.frame_index);
        if mapped.is_empty() {
            continue;
        }
        out.push(RedactionTrack {
            keyframes: mapped,
            ..track.clone()
        });
    }
    out
}

fn media_display_name(media: &MediaRef) -> String {
    Path::new(&media.path)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Media")
        .to_string()
}

fn redaction_kind_label(kind: RedactionKind) -> &'static str {
    match kind {
        RedactionKind::LicensePlate => "LicensePlate",
        RedactionKind::Face => "Face",
        RedactionKind::ScreenPii => "ScreenPii",
        RedactionKind::QrCode => "QrCode",
    }
}

fn padded_track_keyframes(
    track: &RedactionTrack,
    cfg: &ShieldConfig,
    max_frame_opt: Option<u64>,
) -> Vec<RedactionKeyframe> {
    let mut sorted: Vec<RedactionKeyframe> = track
        .keyframes
        .iter()
        .map(|kf| RedactionKeyframe {
            frame_index: kf.frame_index,
            bbox: kf.bbox.expand(cfg.spatial_padding_ratio),
            confidence: kf.confidence,
        })
        .collect();
    sorted.sort_by_key(|kf| kf.frame_index);

    if sorted.is_empty() {
        return sorted;
    }

    let pad = u64::from(cfg.temporal_padding_frames);
    if pad > 0 {
        let first = sorted[0];
        let last = sorted[sorted.len() - 1];

        let padded_start = first.frame_index.saturating_sub(pad);
        if padded_start < first.frame_index {
            sorted.insert(
                0,
                RedactionKeyframe {
                    frame_index: padded_start,
                    bbox: first.bbox,
                    confidence: first.confidence,
                },
            );
        }

        let raw_end = last.frame_index.saturating_add(pad);
        let padded_end = match max_frame_opt {
            Some(max_f) => raw_end.min(max_f.max(last.frame_index)),
            None => raw_end,
        };
        if padded_end > last.frame_index {
            sorted.push(RedactionKeyframe {
                frame_index: padded_end,
                bbox: last.bbox,
                confidence: last.confidence,
            });
        }
    }

    sorted
}

/// Normalizes a transcript into the cue list every frame-based NLE export
/// shares: blank-text cues are dropped, `map_text` produces each cue's
/// display text, and the result is sorted chronologically (stable, so equal
/// start times keep their original order).
///
/// FCPXML, Premiere/Resolve XMEML, and EDL consumers all walk their events top
/// to bottom and renumber them, so an ASR or hand-edited transcript that is not
/// already sorted would otherwise import out of order with mismatched numbers.
fn ordered_cues<'a>(
    transcript: &'a Transcript,
    map_text: impl Fn(&'a TranscriptSegment) -> String,
) -> Vec<(u64, u64, String)> {
    let mut cues: Vec<(u64, u64, String)> = Vec::new();
    for seg in &transcript.segments {
        // The skip test is the segment's own text, never the mapped text: a
        // speaker label alone must not turn an empty cue into an exported one
        // (a phantom zero-content EDL event), matching the "empty cues are
        // skipped" contract every other export — and ui-web's `orderedNleCues`,
        // from which all three NLE formats are previewed — applies.
        if seg.text.trim().is_empty() {
            continue;
        }
        let text = map_text(seg);
        if text.trim().is_empty() {
            continue;
        }
        cues.push((seg.start_ms, seg.end_ms, text));
    }
    cues.sort_by_key(|(start, end, _)| (*start, *end));
    cues
}

/// Returns a segment's speaker as a whitespace-collapsed label, or the empty
/// string when the segment carries no non-blank speaker — the same sanitizing
/// [`export_plain_text`] applies, so a multi-word name never breaks a
/// one-line metadata field or smuggles a stray newline into it.
fn speaker_label(speaker: Option<&str>) -> String {
    speaker
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Prefixes `text` with the speaker attribution (`Speaker: text`) when the
/// label is non-blank, mirroring the label shape of the plain-text, Markdown,
/// CSV and JSON exports so an NLE metadata field and a transcript export
/// attribute a line the same way.
fn with_speaker_label(text: &str, speaker: &str) -> String {
    if speaker.is_empty() {
        text.to_string()
    } else {
        format!("{speaker}: {text}")
    }
}

/// The [`ordered_cues`] list for subtitle-text exports, with cue ends held at
/// least one whole frame past their start so no NLE sees a zero-length event.
/// Each entry carries the clean cue text plus its whitespace-collapsed speaker
/// label (empty when absent), so the frame-based NLE formats can keep speaker
/// attribution in their metadata fields without altering the caption body.
fn ordered_frame_cues(transcript: &Transcript, fps: f32) -> Vec<(u64, u64, String, String)> {
    let min_dur_ms = frame_duration_ms(fps);
    let mut cues: Vec<(u64, u64, String, String)> = Vec::new();
    for seg in &transcript.segments {
        let text = seg.text.trim();
        if text.is_empty() {
            continue;
        }
        cues.push((
            seg.start_ms,
            seg.end_ms.max(seg.start_ms.saturating_add(min_dur_ms)),
            text.to_string(),
            speaker_label(seg.speaker.as_deref()),
        ));
    }
    // `sort_by_key` is stable, so equal start times keep their original order.
    cues.sort_by_key(|(start, end, _, _)| (*start, *end));
    cues
}

/// Recommended maximum length of one subtitle line, in characters, for the
/// readability pass every caption-format export runs (SRT, WebVTT, ASS).
/// 42 characters is the long-standing broadcast caption convention: it keeps a
/// line readable at any reasonable zoom level and inside legacy caption rails.
pub const RECOMMENDED_MAX_CUE_LINE_CHARS: usize = 42;

/// Recommended maximum number of physical lines per subtitle cue for the
/// readability pass. A cue taller than this is split into consecutive cues at
/// word boundaries instead of towering over the picture.
pub const RECOMMENDED_MAX_CUE_LINES: usize = 2;

/// One caption cue as emitted by the readability pass: `lines.len()` is always
/// within the per-cue line cap once the source cue needed splitting, and
/// `source_idx` is the index of the transcript segment the cue was cut from.
struct ReadableCue {
    start_ms: u64,
    end_ms: u64,
    lines: Vec<String>,
    source_idx: usize,
}

/// Normalizes a segment's caption text into its non-empty trimmed physical
/// lines (CRLF/CR folded to LF first) — the same shape [`export_srt`] prints.
fn normalized_cue_lines(text: &str) -> Vec<String> {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// One wrapped line plus the half-open token range `[token_start, token_end)`
/// of the source words it was packed from.
type WrappedLine = (String, usize, usize);

/// Greedily word-wraps `tokens` into lines of at most `max_chars` characters
/// (counted in Unicode scalar values, like every other length check here). A
/// single word longer than the cap keeps its own line — captions never split
/// mid-word. Returns each line with its token index range for timing lookup.
fn greedy_wrap_lines(tokens: &[&str], max_chars: usize) -> Vec<WrappedLine> {
    let mut lines: Vec<WrappedLine> = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;
    let mut current_start = 0usize;
    for (idx, token) in tokens.iter().enumerate() {
        let tlen = token.chars().count();
        if current.is_empty() {
            current.push_str(token);
            current_len = tlen;
            current_start = idx;
        } else if current_len + 1 + tlen <= max_chars {
            current.push(' ');
            current.push_str(token);
            current_len += 1 + tlen;
        } else {
            lines.push((std::mem::take(&mut current), current_start, idx));
            current.push_str(token);
            current_len = tlen;
            current_start = idx;
        }
    }
    if !current.is_empty() {
        let n = tokens.len();
        lines.push((current, current_start, n));
    }
    lines
}

/// The per-part token ranges of a wrap: the first token of a part's first
/// line through the last token of its last line.
fn part_token_ranges(lines: &[WrappedLine], parts: &[Vec<usize>]) -> Vec<(usize, usize)> {
    parts
        .iter()
        .map(|group| {
            let first = lines[group[0]].1;
            let last = group.iter().map(|&i| lines[i].2).max().unwrap_or(first);
            (first, last)
        })
        .collect()
}

/// Maps each part's token range onto ASR word timings, or `None` when the
/// timings cannot be trusted to line up one-to-one with the cue's words (an
/// LLM-rewritten line, a missing word list, or a single mismatched token), or
/// when they cannot tile the cue without leaving it: every part must hold at
/// least 1 ms inside `[seg_start, seg_end]`, so word timings that overshoot
/// the segment end (a cue trimmed in the editor, ASR word ends past the
/// segment) are refused and the caller falls back to the proportional split.
/// Each part's span is clamped inside the source cue and held strictly past
/// its start, and spans never run backwards.
fn part_spans_from_words(
    words: &[WordTiming],
    tokens: &[&str],
    ranges: &[(usize, usize)],
    seg_start: u64,
    seg_end: u64,
) -> Option<Vec<(u64, u64)>> {
    if words.len() != tokens.len() {
        return None;
    }
    let total_parts = ranges.len();
    let mut spans = Vec::with_capacity(total_parts);
    let mut prev_end = seg_start;
    for (part_idx, &(a, b)) in ranges.iter().enumerate() {
        if b <= a || b > tokens.len() {
            return None;
        }
        for i in a..b {
            if words[i].word.trim() != tokens[i] {
                return None;
            }
        }
        // This part and every later one must still hold at least 1 ms inside
        // the cue, so its start can never reach `seg_end - (parts left)`. The
        // check used to be missing: a word timing that overshoots `seg_end`
        // clamped the previous part's end onto `seg_end`, and every later
        // part became a 1 ms sliver marching past the segment end and
        // overlapping the next cue. The honest tiling no longer fits, so
        // refuse it and let the caller fall back to proportional timing.
        let latest_start = seg_end.saturating_sub((total_parts - part_idx) as u64);
        let start = words[a].start_ms.clamp(seg_start, seg_end).max(prev_end);
        if start > latest_start {
            return None;
        }
        let end = words[b - 1].end_ms.clamp(seg_start, seg_end).max(start + 1);
        spans.push((start, end));
        prev_end = end;
    }
    Some(spans)
}

/// Splits a cue's character weight proportionally across `n` parts: strictly
/// increasing millisecond boundaries from 0 to `duration` (the caller adds the
/// cue start). Callers must guarantee `duration >= n` so every part can hold
/// at least 1 ms without overlapping its neighbour.
fn proportional_boundaries(parts: &[Vec<String>], duration_ms: u64) -> Vec<u64> {
    let weight = |p: &Vec<String>| -> u128 { p.iter().map(|l| l.chars().count() as u128).sum() };
    let total: u128 = parts.iter().map(weight).sum();
    let duration = duration_ms as u128;
    let n = parts.len();
    let mut bounds = vec![0u128; n + 1];
    let mut cum: u128 = 0;
    for (i, part) in parts.iter().enumerate() {
        cum += weight(part);
        bounds[i + 1] = cum.saturating_mul(duration) / total.max(1);
    }
    bounds[n] = duration;
    // Reserve at least 1 ms for every part after `i` before enforcing strict
    // increase. A skewed weight split (one long part, several tiny ones) used
    // to let the `bounds[i - 1] + 1` chain march the final boundary past
    // `duration`, so the last split cue overran the source segment; the
    // backward pass this replaces could never pull the chain back down, since
    // it is always a no-op after the forward pass.
    for (b, room) in bounds[1..n]
        .iter_mut()
        .zip((1..n).rev().map(|k| duration.saturating_sub(k as u128)))
    {
        *b = (*b).min(room);
    }
    for i in 1..=n {
        bounds[i] = bounds[i].max(bounds[i - 1] + 1);
    }
    bounds[n] = duration;
    bounds.into_iter().map(|b| b as u64).collect()
}

/// The readability pass behind every caption-format export: cues that already
/// fit (`<= max_lines_per_cue` non-empty lines) pass through **byte-for-byte
/// unchanged** — manual line breaks are never reflowed — while a taller cue is
/// re-wrapped at word boundaries and split into consecutive cues of at most
/// `max_lines_per_cue` lines.
///
/// Split parts get honest timings: when the segment's ASR word timings map
/// one-to-one onto its words, each part spans exactly the words it prints;
/// otherwise the cue's duration is divided proportionally to each part's
/// character weight. A cue too short to give every part at least 1 ms is left
/// whole rather than fabricating overlapping captions.
fn split_cues_for_readability(
    transcript: &Transcript,
    max_chars_per_line: usize,
    max_lines_per_cue: usize,
) -> Vec<ReadableCue> {
    let max_chars = max_chars_per_line.max(1);
    let max_lines = max_lines_per_cue.max(1);
    let mut cues: Vec<ReadableCue> = Vec::new();
    for (seg_idx, seg) in transcript.segments.iter().enumerate() {
        let lines = normalized_cue_lines(&seg.text);
        if lines.is_empty() {
            continue;
        }
        let duration = seg.end_ms.saturating_sub(seg.start_ms);
        let joined = lines.join(" ");
        let tokens: Vec<&str> = joined.split_whitespace().collect();
        if tokens.is_empty() {
            cues.push(ReadableCue {
                start_ms: seg.start_ms,
                end_ms: seg.end_ms,
                lines,
                source_idx: seg_idx,
            });
            continue;
        }
        let wrapped = greedy_wrap_lines(&tokens, max_chars);
        if wrapped.len() <= max_lines {
            // The cue fits the readability cap as it stands (its own line
            // breaks and manual wraps included): emit it byte-for-byte
            // unchanged so hand-broken captions are never reflowed.
            cues.push(ReadableCue {
                start_ms: seg.start_ms,
                end_ms: seg.end_ms,
                lines,
                source_idx: seg_idx,
            });
            continue;
        }
        // Pack the wrapped lines into chunks of at most `max_lines` lines.
        let mut part_line_indices: Vec<Vec<usize>> = Vec::new();
        for (line_idx, _line) in wrapped.iter().enumerate() {
            match part_line_indices.last_mut() {
                Some(group) if group.len() < max_lines => group.push(line_idx),
                _ => part_line_indices.push(vec![line_idx]),
            }
        }
        if part_line_indices.len() < 2 || duration < part_line_indices.len() as u64 {
            // Cannot split into >= 2 parts, or the cue is too short to hand
            // every part at least 1 ms — keep the whole cue untouched.
            cues.push(ReadableCue {
                start_ms: seg.start_ms,
                end_ms: seg.end_ms,
                lines,
                source_idx: seg_idx,
            });
            continue;
        }
        let part_lines: Vec<Vec<String>> = part_line_indices
            .iter()
            .map(|group| group.iter().map(|&i| wrapped[i].0.clone()).collect())
            .collect();
        let spans = part_spans_from_words(
            &seg.words,
            &tokens,
            &part_token_ranges(&wrapped, &part_line_indices),
            seg.start_ms,
            seg.end_ms,
        )
        .unwrap_or_else(|| {
            let bounds = proportional_boundaries(&part_lines, duration);
            bounds
                .windows(2)
                .map(|w| (seg.start_ms + w[0], seg.start_ms + w[1]))
                .collect()
        });
        cues.extend(
            part_lines
                .into_iter()
                .zip(spans)
                .map(|(ls, (s, e))| ReadableCue {
                    start_ms: s,
                    end_ms: e,
                    lines: ls,
                    source_idx: seg_idx,
                }),
        );
    }
    // `sort_by_key` is stable, so equal start times keep their original order.
    cues.sort_by_key(|c| (c.start_ms, c.end_ms));
    cues
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(ch),
            c if xml_char_is_legal(c) => out.push(c),
            // XML 1.0 §2.2 allows only #x9 | #xA | #xD | [#x20-#xD7FF] |
            // [#xE000-#xFFFD] | [#x10000-#x10FFFF], noncharacters excluded.
            // Everything else — the C0 controls (NUL, BEL, VT, FF, ESC) an
            // ANSI paste, a corrupted subtitle file, or a hand-edited project
            // can smuggle in, plus the XML noncharacters — would make the
            // whole document ill-formed for xmllint ("PCDATA invalid Char
            // value"), Final Cut Pro, and Premiere, so one invisible byte
            // must not reject the entire export. Drop it. DEL and the C1
            // controls are inside [#x20-#xD7FF] and stay: legal data is
            // never destroyed.
            _ => {}
        }
    }
    out
}

/// Whether `c` is inside the XML 1.0 `Char` production (noncharacters
/// excluded). Parity twin: the TS `xmlCharIsLegal` in `domainExt.ts`.
fn xml_char_is_legal(c: char) -> bool {
    let u = c as u32;
    let in_range = (0x20..=0xD7FF).contains(&u)
        || (0xE000..=0xFFFD).contains(&u)
        || (0x10000..=0x10FFFF).contains(&u);
    in_range && (u & 0xFFFE) != 0xFFFE && !(0xFDD0..=0xFDEF).contains(&u)
}

/// Exports a `Transcript` to standard SubRip (`.srt`) format.
///
/// Cues go through the readability pass ([`split_cues_for_readability`]): a cue
/// taller than [`RECOMMENDED_MAX_CUE_LINES`] lines is split into consecutive
/// word-boundary cues timed by the segment's ASR word timings when they map
/// one-to-one, and proportionally otherwise. Cues are then emitted in
/// chronological order (stable by start time) and are renumbered sequentially,
/// since SRT consumers expect ascending, gap-free numbering. Cues whose end
/// does not pass their start get their end bumped by 1 ms, avoiding the
/// degenerate zero-length cues that many players and validators (VLC, ffmpeg,
/// YouTube) silently drop or reject.
pub fn export_srt(transcript: &Transcript) -> String {
    let cues = split_cues_for_readability(
        transcript,
        RECOMMENDED_MAX_CUE_LINE_CHARS,
        RECOMMENDED_MAX_CUE_LINES,
    );

    let mut out = String::new();
    for (cue_idx, cue) in cues.iter().enumerate() {
        let end_ms = cue.end_ms.max(cue.start_ms.saturating_add(1));
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            cue_idx + 1,
            format_srt_timestamp(cue.start_ms),
            format_srt_timestamp(end_ms),
            cue.lines.join("\n")
        ));
    }
    out
}

/// Formats a millisecond offset as a WebVTT timestamp (`HH:MM:SS.mmm`).
fn format_vtt_timestamp(ms: u64) -> String {
    format_srt_timestamp(ms).replace(',', ".")
}

/// Returns true when `locale` is a conservative BCP-47 tag safe to embed in a
/// WebVTT `language:` header line (letters/digits and hyphens only, e.g.
/// `en-US`, `vi-VN`, `pt-BR`). Anything else is rejected so the header can
/// never be corrupted by arbitrary transcript metadata.
fn is_safe_vtt_language(locale: &str) -> bool {
    let bytes = locale.as_bytes();
    if bytes.is_empty() || bytes.len() > 16 {
        return false;
    }
    // Shape: <2-3 letter language> followed by zero or more subtags such as
    // `-US`, `-Latn`, or `-001`. Enforced structurally instead of a regex.
    locale.split('-').enumerate().all(|(i, part)| match i {
        0 => part.len() >= 2 && part.len() <= 3 && part.chars().all(|c| c.is_ascii_alphabetic()),
        _ => !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric()),
    })
}

/// Returns a sanitized WebVTT voice-span name for `speaker`, or `None` when
/// the speaker cannot be safely embedded as a `<v Name>` tag: empty after
/// trimming, over 64 characters, or carrying `<`, `>`, CR/LF, tab, or any
/// other control character that could break the cue line or inject markup.
fn safe_vtt_voice(speaker: Option<&str>) -> Option<String> {
    let name = speaker?.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return None;
    }
    if name
        .chars()
        .any(|c| matches!(c, '<' | '>' | '\n' | '\r' | '\t') || c.is_control())
    {
        return None;
    }
    Some(name.to_string())
}

/// Exports a `Transcript` to WebVTT (`.vtt`) format.
///
/// WebVTT is the caption format consumed by HTML5 `<track>` elements, YouTube
/// caption uploads, and most web video players. Like [`export_srt`], cues are
/// emitted in chronological order (stable by start time), empty cues are
/// skipped, and zero-length cue ends are bumped by 1 ms so players keep them.
/// Cue identifiers are omitted (WebVTT cues may be anonymous). When the
/// transcript carries a safe BCP-47 `locale`, a `language:` header annotation
/// is emitted so players and caption uploaders can label and auto-select the
/// track. A cue whose segment carries a [`safe_vtt_voice`]-clean `speaker`
/// gets a `<v Name>` voice span prepended to its first line, so HTML5 players
/// and caption tools can attribute the line to a speaker; unsafe speaker
/// strings are dropped rather than embedded. Cues first go through the
/// readability pass ([`split_cues_for_readability`]), so a split long utterance
/// becomes consecutive captions — each carrying the speaker span — instead of
/// one tower of lines.
pub fn export_webvtt(transcript: &Transcript) -> String {
    let cues = split_cues_for_readability(
        transcript,
        RECOMMENDED_MAX_CUE_LINE_CHARS,
        RECOMMENDED_MAX_CUE_LINES,
    );
    let voices: Vec<Option<String>> = transcript
        .segments
        .iter()
        .map(|seg| safe_vtt_voice(seg.speaker.as_deref()))
        .collect();

    // The locale is trimmed before the safety check so a whitespace-padded tag
    // (`" en-US "` from a hand-edited project file) still earns its header line,
    // and the trimmed tag is what gets emitted — mirroring `renderExportLocal`
    // in `apps/ui-web`, which trims before both the check and the output. An
    // untrimmed locale would otherwise make the desktop file disagree with the
    // web previewer's header (`language:en` vs no language line at all).
    let locale = transcript.locale.trim();
    let mut out = if is_safe_vtt_language(locale) {
        format!("WEBVTT\nlanguage:{locale}\n\n")
    } else {
        String::from("WEBVTT\n\n")
    };
    // Voice spans survive the readability pass through each cue's source
    // segment index, so every part of a split utterance keeps the speaker.
    for cue in cues.iter() {
        let end_ms = cue.end_ms.max(cue.start_ms.saturating_add(1));
        let mut text_lines = cue.lines.clone();
        if let Some(name) = &voices[cue.source_idx] {
            text_lines[0] = format!("<v {name}>{}", text_lines[0]);
        }
        out.push_str(&format!(
            "{} --> {}\n{}\n\n",
            format_vtt_timestamp(cue.start_ms),
            format_vtt_timestamp(end_ms),
            text_lines.join("\n")
        ));
    }
    out
}

/// Escapes a field per RFC 4180: wraps it in double quotes when it contains a
/// comma, quote, CR, or LF, and doubles any embedded double quotes.
/// Returns true when a CSV field could be evaluated as a spreadsheet formula.
///
/// Excel, Numbers, and Google Sheets treat a cell whose text begins with `=`,
/// `+`, `-`, or `@` as a formula, and a leading space or tab can hide that
/// character without stopping the evaluation. ASR text or speaker names that
/// merely *say* `=HYPERLINK(...)` or `@SUM(...)` would then execute inside the
/// viewer's spreadsheet the moment the exported CSV is opened (CSV/formula
/// injection, OWASP). Kept in parity with `renderExportLocal` in `apps/ui-web`.
fn is_formula_injection_risk(raw: &str) -> bool {
    matches!(
        raw.trim_start_matches([' ', '\t']).chars().next(),
        Some('=' | '+' | '-' | '@')
    )
}

fn escape_csv_field(raw: &str) -> String {
    // Neutralize formula injection first: the `'` guard goes on the outside of
    // the RFC 4180 quoting so a quoted payload like `"=cmd|..."` is defused
    // too. Every major spreadsheet renders the prefixed apostrophe as literal
    // text instead of evaluating the cell.
    let guarded = if is_formula_injection_risk(raw) {
        format!("'{raw}")
    } else {
        raw.to_string()
    };
    if guarded.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", guarded.replace('"', "\"\""))
    } else {
        guarded
    }
}

/// Exports a `Transcript` to spreadsheet-friendly CSV (`.csv`).
///
/// Emits a UTF-8 BOM (so Excel/Numbers/Sheets detect UTF-8 for CJK & accented
/// text) followed by a header row `index,start_ms,end_ms,start_timecode,
/// end_timecode,speaker,text` and one RFC 4180-escaped row per cue. Like
/// [`export_srt`], cues are emitted in chronological order (stable by start
/// time), empty cues are skipped, and zero-length cue ends are bumped by 1 ms.
/// `start_ms`/`end_ms` stay machine-readable for scripts and data analysis.
/// Speaker and text cells that would be parsed as a spreadsheet formula (a
/// leading `=`, `+`, `-`, or `@`, even behind spaces or tabs) are prefixed
/// with a literal `'` so opening the file cannot execute a payload.
pub fn export_csv(transcript: &Transcript) -> String {
    let mut cues: Vec<(u64, u64, Vec<String>, String)> = Vec::new();
    for seg in &transcript.segments {
        let normalized = seg.text.replace("\r\n", "\n").replace('\r', "\n");
        let lines: Vec<String> = normalized
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        if lines.is_empty() {
            continue;
        }
        let speaker = seg
            .speaker
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        cues.push((seg.start_ms, seg.end_ms, lines, speaker));
    }
    // `sort_by_key` is stable, so equal start times keep their original order.
    cues.sort_by_key(|(start, end, _, _)| (*start, *end));

    let mut out = String::from("\u{feff}");
    out.push_str("index,start_ms,end_ms,start_timecode,end_timecode,speaker,text\n");
    for (cue_idx, (start_ms, end_ms, lines, speaker)) in cues.iter().enumerate() {
        let end_ms = (*end_ms).max(start_ms.saturating_add(1));
        out.push_str(&format!(
            "{},{},{},{},{},{},{}\n",
            cue_idx + 1,
            start_ms,
            end_ms,
            format_vtt_timestamp(*start_ms),
            format_vtt_timestamp(end_ms),
            escape_csv_field(speaker),
            escape_csv_field(&lines.join("\n"))
        ));
    }
    out
}

/// Exports a `Transcript` to a machine-readable JSON document (`.json`).
///
/// Emits `{ "version": 1, "locale": …, "cues": [ … ] }` where each cue carries
/// the same fields as [`export_csv`] rows: `index`, `start_ms`, `end_ms`,
/// human-readable `start_timecode`/`end_timecode` (`HH:MM:SS.mmm`), trimmed
/// `speaker`, `text`, plus a `words` array of the cue's ASR word-level
/// timestamps (`word`, `start_ms`, `end_ms`, `confidence`, verbatim; empty
/// when the backend produced none). Like [`export_srt`], cues are emitted in
/// chronological order (stable by start time), empty cues are skipped, and
/// zero-length cue ends are bumped by 1 ms. Useful for pipeline scripting and
/// for round-tripping subtitles into other tools.
pub fn export_json(transcript: &Transcript) -> String {
    type JsonCue = (u64, u64, Vec<String>, String, Vec<WordTiming>);
    let mut cues: Vec<JsonCue> = Vec::new();
    for seg in &transcript.segments {
        let normalized = seg.text.replace("\r\n", "\n").replace('\r', "\n");
        let lines: Vec<String> = normalized
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        if lines.is_empty() {
            continue;
        }
        let speaker = seg
            .speaker
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        cues.push((seg.start_ms, seg.end_ms, lines, speaker, seg.words.clone()));
    }
    // `sort_by_key` is stable, so equal start times keep their original order.
    cues.sort_by_key(|(start, end, _, _, _)| (*start, *end));

    let cue_json: Vec<serde_json::Value> = cues
        .iter()
        .enumerate()
        .map(|(cue_idx, (start_ms, end_ms, lines, speaker, words))| {
            let end_ms = (*end_ms).max(start_ms.saturating_add(1));
            serde_json::json!({
                "index": cue_idx + 1,
                "start_ms": start_ms,
                "end_ms": end_ms,
                "start_timecode": format_vtt_timestamp(*start_ms),
                "end_timecode": format_vtt_timestamp(end_ms),
                "speaker": speaker,
                "text": lines.join("\n"),
                "words": words
                    .iter()
                    .map(|w| serde_json::json!({
                        "word": w.word,
                        "start_ms": w.start_ms,
                        "end_ms": w.end_ms,
                        "confidence": w.confidence,
                    }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();

    let doc = serde_json::json!({
        "version": 1,
        "locale": transcript.locale,
        "cues": cue_json,
    });
    let mut out = serde_json::to_string_pretty(&doc)
        .unwrap_or_else(|_| String::from("{\"version\":1,\"locale\":\"\",\"cues\":[]}"));
    out.push('\n');
    out
}

/// Converts a `#RRGGBB` (or `#RGB`) hex string into ASS `&HAABBGGRR` colour format.
/// Falls back to opaque black for malformed input.
fn hex_color_to_ass(raw: &str) -> String {
    let hex = raw.trim().trim_start_matches('#');
    let expanded = if hex.len() == 3 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        hex.chars().flat_map(|c| [c, c]).collect::<String>()
    } else if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        hex.to_string()
    } else {
        return "&H00000000".to_string();
    };
    let r = &expanded[0..2];
    let g = &expanded[2..4];
    let b = &expanded[4..6];
    format!("&H00{b}{g}{r}")
}

/// Exports a `Transcript` to Advanced SubStation Alpha (`.ass`) format with the
/// default TinyCut style.
pub fn export_ass(transcript: &Transcript) -> String {
    export_ass_with_style(transcript, &SubtitleStyle::default())
}

/// Exports a `Transcript` to Advanced SubStation Alpha (`.ass`) format using a
/// creator-configurable [`SubtitleStyle`]. Invalid style values are sanitized
/// (clamped sizes, fallback colors) instead of failing the export.
///
/// Like [`export_srt`], dialogue events are emitted in chronological order
/// (stable by start time) after the readability pass
/// ([`split_cues_for_readability`]) has split oversized cues into consecutive
/// events. ASS timestamps have 1/100-second resolution, so a cue whose end
/// truncates to (or before) its start centisecond gets its end bumped by 1
/// centisecond; players otherwise drop zero-length events.
pub fn export_ass_with_style(transcript: &Transcript, style: &SubtitleStyle) -> String {
    let style = style.sanitized();
    let primary = hex_color_to_ass(&style.primary_color);
    let outline = hex_color_to_ass(&style.outline_color);
    let font_name = style.font_name.replace([',', '{', '}', '\r', '\n'], " ");
    let mut out = String::from(
        "[Script Info]\n\
         Title: TinyCut Subtitles\n\
         ScriptType: v4.00+\n\
         PlayResX: 1920\n\
         PlayResY: 1080\n\n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n",
    );
    out.push_str(&format!(
        "Style: Default,{font_name},{font_size},{primary},&H000000FF,{outline},&H64000000,{bold},0,0,0,100,100,0,0,1,{outline_width},{shadow},2,40,40,{margin_v},1\n\n\
         [Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
        font_name = font_name,
        font_size = style.font_size,
        primary = primary,
        outline = outline,
        bold = if style.bold { -1 } else { 0 },
        outline_width = style.outline,
        shadow = style.shadow,
        margin_v = style.margin_v,
    ));

    let cues = split_cues_for_readability(
        transcript,
        RECOMMENDED_MAX_CUE_LINE_CHARS,
        RECOMMENDED_MAX_CUE_LINES,
    );
    let mut events: Vec<(u64, u64, String, String)> = Vec::new();
    for cue in &cues {
        // Escape ASS override braces `{`/`}` so literal braces in tech subtitles are preserved.
        let text = cue
            .lines
            .join("\n")
            .replace('{', "\\{")
            .replace('}', "\\}")
            .replace('\n', "\\N");
        let speaker: String = transcript.segments[cue.source_idx]
            .speaker
            .as_deref()
            .unwrap_or("")
            .replace([',', '\r', '\n'], " ")
            .trim()
            .to_string();
        events.push((cue.start_ms, cue.end_ms, speaker, text));
    }
    // `split_cues_for_readability` already sorts chronologically (stably).
    for (start_ms, end_ms, speaker, text) in &events {
        let start_cs = start_ms / 10;
        // Keep the end strictly past the start in centisecond resolution.
        let end_cs = (*end_ms / 10).max(start_cs + 1);
        out.push_str(&format!(
            "Dialogue: 0,{},{},Default,{},0,0,0,,{}\n",
            format_ass_timestamp_cs(start_cs),
            format_ass_timestamp_cs(end_cs),
            speaker,
            text
        ));
    }
    out
}

/// Exports a `Transcript` to Final Cut Pro XML (`.fcpxml` v1.10) with rational millisecond timebases.
///
/// Titles are emitted in chronological order and renumbered sequentially, blank
/// cues are skipped, and each title is held for at least one whole frame so FCP
/// never imports a sub-frame (and therefore invisible) caption. The sequence
/// duration grows to cover a bumped title end, so a zero-length cue parked at
/// the very end of the media still fits inside the timeline. A cue with a
/// non-blank speaker keeps its attribution in the title's `name` attribute
/// (`Sub N — Speaker`); the caption `<text>` body stays speaker-free so the
/// rendered line is never altered.
pub fn export_fcpxml(transcript: &Transcript, media: &MediaRef) -> String {
    let (width, height, fps_f, fps_int) = media_dims_and_fps(media);
    let frame_duration = fcpxml_frame_duration(fps_f, fps_int);
    let cues = ordered_frame_cues(transcript, fps_f);
    let total_ms = media
        .duration_ms
        .max(cues.iter().map(|(_, end, _, _)| *end).max().unwrap_or(0));

    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE fcpxml>\n\
         <fcpxml version=\"1.10\">\n\
           <resources>\n\
             <format id=\"r1\" name=\"FFVideoFormat{}p{}\" frameDuration=\"{}\" width=\"{}\" height=\"{}\"/>\n\
             <effect id=\"r2\" name=\"Basic Title\" uid=\".../Titles.localized/Bumper:Opener.localized/Basic Title.localized/Basic Title.moti\"/>\n\
           </resources>\n\
           <library>\n\
             <event name=\"TinyCut Export\">\n\
               <project name=\"TinyCut Subtitles\">\n\
                 <sequence format=\"r1\" duration=\"{}/1000s\">\n\
                   <spine>\n\
                     <gap name=\"Subtitle Track\" offset=\"0/1000s\" duration=\"{}/1000s\">\n",
        height, fps_int, frame_duration, width, height, total_ms, total_ms
    );

    for (idx, (start_ms, end_ms, text, speaker)) in cues.iter().enumerate() {
        let dur_ms = end_ms.saturating_sub(*start_ms);
        let escaped = escape_xml(text);
        // Attribution rides the title name, never the caption body, so the
        // rendered line stays exactly what was said.
        let title_name = if speaker.is_empty() {
            format!("Sub {}", idx + 1)
        } else {
            format!("Sub {} — {}", idx + 1, escape_xml(speaker))
        };
        out.push_str(&format!(
            "                       <title ref=\"r2\" lane=\"1\" name=\"{title_name}\" offset=\"{}/1000s\" duration=\"{}/1000s\" start=\"{}/1000s\">\n\
                                     <text><text-style ref=\"ts{}\">{}</text-style></text>\n\
                                     <text-style-def id=\"ts{}\"><text-style font=\"Inter\" fontSize=\"48\" alignment=\"center\"/></text-style-def>\n\
                                   </title>\n",
            start_ms,
            dur_ms,
            start_ms,
            idx + 1,
            escaped,
            idx + 1
        ));
    }

    out.push_str(
        "                     </gap>\n\
                   </spine>\n\
                 </sequence>\n\
               </project>\n\
             </event>\n\
           </library>\n\
         </fcpxml>\n",
    );
    out
}

/// Exports a `Transcript` to Premiere Pro / DaVinci Resolve XMEML v5 (`.xml`) marker track.
///
/// Markers are chronological, renumbered from 1, blank cues are skipped, and a
/// marker's `out` is always held at least one frame past its `in` — Premiere
/// rejects a marker whose out point does not pass its in point. The sequence
/// duration covers the last marker as well as the media, so nothing is cut off.
/// A cue with a non-blank speaker keeps its attribution in the marker comment
/// (`Speaker: text`), so moving a multi-speaker transcript into Resolve or
/// Premiere does not flatten every voice into the same anonymous marker.
pub fn export_premiere_xml(transcript: &Transcript, media: &MediaRef) -> String {
    let (_width, _height, fps_f, timebase) = media_dims_and_fps(media);
    let ntsc_flag = if is_ntsc_fps(fps_f) { "TRUE" } else { "FALSE" };

    let markers: Vec<(u64, u64, String)> = ordered_frame_cues(transcript, fps_f)
        .into_iter()
        .map(|(start_ms, end_ms, text, speaker)| {
            let in_frame = ms_to_frames_f(start_ms, fps_f);
            // A cue can be shorter than one frame in milliseconds yet still round
            // to the same frame at both ends, so guard in frame space too.
            let out_frame = ms_to_frames_f(end_ms, fps_f).max(in_frame.saturating_add(1));
            (in_frame, out_frame, with_speaker_label(&text, &speaker))
        })
        .collect();

    let total_frames = markers
        .iter()
        .map(|(_, out_frame, _)| *out_frame)
        .max()
        .unwrap_or(0)
        .max(ms_to_frames_f(media.duration_ms, fps_f));

    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <xmeml version=\"5\">\n\
           <sequence>\n\
             <name>TinyCut Subtitles</name>\n\
             <duration>{total_frames}</duration>\n\
             <rate><timebase>{timebase}</timebase><ntsc>{ntsc_flag}</ntsc></rate>\n"
    );

    for (idx, (in_frame, out_frame, text)) in markers.iter().enumerate() {
        let escaped = escape_xml(text);
        out.push_str(&format!(
            "             <marker>\n\
                           <name>Sub {}</name>\n\
                           <comment>{}</comment>\n\
                           <in>{}</in>\n\
                           <out>{}</out>\n\
                         </marker>\n",
            idx + 1,
            escaped,
            in_frame,
            out_frame
        ));
    }

    out.push_str("           </sequence>\n</xmeml>\n");
    out
}

/// Exports a `Transcript` to CMX 3600 EDL (`.edl`) for DaVinci Resolve and Premiere Pro.
///
/// Events are chronological and numbered from 1 in that order, blank cues are
/// skipped, and each event's OUT timecode is held at least one frame past its
/// IN so no conforming tool sees a zero-length event. A cue with a non-blank
/// speaker keeps its attribution in the clip name (`Speaker: text`), so a
/// multi-speaker conform does not lose who said what.
pub fn export_edl(transcript: &Transcript, fps: f32) -> String {
    let fps_f = safe_fps(fps);
    let fps_int = fps_int_of(fps_f);

    let mut out = String::from("TITLE: TinyCut Subtitles\nFCM: NON-DROP FRAME\n\n");
    let mut event_idx = 0_usize;
    for (start_ms, end_ms, clip_comment) in ordered_cues(transcript, |seg| {
        let text = seg.text.split_whitespace().collect::<Vec<_>>().join(" ");
        with_speaker_label(&text, &speaker_label(seg.speaker.as_deref()))
    }) {
        event_idx += 1;
        let src_in_frames = ms_to_frames_f(start_ms, fps_f);
        let src_out_frames = ms_to_frames_f(end_ms, fps_f).max(src_in_frames.saturating_add(1));
        let src_in_tc = format_smpte_frames(src_in_frames, fps_int);
        let src_out_tc = format_smpte_frames(src_out_frames, fps_int);
        out.push_str(&format!(
            "{:03}  AX       V     C        {} {} {} {}\n* FROM CLIP NAME: {}\n\n",
            event_idx, src_in_tc, src_out_tc, src_in_tc, src_out_tc, clip_comment
        ));
    }
    out
}

/// Exports a `Transcript` to a plain-text (`.txt`) transcript: one
/// `[HH:MM:SS] text` line per segment, in chronological order.
///
/// Empty cues are skipped and embedded line breaks are collapsed to spaces,
/// mirroring the chronological/renumbering hygiene of `export_srt` so docs,
/// notes, and email pastes stay clean.
/// Exports a `Transcript` as a plain-text (`.txt`) transcript: one
/// `[HH:MM:SS] text` line per cue in chronological order, with a
/// `Speaker: ` label between the timecode and the text when the cue carries a
/// non-blank speaker — so a multi-speaker transcript keeps its attributions
/// like the WebVTT, ASS, Markdown, CSV and JSON formats do, instead of
/// flattening every voice into the same anonymous line. The speaker is
/// whitespace-collapsed (a multi-word name never breaks the one-line-per-cue
/// shape), a speaker that is blank after trimming exports without a label,
/// empty cues are skipped, and embedded line breaks collapse to spaces.
pub fn export_plain_text(transcript: &Transcript) -> String {
    // (start_ms, end_ms, speaker, text)
    let mut cues: Vec<(u64, u64, String, String)> = Vec::new();
    for seg in &transcript.segments {
        let text: String = seg
            .text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .split('\n')
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if text.is_empty() {
            continue;
        }
        // Collapse speaker whitespace so a multi-word name never splits the
        // line or smuggles a stray newline between the label and the text.
        let speaker: String = seg
            .speaker
            .as_deref()
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        cues.push((seg.start_ms, seg.end_ms, speaker, text));
    }
    // `sort_by_key` is stable, so equal start times keep their original order.
    cues.sort_by_key(|(start, end, _, _)| (*start, *end));

    let mut out = String::new();
    for (start_ms, _, speaker, text) in cues {
        let total_secs = start_ms / 1_000;
        let hours = total_secs / 3_600;
        let minutes = (total_secs % 3_600) / 60;
        let seconds = total_secs % 60;
        if speaker.is_empty() {
            out.push_str(&format!("[{hours:02}:{minutes:02}:{seconds:02}] {text}\n"));
        } else {
            out.push_str(&format!(
                "[{hours:02}:{minutes:02}:{seconds:02}] {speaker}: {text}\n"
            ));
        }
    }
    out
}

/// Exports a `Transcript` as a Markdown (`.md`) transcript for show notes, docs, and
/// README snippets: a `# Transcript` heading followed by one bullet per cue in
/// chronological order — `` - `[HH:MM:SS]` **Speaker:** text `` — with the bold speaker
/// label only when the cue carries one.
///
/// Empty cues are skipped and embedded line breaks are collapsed to spaces (a hard
/// break would split a bullet into a stray paragraph), mirroring the chronological
/// hygiene of [`export_plain_text`]. A transcript with no speakable cues exports the
/// heading alone, never a dangling list.
pub fn export_markdown_transcript(transcript: &Transcript) -> String {
    // (start_ms, end_ms, speaker, text)
    let mut cues: Vec<(u64, u64, String, String)> = Vec::new();
    for seg in &transcript.segments {
        let text: String = seg
            .text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .split('\n')
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if text.is_empty() {
            continue;
        }
        // Collapse speaker whitespace so a multi-word name never splits the bullet
        // or smuggles a stray newline into the bold label.
        let speaker: String = seg
            .speaker
            .as_deref()
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        cues.push((seg.start_ms, seg.end_ms, speaker, text));
    }
    // `sort_by_key` is stable, so equal start times keep their original order.
    cues.sort_by_key(|(start, end, _, _)| (*start, *end));

    let mut out = String::from("# Transcript\n");
    if cues.is_empty() {
        return out;
    }
    out.push('\n');
    for (start_ms, _, speaker, text) in cues {
        let total_secs = start_ms / 1_000;
        let hours = total_secs / 3_600;
        let minutes = (total_secs % 3_600) / 60;
        let seconds = total_secs % 60;
        if speaker.is_empty() {
            out.push_str(&format!(
                "- `[{hours:02}:{minutes:02}:{seconds:02}]` {text}\n"
            ));
        } else {
            out.push_str(&format!(
                "- `[{hours:02}:{minutes:02}:{seconds:02}]` **{speaker}:** {text}\n"
            ));
        }
    }
    out
}

/// Exports non-destructive privacy redaction overlays as Final Cut Pro XML (`.fcpxml` v1.10)
/// with keyframed `adjust-crop` and `filter-video` Gaussian Blur / Pixellate / Shape Mask clips.
///
/// Only active tracks (`enabled && !whitelisted && !keyframes.is_empty()`) are exported, with
/// `cfg.spatial_padding_ratio` applied via `NormalizedBox::expand` and `cfg.temporal_padding_frames`
/// applied at track start and end.
/// Exports non-destructive redaction overlays for Final Cut Pro. When `cuts` carries enabled
/// Smart Auto-Cut spans, every track's keyframes are remapped onto the post-cut timeline first
/// (see [`remap_redaction_tracks_for_cuts`]), so the overlay aligns with the jump-cut video the
/// same project exports instead of drifting onto unrelated frames.
pub fn export_redaction_fcpxml(
    tracks: &[RedactionTrack],
    media: &MediaRef,
    cfg: &ShieldConfig,
    cuts: &[CutSpan],
) -> String {
    let (width, height, fps_f, fps_int) = media_dims_and_fps(media);
    let frame_duration = fcpxml_frame_duration(fps_f, fps_int);
    let merged_cuts = normalize_enabled_cuts(cuts);
    let removed_ms: u64 = if media.duration_ms > 0 {
        merged_cuts
            .iter()
            .map(|&(start, end)| {
                end.min(media.duration_ms)
                    .saturating_sub(start.min(media.duration_ms))
            })
            .sum()
    } else {
        0
    };
    let effective_duration_ms = media.duration_ms.saturating_sub(removed_ms);
    let max_frame_opt =
        (media.duration_ms > 0).then(|| ms_to_frames_f(effective_duration_ms, fps_f));

    let remapped = remap_redaction_tracks_for_cuts(tracks, cuts, fps_f, media.duration_ms);
    let active_tracks: Vec<(&RedactionTrack, Vec<RedactionKeyframe>)> = remapped
        .iter()
        .filter(|t| t.enabled && !t.whitelisted && !t.keyframes.is_empty())
        .map(|t| (t, padded_track_keyframes(t, cfg, max_frame_opt)))
        .collect();

    let max_track_ms = active_tracks
        .iter()
        .filter_map(|(_, kfs)| kfs.last())
        .map(|kf| frame_to_ms(kf.frame_index.saturating_add(1), fps_f))
        .max()
        .unwrap_or(0);
    let total_ms = effective_duration_ms.max(max_track_ms).max(1);

    let (effect_name, effect_uid, effect_amount) = match cfg.blur_style {
        BlurStyle::Gaussian => (
            "Gaussian Blur",
            ".../Effects.localized/Blur.localized/Gaussian.localized/Gaussian.moef",
            50,
        ),
        BlurStyle::Pixelate => (
            "Pixellate",
            ".../Effects.localized/Stylize.localized/Pixellate.localized/Pixellate.moef",
            24,
        ),
        BlurStyle::SolidMask => (
            "Shape Mask",
            ".../Effects.localized/Masks.localized/Shape Mask.localized/Shape Mask.moef",
            100,
        ),
    };

    let clip_name = escape_xml(&media_display_name(media));
    let asset_src = escape_xml(&path_to_file_uri(&media.path));

    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE fcpxml>\n\
         <fcpxml version=\"1.10\">\n\
           <resources>\n\
             <format id=\"r1\" name=\"FFVideoFormat{height}p{fps_int}\" frameDuration=\"{frame_duration}\" width=\"{width}\" height=\"{height}\"/>\n\
             <asset id=\"r2\" name=\"{clip_name}\" start=\"0/1000s\" duration=\"{total_ms}/1000s\" hasVideo=\"1\" format=\"r1\">\n\
               <media-rep kind=\"original-media\" src=\"{asset_src}\"/>\n\
             </asset>\n\
             <effect id=\"r3\" name=\"{effect_name}\" uid=\"{effect_uid}\"/>\n\
           </resources>\n\
           <library>\n\
             <event name=\"TinyCut Privacy Shield\">\n\
               <project name=\"TinyCut Redaction Overlay\">\n\
                 <sequence format=\"r1\" duration=\"{total_ms}/1000s\">\n\
                   <spine>\n\
                     <asset-clip ref=\"r2\" name=\"{clip_name}\" offset=\"0/1000s\" start=\"0/1000s\" duration=\"{total_ms}/1000s\">\n"
    );

    for (idx, (track, kfs)) in active_tracks.iter().enumerate() {
        let first = kfs[0];
        let last = kfs[kfs.len() - 1];
        let start_ms = frame_to_ms(first.frame_index, fps_f);
        // Exclusive end frame covers `last.frame_index` completely so the final PII frame is never leaked.
        let end_frame = last.frame_index.saturating_add(1);
        let end_ms = frame_to_ms(end_frame, fps_f);
        let dur_ms = end_ms.saturating_sub(start_ms).max(1);
        let lane = idx + 1;
        let kind_label = redaction_kind_label(track.kind);

        let left0 = first.bbox.x * 100.0;
        let right0 = (1.0 - (first.bbox.x + first.bbox.w)).max(0.0) * 100.0;
        let top0 = first.bbox.y * 100.0;
        let bottom0 = (1.0 - (first.bbox.y + first.bbox.h)).max(0.0) * 100.0;

        out.push_str(&format!(
            "                       <asset-clip ref=\"r2\" lane=\"{lane}\" name=\"Shield Track {} ({kind_label})\" offset=\"{start_ms}/1000s\" start=\"{start_ms}/1000s\" duration=\"{dur_ms}/1000s\">\n\
                                     <adjust-crop mode=\"trim\">\n\
                                       <trim-rect left=\"{left0:.4}\" right=\"{right0:.4}\" top=\"{top0:.4}\" bottom=\"{bottom0:.4}\">\n",
            track.track_id
        ));

        for (param_name, extractor) in [
            (
                "left",
                (|b: NormalizedBox| b.x * 100.0) as fn(NormalizedBox) -> f32,
            ),
            ("right", |b: NormalizedBox| {
                (1.0 - (b.x + b.w)).max(0.0) * 100.0
            }),
            ("top", |b: NormalizedBox| b.y * 100.0),
            ("bottom", |b: NormalizedBox| {
                (1.0 - (b.y + b.h)).max(0.0) * 100.0
            }),
        ] {
            out.push_str(&format!(
                "                                         <param name=\"{param_name}\">\n\
                                                           <keyframeAnimation>\n"
            ));
            for kf in kfs {
                let t_ms = frame_to_ms(kf.frame_index, fps_f);
                let val = extractor(kf.bbox);
                out.push_str(&format!(
                    "                                             <keyframe time=\"{t_ms}/1000s\" value=\"{val:.4}\"/>\n"
                ));
            }
            out.push_str(
                "                                           </keyframeAnimation>\n\
                                         </param>\n",
            );
        }

        out.push_str(&format!(
            "                                       </trim-rect>\n\
                                     </adjust-crop>\n\
                                     <filter-video ref=\"r3\" name=\"{effect_name}\">\n\
                                       <param name=\"Amount\" value=\"{effect_amount}\"/>\n\
                                       <param name=\"Mask Center\">\n\
                                         <keyframeAnimation>\n"
        ));

        for kf in kfs {
            let t_ms = frame_to_ms(kf.frame_index, fps_f);
            let cx = kf.bbox.x + kf.bbox.w * 0.5;
            let cy = kf.bbox.y + kf.bbox.h * 0.5;
            out.push_str(&format!(
                "                                           <keyframe time=\"{t_ms}/1000s\" value=\"{cx:.4} {cy:.4}\"/>\n"
            ));
        }

        out.push_str(
            "                                         </keyframeAnimation>\n\
                                       </param>\n\
                                       <param name=\"Mask Size\">\n\
                                         <keyframeAnimation>\n",
        );

        for kf in kfs {
            let t_ms = frame_to_ms(kf.frame_index, fps_f);
            out.push_str(&format!(
                "                                           <keyframe time=\"{t_ms}/1000s\" value=\"{:.4} {:.4}\"/>\n",
                kf.bbox.w, kf.bbox.h
            ));
        }

        out.push_str(
            "                                         </keyframeAnimation>\n\
                                       </param>\n\
                                     </filter-video>\n\
                                   </asset-clip>\n",
        );
    }

    out.push_str(
        "                     </asset-clip>\n\
                   </spine>\n\
                 </sequence>\n\
               </project>\n\
             </event>\n\
           </library>\n\
         </fcpxml>\n",
    );
    out
}

/// Exports non-destructive privacy redaction overlays as Premiere Pro / DaVinci Resolve
/// XMEML v5 (`<xmeml version="5">`) with keyframed `x`, `y`, `w`, `h` `<effect>` parameters
/// in frame units per active track. Enabled `cuts` remap every keyframe onto the post-cut
/// timeline first (see [`remap_redaction_tracks_for_cuts`]).
pub fn export_redaction_premiere_xml(
    tracks: &[RedactionTrack],
    media: &MediaRef,
    cfg: &ShieldConfig,
    cuts: &[CutSpan],
) -> String {
    let (width, height, fps_f, timebase) = media_dims_and_fps(media);
    let ntsc_flag = if is_ntsc_fps(fps_f) { "TRUE" } else { "FALSE" };
    let merged_cuts = normalize_enabled_cuts(cuts);
    let removed_ms: u64 = if media.duration_ms > 0 {
        merged_cuts
            .iter()
            .map(|&(start, end)| {
                end.min(media.duration_ms)
                    .saturating_sub(start.min(media.duration_ms))
            })
            .sum()
    } else {
        0
    };
    let effective_duration_ms = media.duration_ms.saturating_sub(removed_ms);
    let max_frame_opt =
        (media.duration_ms > 0).then(|| ms_to_frames_f(effective_duration_ms, fps_f));

    let remapped = remap_redaction_tracks_for_cuts(tracks, cuts, fps_f, media.duration_ms);
    let active_tracks: Vec<(&RedactionTrack, Vec<RedactionKeyframe>)> = remapped
        .iter()
        .filter(|t| t.enabled && !t.whitelisted && !t.keyframes.is_empty())
        .map(|t| (t, padded_track_keyframes(t, cfg, max_frame_opt)))
        .collect();

    let max_track_frames = active_tracks
        .iter()
        .filter_map(|(_, kfs)| kfs.last())
        .map(|kf| kf.frame_index.saturating_add(1))
        .max()
        .unwrap_or(0);
    let total_frames = ms_to_frames_f(effective_duration_ms, fps_f)
        .max(max_track_frames)
        .max(1);

    let (effect_name, effect_id, effect_category) = match cfg.blur_style {
        BlurStyle::Gaussian => ("Gaussian Blur", "Gaussian Blur", "Blur &amp; Sharpen"),
        BlurStyle::Pixelate => ("Mosaic", "Mosaic", "Stylize"),
        BlurStyle::SolidMask => ("Solid Privacy Mask", "SolidMask", "Privacy"),
    };

    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <xmeml version=\"5\">\n\
           <sequence>\n\
             <name>TinyCut Privacy Shield</name>\n\
             <duration>{total_frames}</duration>\n\
             <rate><timebase>{timebase}</timebase><ntsc>{ntsc_flag}</ntsc></rate>\n\
             <media>\n\
               <video>\n\
                 <format>\n\
                   <samplecharacteristics>\n\
                     <width>{width}</width>\n\
                     <height>{height}</height>\n\
                   </samplecharacteristics>\n\
                 </format>\n"
    );

    for (track, kfs) in &active_tracks {
        let in_frame = kfs[0].frame_index;
        // Exclusive out frame covers `kfs.last().frame_index` so the final PII frame is never leaked.
        let out_frame = kfs[kfs.len() - 1].frame_index.saturating_add(1);
        let kind_label = redaction_kind_label(track.kind);

        out.push_str(&format!(
            "                 <track>\n\
                               <clipitem id=\"shield-track-{}\">\n\
                                 <name>Shield Track {} ({kind_label})</name>\n\
                                 <duration>{total_frames}</duration>\n\
                                 <rate><timebase>{timebase}</timebase><ntsc>{ntsc_flag}</ntsc></rate>\n\
                                 <start>{in_frame}</start>\n\
                                 <end>{out_frame}</end>\n\
                                 <in>{in_frame}</in>\n\
                                 <out>{out_frame}</out>\n\
                                 <filter>\n\
                                   <effect>\n\
                                     <name>{effect_name}</name>\n\
                                     <effectid>{effect_id}</effectid>\n\
                                     <effectcategory>{effect_category}</effectcategory>\n\
                                     <effecttype>filter</effecttype>\n\
                                     <mediatype>video</mediatype>\n",
            track.track_id, track.track_id
        ));

        for (param_id, param_name, extractor) in [
            (
                "x",
                "Mask X",
                (|b: NormalizedBox| b.x) as fn(NormalizedBox) -> f32,
            ),
            ("y", "Mask Y", |b: NormalizedBox| b.y),
            ("w", "Mask Width", |b: NormalizedBox| b.w),
            ("h", "Mask Height", |b: NormalizedBox| b.h),
        ] {
            out.push_str(&format!(
                "                                     <parameter>\n\
                                                       <parameterid>{param_id}</parameterid>\n\
                                                       <name>{param_name}</name>\n"
            ));
            for kf in kfs {
                let val = extractor(kf.bbox);
                out.push_str(&format!(
                    "                                       <keyframe><when>{}</when><value>{val:.4}</value></keyframe>\n",
                    kf.frame_index
                ));
            }
            out.push_str("                                     </parameter>\n");
        }

        out.push_str(
            "                                   </effect>\n\
                                 </filter>\n\
                               </clipitem>\n\
                             </track>\n",
        );
    }

    out.push_str(
        "               </video>\n\
             </media>\n\
           </sequence>\n\
         </xmeml>\n",
    );
    out
}

/// Renders a single RGBA alpha-mask frame of size `width * height * 4`.
///
/// Pixels default to transparent black `[0, 0, 0, 0]`; every valid [`NormalizedBox`] is painted
/// as opaque white `[255, 255, 255, 255]`, clamped to frame bounds.
pub fn render_alpha_mask_frame_rgba(width: u32, height: u32, boxes: &[NormalizedBox]) -> Vec<u8> {
    if width == 0 || height == 0 {
        return Vec::new();
    }

    let len = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    let mut buf = vec![0_u8; len];

    for b in boxes {
        if !b.x.is_finite()
            || !b.y.is_finite()
            || !b.w.is_finite()
            || !b.h.is_finite()
            || b.w <= 0.0
            || b.h <= 0.0
        {
            continue;
        }

        let x1_norm = b.x.clamp(0.0, 1.0);
        let y1_norm = b.y.clamp(0.0, 1.0);
        let x2_norm = (b.x + b.w).clamp(0.0, 1.0);
        let y2_norm = (b.y + b.h).clamp(0.0, 1.0);

        let x1 = (x1_norm * width as f32).floor() as u32;
        let y1 = (y1_norm * height as f32).floor() as u32;
        let x2 = ((x2_norm * width as f32).ceil() as u32).min(width);
        let y2 = ((y2_norm * height as f32).ceil() as u32).min(height);

        if x2 <= x1 || y2 <= y1 {
            continue;
        }

        for py in y1..y2 {
            let row_start = (py as usize * width as usize + x1 as usize) * 4;
            let row_end = (py as usize * width as usize + x2 as usize) * 4;
            buf[row_start..row_end].fill(255);
        }
    }

    buf
}

// The one keep-plan rule lives in `tinycut_media_engine::apply_keep_range_frame_floor` — the
// very rule the smart-cut video/audio renders, the burn-in/alpha-mask writers and the censor
// report apply — so the NLE-format exporters and the FFmpeg exports can never disagree about
// what a plan removes: a sub-frame sliver drops from every format alike.

/// Exports Smart Auto-Cut keep ranges `(start_ms, end_ms)` as a CMX 3600 EDL with source IN/OUT
/// timecodes and contiguous record IN/OUT timecodes for DaVinci Resolve and Premiere Pro.
pub fn export_cut_edl(keep_ranges_ms: &[(u64, u64)], fps: f32) -> String {
    let fps_f = safe_fps(fps);
    let fps_int = fps_int_of(fps_f);
    // The same sub-frame sliver floor every render path applies. Without it a keep range under
    // one frame at the resolved rate would be inflated to a 1-frame event here (the OUT clamp
    // below) and survive in the EDL, while the jump-cut video drops it — two timelines for one
    // project. Flooring first makes the EDL describe exactly what the render plays.
    let valid_ranges = apply_keep_range_frame_floor(keep_ranges_ms, fps_f);

    let mut out = String::from("TITLE: TinyCut Auto-Cut\nFCM: NON-DROP FRAME\n\n");
    let mut record_cursor_frames = 0_u64;
    let mut event_idx = 0_usize;

    for &(start_ms, end_ms) in &valid_ranges {
        event_idx += 1;

        let src_in_frames = ms_to_frames_f(start_ms, fps_f);
        let src_out_frames = ms_to_frames_f(end_ms, fps_f).max(src_in_frames.saturating_add(1));
        let dur_frames = src_out_frames - src_in_frames;

        let rec_in_frames = record_cursor_frames;
        let rec_out_frames = record_cursor_frames.saturating_add(dur_frames);
        record_cursor_frames = rec_out_frames;

        out.push_str(&format!(
            "{:03}  AX       AA/V  C        {} {} {} {}\n* FROM CLIP NAME: Keep Segment {}\n\n",
            event_idx,
            format_smpte_frames(src_in_frames, fps_int),
            format_smpte_frames(src_out_frames, fps_int),
            format_smpte_frames(rec_in_frames, fps_int),
            format_smpte_frames(rec_out_frames, fps_int),
            event_idx
        ));
    }

    out
}

/// Exports Smart Auto-Cut keep ranges `(start_ms, end_ms)` as Final Cut Pro XML (`.fcpxml` v1.10)
/// with contiguous `<asset-clip>` entries inside `<spine>` using millisecond rational timebases.
pub fn export_cut_fcpxml(keep_ranges_ms: &[(u64, u64)], media: &MediaRef) -> String {
    let (width, height, fps_f, fps_int) = media_dims_and_fps(media);
    let frame_duration = fcpxml_frame_duration(fps_f, fps_int);
    // Drop sub-frame slivers at the same resolved rate the timecodes use, so the FCPXML sequence
    // and its total duration describe exactly the timeline the jump-cut video renders instead of
    // carrying a sub-frame clip the video never plays.
    let valid_ranges = apply_keep_range_frame_floor(keep_ranges_ms, fps_f);

    let total_keep_ms: u64 = valid_ranges.iter().map(|&(s, e)| e - s).sum();
    let max_range_end = valid_ranges.iter().map(|&(_, e)| e).max().unwrap_or(0);
    let asset_duration_ms = media.duration_ms.max(max_range_end);

    let clip_name = escape_xml(&media_display_name(media));
    let asset_src = escape_xml(&path_to_file_uri(&media.path));

    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE fcpxml>\n\
         <fcpxml version=\"1.10\">\n\
           <resources>\n\
             <format id=\"r1\" name=\"FFVideoFormat{height}p{fps_int}\" frameDuration=\"{frame_duration}\" width=\"{width}\" height=\"{height}\"/>\n\
             <asset id=\"r2\" name=\"{clip_name}\" start=\"0/1000s\" duration=\"{asset_duration_ms}/1000s\" hasVideo=\"1\" hasAudio=\"1\" format=\"r1\">\n\
               <media-rep kind=\"original-media\" src=\"{asset_src}\"/>\n\
             </asset>\n\
           </resources>\n\
           <library>\n\
             <event name=\"TinyCut Auto-Cut\">\n\
               <project name=\"TinyCut Smart Auto-Cut\">\n\
                 <sequence format=\"r1\" duration=\"{total_keep_ms}/1000s\">\n\
                   <spine>\n"
    );

    let mut offset_ms = 0_u64;
    for (idx, (start_ms, end_ms)) in valid_ranges.into_iter().enumerate() {
        let dur_ms = end_ms - start_ms;
        out.push_str(&format!(
            "                     <asset-clip ref=\"r2\" name=\"{clip_name} #{}\" offset=\"{offset_ms}/1000s\" start=\"{start_ms}/1000s\" duration=\"{dur_ms}/1000s\"/>\n",
            idx + 1
        ));
        offset_ms = offset_ms.saturating_add(dur_ms);
    }

    out.push_str(
        "                   </spine>\n\
                 </sequence>\n\
               </project>\n\
             </event>\n\
           </library>\n\
         </fcpxml>\n",
    );
    out
}

/// Exports a Markdown **Spoken PII censor report**: an audit of exactly which
/// audio will be beeped or muted in the exported media, so a creator can
/// verify the redaction before delivering the video.
///
/// The report mirrors the export pipeline byte-for-byte: the raw cue windows
/// are grown by `AUDIO_REDACT_ZERO_LEAK_PAD_MS` on both sides and overlapping
/// or touching windows are coalesced by `pad_audio_redaction_ranges` — the
/// very same normalization `tinycut_media_engine` applies before building the
/// FFmpeg filtergraph — so the windows listed here are the windows actually
/// applied, not an approximation.
///
/// Deliberately, the report contains **only timings and modes, never transcript
/// text**: the PII being censored must not be re-printed into a shareable file.
pub fn export_pii_censor_report(ranges: &[AudioRedactRange]) -> String {
    export_pii_censor_report_with_cuts(ranges, &[])
}

/// [`export_pii_censor_report`] made Smart Auto-Cut aware.
///
/// A jump-cut export trims the audio to `keep_ranges_ms` *after* the censor pass, so a cue that
/// sits inside a cut range never reaches the exported file and a cue straddling a cut boundary
/// keeps only the part that survives. `keep_ranges_ms` is the caller's keep plan (already
/// computed from the enabled cuts); it is normalized here (sorted, empty ranges dropped,
/// overlapping or touching ranges merged), and an empty or fully-invalid list means "no cuts
/// applied" — the report then matches [`export_pii_censor_report`] byte for byte.
///
/// The window list, the totals, and a cut-adjustment note all describe the windows the export
/// really contains: windows swallowed by cuts are dropped (and counted), windows clipped by a
/// cut boundary are split into their surviving pieces, and "Total censored audio" sums the
/// surviving pieces only.
///
/// With cuts applied, every printed timestamp is in the exported media's **post-cut timeline**
/// — the same compaction the jump-cut render applies (surviving keep ranges concatenated back
/// to back), so each surviving piece plays at exactly the time the report prints it and a
/// window straddling a cut boundary shows the two pieces adjacent in the export, not apart as
/// in the source clip.
pub fn export_pii_censor_report_with_cuts(
    ranges: &[AudioRedactRange],
    keep_ranges_ms: &[(u64, u64)],
) -> String {
    let windows = pad_audio_redaction_ranges(ranges, AUDIO_REDACT_ZERO_LEAK_PAD_MS);

    // Normalize the keep plan through the one published rule every other keep-range
    // export applies: drop empty ranges, sort, merge overlapping/touching ranges.
    let merged_keeps = normalize_keep_ranges_ms(keep_ranges_ms);

    let mut out = String::from(
        "# Spoken PII Censor Report\n\n\\
         Every audio window beeped or muted in the exported media, including the\
         ±150 ms Zero-Leak padding and overlap coalescing the exporter applies.\
         Timings only — no transcript text is included.\n\n",
    );

    if windows.is_empty() {
        out.push_str("No Spoken PII censor windows are armed.\n");
        return out;
    }

    // Clip each padded window to the surviving (kept) ranges, then place every surviving
    // piece on the exported media's post-cut timeline: the jump-cut render concatenates the
    // keep ranges back to back, so a source instant `t` inside keep range `[ks, ke)` plays at
    // `kept_before(ks) + (t - ks)` in the exported file. Printing source times here would put
    // the audit timestamps milliseconds (or seconds) away from the beeps they describe.
    let mut pieces: Vec<(u64, u64, AudioRedactMode)> = Vec::new();
    let mut dropped_windows = 0_usize;
    let mut clipped_windows = 0_usize;
    // Post-cut start of each keep range: the total length of all preceding keep ranges.
    let mut keep_offsets: Vec<u64> = Vec::with_capacity(merged_keeps.len());
    {
        let mut acc = 0_u64;
        for &(ks, ke) in &merged_keeps {
            keep_offsets.push(acc);
            acc += ke - ks;
        }
    }
    for w in &windows {
        if merged_keeps.is_empty() {
            pieces.push((w.start_ms, w.end_ms, w.mode));
            continue;
        }
        let mut kept_ms = 0_u64;
        for (ki, &(ks, ke)) in merged_keeps.iter().enumerate() {
            let lo = w.start_ms.max(ks);
            let hi = w.end_ms.min(ke);
            if hi > lo {
                kept_ms += hi - lo;
                pieces.push((
                    keep_offsets[ki] + (lo - ks),
                    keep_offsets[ki] + (hi - ks),
                    w.mode,
                ));
            }
        }
        if kept_ms == 0 {
            dropped_windows += 1;
        } else if kept_ms < w.end_ms - w.start_ms {
            clipped_windows += 1;
        }
    }

    let beep_count = pieces
        .iter()
        .filter(|(_, _, m)| *m == AudioRedactMode::Beep)
        .count();
    let mute_count = pieces.len() - beep_count;
    let total_ms: u64 = pieces.iter().map(|(s, e, _)| e - s).sum();

    out.push_str(&format!(
        "- Censor windows: {n} ({beep_count} beep, {mute_count} mute)\n\\
         - Total censored audio: {secs:.3} s\n\n",
        n = pieces.len(),
        secs = total_ms as f64 / 1000.0
    ));

    if !merged_keeps.is_empty() {
        out.push_str(
            "Timestamps below are on the exported media's post-cut timeline: cut audio is \
             removed and the surviving ranges play back to back, so each window plays at \
             exactly the time printed here.\n\n",
        );
    }

    if !merged_keeps.is_empty() && (dropped_windows > 0 || clipped_windows > 0) {
        out.push_str(&format!(
            "Smart Auto-Cut is applied to this export: {dropped} window(s) fell entirely \
             inside cut ranges and are not in the exported media, {clipped} window(s) were \
             clipped at a cut boundary, and {removed:.3} s of armed audio was removed with the \
             cuts.\n\n",
            dropped = dropped_windows,
            clipped = clipped_windows,
            removed = windows
                .iter()
                .map(|w| w.end_ms - w.start_ms)
                .sum::<u64>()
                .saturating_sub(total_ms) as f64
                / 1000.0
        ));
    }

    out.push_str("| # | Start | End | Duration | Mode |\n");
    out.push_str("|---|-------|-----|----------|------|\n");
    for (idx, (start, end, mode)) in pieces.iter().enumerate() {
        let mode = match mode {
            AudioRedactMode::Beep => "beep",
            AudioRedactMode::Mute => "mute",
        };
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            idx + 1,
            format_vtt_timestamp(*start),
            format_vtt_timestamp(*end),
            format_vtt_timestamp(end - start),
            mode
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tinycut_core_domain::{CutReason, TranscriptSegment};
    use uuid::Uuid;

    fn sample_transcript() -> Transcript {
        Transcript {
            locale: "vi-VN".into(),
            asr_model_version: "whisper-v3-turbo".into(),
            llm_model_version: Some("qwen3-1.7b".into()),
            segments: vec![TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 1_250,
                end_ms: 4_500,
                raw_asr: "hom nay minh tren tay con macbook".into(),
                llm_draft: None,
                text: "Hôm nay mình trên tay con MacBook & Air.".into(),
                speaker: Some("Host".into()),
                words: vec![],
            }],
        }
    }

    fn sample_media() -> MediaRef {
        MediaRef {
            id: Uuid::new_v4(),
            path: "/tmp/demo.mp4".into(),
            duration_ms: 10_000,
            width: 3840,
            height: 2160,
            fps: 60.0,
        }
    }

    #[test]
    fn exports_valid_srt() {
        let srt = export_srt(&sample_transcript());
        assert!(srt.contains(
            "1\n00:00:01,250 --> 00:00:04,500\nHôm nay mình trên tay con MacBook & Air."
        ));
    }

    #[test]
    fn u_feff_survives_every_export_trim_semantics() {
        // U+FEFF (zero-width no-break space / BOM) is *not* Unicode
        // White_Space, so `str::trim` — and every writer here — keeps it
        // inside cue text and speaker labels. The web importer mirrors this
        // with `rustTrim`; a JS-native `.trim()` would silently drop those
        // characters when a TinyCut export is re-imported (they are
        // ubiquitous in text copied from Word/Teams/PDF). Pins the export
        // side of that round-trip contract; the import side is pinned by
        // `apps/ui-web/tests/subtitleImport.test.ts`.
        let mut tr = sample_transcript();
        tr.segments[0].text = "\u{feff}Hello there".into();
        tr.segments[0].speaker = Some("\u{feff}Host".into());
        let srt = export_srt(&tr);
        assert!(
            srt.contains("\u{feff}Hello there"),
            "SRT dropped U+FEFF: {srt:?}"
        );
        let vtt = export_webvtt(&tr);
        assert!(
            vtt.contains("<v \u{feff}Host>"),
            "VTT voice span lost U+FEFF: {vtt:?}"
        );
        assert!(
            vtt.contains("\u{feff}Hello there"),
            "VTT dropped U+FEFF: {vtt:?}"
        );
        let ass = export_ass(&tr);
        assert!(
            ass.contains("Default,\u{feff}Host,"),
            "ASS Name lost U+FEFF: {ass:?}"
        );
        assert!(
            ass.contains("\u{feff}Hello"),
            "ASS text lost U+FEFF: {ass:?}"
        );
        let json = export_json(&tr);
        assert!(
            json.contains("\u{feff}Hello there"),
            "JSON text lost U+FEFF: {json:?}"
        );
        assert!(
            json.contains("\u{feff}Host"),
            "JSON speaker lost U+FEFF: {json:?}"
        );
    }

    #[test]
    fn srt_exports_chronologically_sorted_and_renumbered() {
        let mut tr = sample_transcript();
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1_000,
            raw_asr: "intro".into(),
            llm_draft: None,
            text: "Intro line".into(),
            speaker: None,
            words: vec![],
        });
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 5_000,
            end_ms: 5_000,
            raw_asr: "zero".into(),
            llm_draft: None,
            text: "Zero-length cue".into(),
            speaker: None,
            words: vec![],
        });
        let srt = export_srt(&tr);
        // Chronological order regardless of input order, numbered 1..3.
        assert!(srt.starts_with("1\n00:00:00,000 --> 00:00:01,000\nIntro line\n\n"));
        assert!(srt.contains("2\n00:00:01,250 --> 00:00:04,500\n"));
        // Zero-length cue gets a 1 ms duration so players keep it.
        assert!(srt.contains("3\n00:00:05,000 --> 00:00:05,001\nZero-length cue\n"));
    }

    #[test]
    fn exports_valid_webvtt() {
        let vtt = export_webvtt(&sample_transcript());
        // Safe BCP-47 locale becomes a `language:` header annotation.
        assert!(vtt.starts_with("WEBVTT\nlanguage:vi-VN\n\n"));
        // The sample segment's `Host` speaker becomes a `<v Host>` voice span.
        assert!(vtt.contains(
            "00:00:01.250 --> 00:00:04.500\n<v Host>Hôm nay mình trên tay con MacBook & Air.\n\n"
        ));
        // No SRT-style cue numbers in WebVTT output.
        assert!(!vtt.contains("\n1\n00:"));
    }

    #[test]
    fn webvtt_voice_spans_carry_safe_speakers_only() {
        fn seg(text: &str, speaker: Option<&str>) -> TranscriptSegment {
            TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: 1_000,
                raw_asr: text.into(),
                llm_draft: None,
                text: text.into(),
                speaker: speaker.map(str::to_string),
                words: vec![],
            }
        }

        let mut tr = Transcript {
            locale: String::new(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![],
        };
        // Surrounding whitespace is trimmed before embedding.
        tr.segments.push(seg("Spaced", Some("  Alice  ")));
        // Unsafe speakers are dropped, never embedded.
        tr.segments.push(seg("Markup", Some("A<B>")));
        tr.segments.push(seg("Newline", Some("Line\nbreak")));
        tr.segments.push(seg("Control", Some("bell\u{7}name")));
        // C1 controls (U+0080-U+009F) are `char::is_control()` too: NEL here
        // must drop the voice span exactly like the C0 bell above, and the web
        // client's shared `isSafeVoiceSpanName` rule mirrors this bound.
        tr.segments.push(seg("C1", Some("nel\u{85}name")));
        tr.segments.push(seg("Blank", Some("   ")));
        tr.segments.push(seg("Long", Some(&"x".repeat(65))));
        // 64 characters is still a safe voice name.
        tr.segments.push(seg("Edge", Some(&"y".repeat(64))));

        let vtt = export_webvtt(&tr);
        assert!(vtt.contains("<v Alice>Spaced"));
        assert!(vtt.contains("\nMarkup\n"));
        assert!(vtt.contains("\nNewline\n"));
        assert!(vtt.contains("\nControl\n"));
        assert!(vtt.contains("\nC1\n"));
        assert!(vtt.contains("\nBlank\n"));
        assert!(!vtt.contains("<v A<B>"));
        assert!(!vtt.contains("<v >"));
        assert!(!vtt.contains("<v bell"));
        assert!(!vtt.contains("<v nel"));
        assert!(vtt.contains(&format!("<v {}>Edge", "y".repeat(64))));
        // Exactly one `<v ` span per safe speaker (Alice, Edge), none for unsafe ones.
        assert_eq!(vtt.matches("<v ").count(), 2);
    }

    #[test]
    fn webvtt_voice_span_tags_only_the_first_line_of_a_cue() {
        let tr = Transcript {
            locale: String::new(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: 2_000,
                raw_asr: "a\rb\nc".into(),
                llm_draft: None,
                text: "first\r\nsecond\r\nthird".into(),
                speaker: Some("Host".into()),
                words: vec![],
            }],
        };
        let vtt = export_webvtt(&tr);
        assert!(vtt.contains("00:00:00.000 --> 00:00:02.000\n<v Host>first\nsecond\nthird\n\n"));
        // The speaker tag is never repeated on continuation lines.
        assert_eq!(vtt.matches("<v ").count(), 1);
    }

    #[test]
    fn webvtt_language_header_falls_back_for_unsafe_locales() {
        let mut tr = sample_transcript();
        // Empty locale -> plain WEBVTT header.
        tr.locale = String::new();
        assert!(export_webvtt(&tr).starts_with("WEBVTT\n\n"));
        // Arbitrary metadata must never corrupt the header line.
        tr.locale = "en\nINJECT: yes".into();
        assert!(export_webvtt(&tr).starts_with("WEBVTT\n\n"));
        tr.locale = "-US".into();
        assert!(export_webvtt(&tr).starts_with("WEBVTT\n\n"));
        tr.locale = "e".into();
        assert!(export_webvtt(&tr).starts_with("WEBVTT\n\n"));
        // Well-formed regional locales pass through.
        tr.locale = "pt-BR".into();
        assert!(export_webvtt(&tr).starts_with("WEBVTT\nlanguage:pt-BR\n\n"));
        // A whitespace-padded locale is trimmed before the check and emitted
        // trimmed, matching `renderExportLocal` in `apps/ui-web` so the desktop
        // file and the web previewer never disagree on the header line.
        tr.locale = " en-US ".into();
        assert!(export_webvtt(&tr).starts_with("WEBVTT\nlanguage:en-US\n\n"));
        tr.locale = "\tvi\r\n".into();
        assert!(export_webvtt(&tr).starts_with("WEBVTT\nlanguage:vi\n\n"));
        // Whitespace-only still falls back to the plain header.
        tr.locale = "   ".into();
        assert!(export_webvtt(&tr).starts_with("WEBVTT\n\n"));
    }

    #[test]
    fn webvtt_sorts_chronologically_and_guards_zero_length_cues() {
        let mut tr = sample_transcript();
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1_000,
            raw_asr: "intro".into(),
            llm_draft: None,
            text: "Intro line".into(),
            speaker: None,
            words: vec![],
        });
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 5_000,
            end_ms: 5_000,
            raw_asr: "zero".into(),
            llm_draft: None,
            text: "Zero-length cue".into(),
            speaker: None,
            words: vec![],
        });
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 6_000,
            end_ms: 7_000,
            raw_asr: "blank".into(),
            llm_draft: None,
            text: "   \r\n ".into(),
            speaker: None,
            words: vec![],
        });
        let vtt = export_webvtt(&tr);
        assert!(vtt.starts_with(
            "WEBVTT\nlanguage:vi-VN\n\n00:00:00.000 --> 00:00:01.000\nIntro line\n\n"
        ));
        assert!(vtt.contains("00:00:01.250 --> 00:00:04.500\n"));
        // Zero-length cue gets a 1 ms duration so players keep it.
        assert!(vtt.contains("00:00:05.000 --> 00:00:05.001\nZero-length cue\n"));
        // Empty cue is skipped entirely.
        assert_eq!(vtt.matches("-->").count(), 3);
    }

    fn cue_seg(
        text: &str,
        start_ms: u64,
        end_ms: u64,
        speaker: Option<&str>,
        words: Vec<WordTiming>,
    ) -> TranscriptSegment {
        TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms,
            end_ms,
            raw_asr: String::new(),
            llm_draft: None,
            text: text.into(),
            speaker: speaker.map(str::to_string),
            words,
        }
    }

    #[test]
    fn readability_pass_leaves_fitting_cues_byte_for_byte_unchanged() {
        // A hand-broken two-line cue (manual break, one over-long unbreakable
        // word) passes through untouched: the pass only ever splits taller
        // cues, it never reflows what already fits.
        let tr = Transcript {
            locale: "en-US".into(),
            asr_model_version: "t".into(),
            llm_model_version: None,
            segments: vec![
                cue_seg("First line here\nSecond line", 0, 1_000, None, vec![]),
                cue_seg(
                    "https://example.com/a/very/long/unbroken/url/path/segment",
                    1_000,
                    2_000,
                    None,
                    vec![],
                ),
            ],
        };
        let srt = export_srt(&tr);
        assert!(srt.contains("00:00:00,000 --> 00:00:01,000\nFirst line here\nSecond line\n\n"));
        assert!(srt.contains(
            "00:00:01,000 --> 00:00:02,000\nhttps://example.com/a/very/long/unbroken/url/path/segment\n\n"
        ));
    }

    #[test]
    fn long_single_line_cue_splits_into_consecutive_readably_sized_cues() {
        // One 150-ish character ASR line becomes several cues of at most two
        // lines of 42 characters, chronological and gap-free.
        let text = "the quick brown fox jumps over the lazy dog while the creator keeps talking for a very long time indeed";
        assert!(text.len() > 100);
        let tr = Transcript {
            locale: "en-US".into(),
            asr_model_version: "t".into(),
            llm_model_version: None,
            segments: vec![cue_seg(text, 1_000, 9_000, None, vec![])],
        };
        let srt = export_srt(&tr);
        let parts: Vec<&str> = srt.split("\n\n").filter(|b| !b.is_empty()).collect();
        assert!(parts.len() >= 2, "expected the cue to split, got {parts:?}");
        let mut prev_end_ms: Option<u64> = None;
        for (i, part) in parts.iter().enumerate() {
            let mut lines = part.lines();
            assert_eq!(lines.next().unwrap(), format!("{}", i + 1));
            let times = lines.next().unwrap();
            let (start_s, end_s) = times.split_once(" --> ").unwrap();
            let body: Vec<&str> = lines.collect();
            assert!(body.len() <= 2, "cue {} has {} lines", i + 1, body.len());
            for line in &body {
                assert!(
                    line.chars().count() <= RECOMMENDED_MAX_CUE_LINE_CHARS,
                    "line too long: {line}"
                );
            }
            // Contiguous, strictly forward coverage: each part starts where
            // the previous ended and never runs past the source cue's end.
            let start_ms = srt_test_ms(start_s);
            let end_ms = srt_test_ms(end_s);
            assert!(end_ms > start_ms);
            if let Some(prev) = prev_end_ms {
                assert_eq!(start_ms, prev);
            } else {
                assert_eq!(start_ms, 1_000);
            }
            assert!(end_ms <= 9_000);
            prev_end_ms = Some(end_ms);
        }
        assert_eq!(prev_end_ms, Some(9_000));
    }

    fn srt_test_ms(tc: &str) -> u64 {
        // "HH:MM:SS,mmm"
        let (hms, ms) = tc.split_once(',').unwrap();
        let mut it = hms.split(':');
        let h: u64 = it.next().unwrap().parse().unwrap();
        let m: u64 = it.next().unwrap().parse().unwrap();
        let s: u64 = it.next().unwrap().parse().unwrap();
        let milli: u64 = ms.parse().unwrap();
        h * 3_600_000 + m * 60_000 + s * 1_000 + milli
    }

    #[test]
    fn word_timings_give_each_split_part_its_exact_span() {
        // 12 words, each 400 ms apart: the split parts must span exactly the
        // words they print, not a proportional guess.
        let words_text = [
            "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "kappa",
            "lambda", "mu", "nu", "xi", "omicron", "pi", "rho", "sigma",
        ];
        let text = words_text.join(" ");
        let words: Vec<WordTiming> = words_text
            .iter()
            .enumerate()
            .map(|(i, w)| WordTiming {
                word: (*w).into(),
                start_ms: 2_000 + (i as u64) * 400,
                end_ms: 2_000 + (i as u64) * 400 + 350,
                confidence: 0.9,
            })
            .collect();
        let tr = Transcript {
            locale: "en-US".into(),
            asr_model_version: "t".into(),
            llm_model_version: None,
            segments: vec![cue_seg(&text, 2_000, 9_150, None, words)],
        };
        let cues = split_cues_for_readability(&tr, 42, 2);
        assert!(cues.len() >= 2);
        // Parts never overlap and always advance: each part starts at (or
        // after) where the previous word's printed span ended.
        for w in cues.windows(2) {
            assert!(w[1].start_ms >= w[0].end_ms);
            assert!(w[1].start_ms > w[0].start_ms);
        }
        assert_eq!(cues.first().unwrap().start_ms, 2_000);
        assert_eq!(cues.last().unwrap().end_ms, 9_150);
        // The words of every part print in order with no loss or duplication.
        let printed: Vec<&str> = cues
            .iter()
            .flat_map(|c| c.lines.iter())
            .flat_map(|l| l.split_whitespace())
            .collect();
        assert_eq!(printed, words_text.to_vec());
    }

    #[test]
    fn mismatched_word_timings_fall_back_to_proportional_timing() {
        // An LLM-rewritten line whose words no longer match the ASR timings
        // splits on proportional character weight instead of wrong spans.
        let text = "we restructured the whole sentence so nothing matches the original word list at all anymore here";
        let words: Vec<WordTiming> = ["completely", "different", "words"]
            .iter()
            .enumerate()
            .map(|(i, w)| WordTiming {
                word: (*w).into(),
                start_ms: 1_000 + (i as u64) * 100,
                end_ms: 1_000 + (i as u64) * 100 + 50,
                confidence: 0.9,
            })
            .collect();
        let tr = Transcript {
            locale: "en-US".into(),
            asr_model_version: "t".into(),
            llm_model_version: None,
            segments: vec![cue_seg(text, 1_000, 11_000, None, words)],
        };
        let cues = split_cues_for_readability(&tr, 42, 2);
        assert!(cues.len() >= 2);
        assert_eq!(cues.first().unwrap().start_ms, 1_000);
        assert_eq!(cues.last().unwrap().end_ms, 11_000);
        for w in cues.windows(2) {
            assert!(
                w[1].start_ms > w[0].start_ms,
                "parts must advance monotonically"
            );
            assert!(w[1].end_ms > w[1].start_ms);
        }
    }

    #[test]
    fn proportional_boundaries_stay_inside_the_cue_for_skewed_weights() {
        // One part carrying most of the character weight used to let the
        // strict-increase chain march the final boundary past the duration,
        // so the last split cue overran the source segment.
        let part = |chars: usize| vec!["x".repeat(chars)];
        let cases: Vec<(Vec<Vec<String>>, u64)> = vec![
            (vec![part(90), part(5), part(5)], 10),
            (vec![part(90), part(1), part(1), part(1), part(1)], 5),
            (vec![part(5), part(0), part(0)], 10),
        ];
        for (parts, duration) in cases {
            let bounds = proportional_boundaries(&parts, duration);
            assert_eq!(bounds.first(), Some(&0));
            assert_eq!(bounds.last(), Some(&duration));
            for w in bounds.windows(2) {
                assert!(w[1] > w[0], "bounds must strictly increase: {bounds:?}");
                assert!(w[1] <= duration, "bound past the cue: {bounds:?}");
            }
        }
    }

    #[test]
    fn part_spans_refuse_timings_that_cannot_tile_the_cue() {
        let words = || {
            vec![
                WordTiming { word: "a".into(), start_ms: 1_000, end_ms: 1_400, confidence: 0.9 },
                WordTiming { word: "b".into(), start_ms: 1_400, end_ms: 1_800, confidence: 0.9 },
                WordTiming { word: "c".into(), start_ms: 1_800, end_ms: 2_200, confidence: 0.9 },
            ]
        };
        let tokens = ["a", "b", "c"];
        // Timings inside the cue tile it cleanly, each part spanning its words.
        let spans = part_spans_from_words(&words(), &tokens, &[(0, 2), (2, 3)], 1_000, 2_200);
        assert_eq!(spans.as_deref(), Some(&[(1_000, 1_800), (1_800, 2_200)][..]));
        // A word ending past the segment leaves the later part no room inside
        // the cue: the tiling is refused instead of marching 1 ms slivers past
        // `seg_end`.
        let mut overshoot = words();
        overshoot[1].end_ms = 2_600;
        assert_eq!(
            part_spans_from_words(&overshoot, &tokens, &[(0, 2), (2, 3)], 1_000, 2_200),
            None
        );
    }

    #[test]
    fn overshooting_word_timings_never_push_split_cues_past_the_segment() {
        // A cue trimmed in the editor (or ASR word ends past the segment)
        // makes the word-timing tiling infeasible: the part after the
        // overshooting word has no room left inside the cue. The split must
        // fall back to proportional timing that stays inside the segment
        // instead of emitting 1 ms slivers marching past `seg.end_ms` and
        // overlapping the next cue.
        let words_text = [
            "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "kappa",
            "lambda", "mu", "nu", "xi", "omicron", "pi", "rho", "sigma",
        ];
        let text = words_text.join(" ");
        let mut words: Vec<WordTiming> = words_text
            .iter()
            .enumerate()
            .map(|(i, w)| WordTiming {
                word: (*w).into(),
                start_ms: 1_000 + (i as u64) * 200,
                end_ms: 1_000 + (i as u64) * 200 + 150,
                confidence: 0.9,
            })
            .collect();
        // Token 14 ("omicron") ends the first wrapped part; let its timing
        // overshoot the segment end by half a second.
        words[14].end_ms = 5_500;
        let tr = Transcript {
            locale: "en-US".into(),
            asr_model_version: "t".into(),
            llm_model_version: None,
            segments: vec![cue_seg(&text, 1_000, 5_000, None, words)],
        };
        let cues = split_cues_for_readability(&tr, 42, 2);
        assert!(cues.len() >= 2);
        for (i, cue) in cues.iter().enumerate() {
            assert!(
                cue.start_ms >= 1_000 && cue.end_ms <= 5_000,
                "cue {i} escaped the segment: ({}, {})",
                cue.start_ms,
                cue.end_ms
            );
            assert!(cue.end_ms > cue.start_ms);
        }
        assert_eq!(cues.first().unwrap().start_ms, 1_000);
        assert_eq!(cues.last().unwrap().end_ms, 5_000);
        for w in cues.windows(2) {
            assert!(w[1].start_ms >= w[0].end_ms);
        }
    }

    #[test]
    fn cue_too_short_to_give_every_part_a_millisecond_stays_whole() {
        // Four lines packed into a 2 ms cue: splitting would fabricate
        // overlapping captions, so the cue passes through untouched.
        let text = "one two three four five six seven eight nine ten eleven twelve thirteen";
        let tr = Transcript {
            locale: "en-US".into(),
            asr_model_version: "t".into(),
            llm_model_version: None,
            segments: vec![cue_seg(text, 5_000, 5_002, None, vec![])],
        };
        let cues = split_cues_for_readability(&tr, 42, 2);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].start_ms, 5_000);
        assert_eq!(cues[0].end_ms, 5_002);
        assert_eq!(cues[0].lines.join(" "), text);
    }

    #[test]
    fn split_parts_keep_speaker_attribution_in_vtt_and_ass() {
        let text = "this is a long spoken sentence that will definitely need to split into more than two caption lines when exported";
        let words: Vec<WordTiming> = vec![];
        let tr = Transcript {
            locale: "en-US".into(),
            asr_model_version: "t".into(),
            llm_model_version: None,
            segments: vec![cue_seg(text, 0, 12_000, Some("Host"), words)],
        };
        let vtt = export_webvtt(&tr);
        let spans = vtt.matches("<v Host>").count();
        assert!(
            spans >= 2,
            "every split part carries the voice span, got {spans}"
        );
        let ass = export_ass(&tr);
        let dialogues = ass.matches(",Default,Host,0,0,0,,").count();
        assert!(
            dialogues >= 2,
            "every split part keeps the speaker name, got {dialogues}"
        );
    }

    #[test]
    fn exports_valid_csv_with_header_and_bom() {
        let csv = export_csv(&sample_transcript());
        // UTF-8 BOM first so spreadsheets detect UTF-8 text.
        assert!(csv.starts_with(
            "\u{feff}index,start_ms,end_ms,start_timecode,end_timecode,speaker,text\n"
        ));
        assert!(csv.contains(
            "1,1250,4500,00:00:01.250,00:00:04.500,Host,Hôm nay mình trên tay con MacBook & Air.\n"
        ));
    }

    #[test]
    fn csv_sorts_chronologically_escapes_fields_and_guards_zero_length() {
        let mut tr = sample_transcript();
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1_000,
            raw_asr: "intro".into(),
            llm_draft: None,
            text: "First, we \"split\" the line".into(),
            speaker: Some("  ".into()),
            words: vec![],
        });
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 5_000,
            end_ms: 5_000,
            raw_asr: "zero".into(),
            llm_draft: None,
            text: "Zero-length cue".into(),
            speaker: None,
            words: vec![],
        });
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 6_000,
            end_ms: 7_000,
            raw_asr: "blank".into(),
            llm_draft: None,
            text: "   \r\n ".into(),
            speaker: None,
            words: vec![],
        });
        let csv = export_csv(&tr);
        let lines: Vec<&str> = csv.lines().collect();
        // Header + 3 data rows; the blank cue is skipped.
        assert_eq!(lines.len(), 4);
        assert!(lines[1].starts_with("1,0,1000,00:00:00.000,00:00:01.000,,"));
        // RFC 4180: field with commas/quotes is wrapped and quotes doubled.
        assert!(lines[1].ends_with("\"First, we \"\"split\"\" the line\""));
        // Speaker trimmed to empty stays an unquoted empty field.
        assert!(lines[1].contains(",,"));
        // Zero-length end bumped by 1 ms.
        assert!(csv.contains("3,5000,5001,00:00:05.000,00:00:05.001,,Zero-length cue"));
    }

    #[test]
    fn csv_neutralizes_formula_injection_cells() {
        let mut tr = sample_transcript();
        tr.segments[0].text = "=HYPERLINK(\"http://evil\",\"click\")".into();
        tr.segments[0].speaker = Some("@admin".into());
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 5_000,
            end_ms: 6_000,
            raw_asr: "dash".into(),
            llm_draft: None,
            text: "  - and then we shipped".into(),
            speaker: None,
            words: vec![],
        });
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 7_000,
            end_ms: 8_000,
            raw_asr: "plus".into(),
            llm_draft: None,
            text: "safe text stays untouched".into(),
            speaker: Some("Host".into()),
            words: vec![],
        });
        let csv = export_csv(&tr);
        // `=...` cell: guarded with `'` inside the RFC 4180 quotes.
        assert!(csv.contains(",\"'=HYPERLINK(\"\"http://evil\"\",\"\"click\"\")\""));
        // `@...` speaker cell is guarded and stays unquoted.
        assert!(csv.contains(",'@admin,\""));
        // Leading spaces + `-` are still a formula shape (the text is line-trimmed
        // before escaping, so the guard sees the trimmed `-`).
        assert!(csv.contains(",,'- and then we shipped\n"));
        // Ordinary text is never touched.
        assert!(csv.contains("Host,safe text stays untouched"));
    }

    #[test]
    fn csv_quotes_embedded_newlines_per_rfc4180() {
        let mut tr = sample_transcript();
        tr.segments[0].text = "line one\nline two".into();
        let csv = export_csv(&tr);
        assert!(csv.ends_with("Host,\"line one\nline two\"\n"));
    }

    #[test]
    fn exports_valid_json_with_version_locale_and_cues() {
        let json = export_json(&sample_transcript());
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(value["version"], serde_json::json!(1));
        assert_eq!(value["locale"], serde_json::json!("vi-VN"));
        let cues = value["cues"].as_array().expect("cues array");
        assert_eq!(cues.len(), 1);
        assert_eq!(
            cues[0],
            serde_json::json!({
                "index": 1,
                "start_ms": 1250,
                "end_ms": 4500,
                "start_timecode": "00:00:01.250",
                "end_timecode": "00:00:04.500",
                "speaker": "Host",
                "text": "Hôm nay mình trên tay con MacBook & Air.",
                "words": [],
            })
        );
        // Pretty-printed with a trailing newline for scripts & diffs.
        assert!(json.ends_with("}\n"));
    }

    #[test]
    fn json_export_carries_word_level_timestamps() {
        let mut tr = sample_transcript();
        tr.segments[0].words = vec![
            WordTiming {
                word: "Hôm".into(),
                start_ms: 1_250,
                end_ms: 1_500,
                confidence: 0.98,
            },
            WordTiming {
                word: "nay".into(),
                start_ms: 1_500,
                end_ms: 1_750,
                confidence: 0.95,
            },
        ];
        let json = export_json(&tr);
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        let words = value["cues"][0]["words"].as_array().expect("words array");
        assert_eq!(words.len(), 2);
        assert_eq!(words[0]["word"], serde_json::json!("Hôm"));
        assert_eq!(words[0]["start_ms"], serde_json::json!(1250));
        assert_eq!(words[0]["end_ms"], serde_json::json!(1500));
        // `confidence` is an f32: compare numerically with a tolerance since
        // the printed decimal may re-parse one ulp away from the f32 cast.
        let confidence = words[0]["confidence"].as_f64().expect("confidence");
        assert!((confidence - f64::from(0.98_f32)).abs() < 1e-6);
        assert_eq!(words[1]["word"], serde_json::json!("nay"));
        // A cue whose backend produced no word timings still gets an empty
        // array so consumers can rely on the key always being present.
        tr.segments[0].words = vec![];
        let json = export_json(&tr);
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(value["cues"][0]["words"], serde_json::json!([]));
    }

    #[test]
    fn json_sorts_chronologically_skips_empty_and_guards_zero_length() {
        let mut tr = sample_transcript();
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 0,
            end_ms: 0,
            raw_asr: "zero".into(),
            llm_draft: None,
            text: "Zero-length cue".into(),
            speaker: Some("  ".into()),
            words: vec![],
        });
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 6_000,
            end_ms: 7_000,
            raw_asr: "blank".into(),
            llm_draft: None,
            text: "   \r\n ".into(),
            speaker: None,
            words: vec![],
        });
        let json = export_json(&tr);
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        let cues = value["cues"].as_array().expect("cues array");
        // Blank cue skipped; zero-length end bumped by 1 ms and speaker trimmed.
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0]["index"], serde_json::json!(1));
        assert_eq!(cues[0]["start_ms"], serde_json::json!(0));
        assert_eq!(cues[0]["end_ms"], serde_json::json!(1));
        assert_eq!(cues[0]["speaker"], serde_json::json!(""));
        assert_eq!(cues[0]["text"], serde_json::json!("Zero-length cue"));
        assert_eq!(cues[1]["index"], serde_json::json!(2));
        assert_eq!(cues[1]["start_ms"], serde_json::json!(1250));
    }

    #[test]
    fn json_escapes_special_characters_in_text() {
        let mut tr = sample_transcript();
        tr.segments[0].text = "quotes \" and \\ and \nnewlines\nthird line".into();
        let json = export_json(&tr);
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(
            value["cues"][0]["text"],
            serde_json::json!("quotes \" and \\ and\nnewlines\nthird line")
        );
    }

    #[test]
    fn srt_skips_empty_text_cues() {
        let mut tr = sample_transcript();
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 5_000,
            end_ms: 6_000,
            raw_asr: "blank".into(),
            llm_draft: None,
            text: "  \n \r\n ".into(),
            speaker: None,
            words: vec![],
        });
        let srt = export_srt(&tr);
        assert_eq!(srt.matches("-->").count(), 1);
    }

    #[test]
    fn plain_text_exports_timecoded_chronological_lines() {
        let mut tr = sample_transcript();
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1_000,
            raw_asr: "intro".into(),
            llm_draft: None,
            text: "Intro\r\nline here".into(),
            speaker: None,
            words: vec![],
        });
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 6_000,
            end_ms: 6_500,
            raw_asr: "blank".into(),
            llm_draft: None,
            text: "   \r\n ".into(),
            speaker: None,
            words: vec![],
        });
        let txt = export_plain_text(&tr);
        // Chronological order, empty cues skipped, embedded newlines collapsed,
        // and the sample cue's `Host` speaker kept as a `Speaker: ` label.
        assert_eq!(
            txt,
            "[00:00:00] Intro line here\n[00:00:01] Host: Hôm nay mình trên tay con MacBook & Air.\n"
        );
    }

    #[test]
    fn plain_text_keeps_speaker_labels_when_present() {
        let mut tr = Transcript {
            locale: "en-US".into(),
            asr_model_version: "whisper-v3-turbo".into(),
            llm_model_version: None,
            segments: vec![],
        };
        // Multi-word speaker with ragged whitespace: collapsed onto one label.
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1_000,
            raw_asr: "a".into(),
            llm_draft: None,
            text: "Hello everyone".into(),
            speaker: Some("  Guest   Host ".into()),
            words: vec![],
        });
        // Whitespace-only speaker exports without a label, not as `: text`.
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 2_000,
            end_ms: 2_500,
            raw_asr: "b".into(),
            llm_draft: None,
            text: "Blank label".into(),
            speaker: Some("   \t ".into()),
            words: vec![],
        });
        // No speaker at all keeps the plain `[HH:MM:SS] text` shape.
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 3_000,
            end_ms: 3_500,
            raw_asr: "c".into(),
            llm_draft: None,
            text: "No label".into(),
            speaker: None,
            words: vec![],
        });
        let txt = export_plain_text(&tr);
        assert_eq!(
            txt,
            "[00:00:00] Guest Host: Hello everyone\n\
             [00:00:02] Blank label\n\
             [00:00:03] No label\n"
        );
    }

    #[test]
    fn markdown_exports_headed_bullets_with_speakers_chronologically() {
        let mut tr = sample_transcript();
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1_000,
            raw_asr: "intro".into(),
            llm_draft: None,
            text: "Intro\r\nline here".into(),
            speaker: Some("  Guest   Host ".into()),
            words: vec![],
        });
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 2_000,
            end_ms: 2_500,
            raw_asr: "voice".into(),
            llm_draft: None,
            text: "Unlabeled voice".into(),
            speaker: Some("   ".into()),
            words: vec![],
        });
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 6_000,
            end_ms: 6_500,
            raw_asr: "blank".into(),
            llm_draft: None,
            text: "   \r\n ".into(),
            speaker: None,
            words: vec![],
        });
        let md = export_markdown_transcript(&tr);
        // Chronological order, empty cues skipped, embedded newlines collapsed,
        // speaker label bolded and whitespace-collapsed, plain bullets without one.
        assert_eq!(
            md,
            concat!(
                "# Transcript\n\n",
                "- `[00:00:00]` **Guest Host:** Intro line here\n",
                "- `[00:00:01]` **Host:** Hôm nay mình trên tay con MacBook & Air.\n",
                "- `[00:00:02]` Unlabeled voice\n"
            )
        );
    }

    #[test]
    fn markdown_exports_heading_only_for_empty_transcript() {
        let tr = Transcript {
            locale: "en-US".into(),
            asr_model_version: "whisper-v3-turbo".into(),
            llm_model_version: None,
            segments: vec![],
        };
        assert_eq!(export_markdown_transcript(&tr), "# Transcript\n");
    }

    #[test]
    fn exports_valid_ass() {
        let ass = export_ass(&sample_transcript());
        assert!(ass.contains("[Events]"));
        assert!(ass.contains("Dialogue: 0,0:00:01.25,0:00:04.50,Default,Host,0,0,0,,Hôm nay mình trên tay con MacBook & Air."));
    }

    #[test]
    fn exports_valid_ass_with_custom_style() {
        let ass = export_ass_with_style(
            &sample_transcript(),
            &SubtitleStyle {
                font_name: "Be Vietnam Pro".into(),
                font_size: 72,
                primary_color: "#ffcc00".into(),
                outline_color: "#000".into(),
                bold: true,
                outline: 4,
                shadow: 0,
                margin_v: 96,
            },
        );
        assert!(ass.contains(
            "Style: Default,Be Vietnam Pro,72,&H0000CCFF,&H000000FF,&H00000000,&H64000000,-1,0,0,0,100,100,0,0,1,4,0,2,40,40,96,1"
        ));
        // Dialogue events stay identical to the default style.
        assert!(ass.contains("Dialogue: 0,0:00:01.25,0:00:04.50,Default,Host,0,0,0,,"));
    }

    #[test]
    fn ass_style_sanitizes_bad_values_instead_of_failing() {
        let ass = export_ass_with_style(
            &sample_transcript(),
            &SubtitleStyle {
                font_name: "   ".into(),
                font_size: 9999,
                primary_color: "not-a-color".into(),
                outline_color: "#GGGGGG".into(),
                bold: false,
                outline: 999,
                shadow: 999,
                margin_v: 99999,
            },
        );
        // Font falls back to Inter, size clamps, colors fall back, metrics clamp.
        assert!(ass.contains("Style: Default,Inter,288,&H00FFFFFF,&H000000FF,&H00000000"));
        assert!(ass.contains(",0,0,0,100,100,0,0,1,16,16,2,40,40,1080,1"));
    }

    #[test]
    fn ass_sorts_chronologically_and_guards_zero_length_cues() {
        let mut tr = sample_transcript();
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1_000,
            raw_asr: "intro".into(),
            llm_draft: None,
            text: "Intro line".into(),
            speaker: None,
            words: vec![],
        });
        tr.segments.push(TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 5_000,
            // Less than one centisecond of duration: truncation alone would
            // produce an invisible zero-length event.
            end_ms: 5_005,
            raw_asr: "zero".into(),
            llm_draft: None,
            text: "Zero-length cue".into(),
            speaker: None,
            words: vec![],
        });
        let ass = export_ass(&tr);
        let events: Vec<&str> = ass.lines().filter(|l| l.starts_with("Dialogue:")).collect();
        assert_eq!(events.len(), 3);
        // Chronological order regardless of input order.
        assert!(
            events[0].starts_with("Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,Intro line")
        );
        assert!(events[1].starts_with("Dialogue: 0,0:00:01.25,0:00:04.50,Default,Host,0,0,0,,"));
        // End bumped to start + 1 centisecond so the cue is never zero-length.
        assert!(
            events[2]
                .starts_with("Dialogue: 0,0:00:05.00,0:00:05.01,Default,,0,0,0,,Zero-length cue")
        );
    }

    #[test]
    fn default_ass_style_matches_legacy_output() {
        let legacy = export_ass(&sample_transcript());
        let explicit = export_ass_with_style(&sample_transcript(), &SubtitleStyle::default());
        assert_eq!(legacy, explicit);
    }

    #[test]
    fn exports_valid_fcpxml_with_escaping() {
        let xml = export_fcpxml(&sample_transcript(), &sample_media());
        assert!(xml.contains("<fcpxml version=\"1.10\">"));
        assert!(xml.contains("offset=\"1250/1000s\" duration=\"3250/1000s\""));
        assert!(xml.contains("MacBook &amp; Air."));
    }

    #[test]
    fn exports_valid_premiere_xml_and_edl() {
        let xml = export_premiere_xml(&sample_transcript(), &sample_media());
        assert!(xml.contains("<xmeml version=\"5\">"));
        assert!(xml.contains("<timebase>60</timebase>"));
        assert!(xml.contains("<in>75</in>"));

        let edl = export_edl(&sample_transcript(), 30.0);
        assert!(edl.contains("TITLE: TinyCut Subtitles"));
        assert!(edl.contains("001  AX       V     C        00:00:01:08 00:00:04:15"));
    }

    /// Code points the XML 1.0 `Char` production (#x9 | #xA | #xD |
    /// [#x20-#xD7FF] | [#xE000-#xFFFD] | [#x10000-#x10FFFF], noncharacters
    /// excluded) cannot carry. Any one of them makes a whole document
    /// ill-formed for xmllint, Final Cut Pro, and Premiere.
    fn xml_illformed_codepoints(text: &str) -> Vec<char> {
        text.chars()
            .filter(|c| {
                if matches!(c, '\t' | '\n' | '\r') {
                    return false;
                }
                let u = *c as u32;
                let in_range = (0x20..=0xD7FF).contains(&u)
                    || (0xE000..=0xFFFD).contains(&u)
                    || (0x10000..=0x10FFFF).contains(&u);
                let noncharacter = (u & 0xFFFE) == 0xFFFE || (0xFDD0..=0xFDEF).contains(&u);
                !in_range || noncharacter
            })
            .collect()
    }

    #[test]
    fn escape_xml_drops_codepoints_xml_cannot_carry_and_keeps_legal_ones() {
        // Entity escaping is unchanged…
        assert_eq!(
            escape_xml("a & b <c> \"d\" 'e'"),
            "a &amp; b &lt;c&gt; &quot;d&quot; &apos;e&apos;"
        );
        // …the three control characters XML 1.0 allows survive…
        assert_eq!(escape_xml("tab\there\nnew\rline"), "tab\there\nnew\rline");
        // …legal Unicode survives, including the last legal BMP code point…
        assert_eq!(escape_xml("héllo \u{1F3AC} \u{fffd}"), "héllo \u{1F3AC} \u{fffd}");
        // …and everything else XML 1.0 cannot carry is dropped: the C0
        // controls (NUL, BEL, VT, FF, ESC) an ANSI paste, a corrupted file,
        // or a hand-edited project can smuggle in, plus the noncharacters
        // libxml2 and stricter NLE parsers reject.
        assert_eq!(
            escape_xml("\u{0}\u{1}\u{7}\u{8}\u{b}\u{c}\u{e}\u{1b}\u{fdd0}\u{fffe}\u{1fffe}gone"),
            "gone"
        );
        // DEL and the C1 controls sit inside the `Char` production's
        // [#x20-#xD7FF] and libxml2 accepts them, so they survive: the
        // fix must not destroy data XML can legally carry.
        assert_eq!(escape_xml("\u{7f}\u{80}\u{9f}"), "\u{7f}\u{80}\u{9f}");
    }

    #[test]
    fn xml_exports_drop_codepoints_xml_1_0_cannot_carry() {
        // A legacy project saved before the speaker editor clamped its input,
        // a hand-edited project JSON, or a subtitle file with control
        // characters in its cue text (an ANSI escape pasted from a terminal,
        // say) can carry C0/C1 bytes into a transcript. The XML writers
        // escaped the five metacharacters but passed control characters
        // through untouched, so one invisible ESC byte made the whole
        // FCPXML/Premiere document ill-formed: the export "succeeded" while
        // the NLE rejected the entire file.
        let hostile = Transcript {
            locale: "en-US".into(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: 2_000,
                raw_asr: String::new(),
                llm_draft: None,
                text: "a & b\u{0}line\u{1b}[31mred\u{7}\ttail".into(),
                speaker: Some("A\u{1b}B".into()),
                words: vec![],
            }],
        };

        let fcp = export_fcpxml(&hostile, &sample_media());
        assert!(
            xml_illformed_codepoints(&fcp).is_empty(),
            "FCPXML carries XML-illformed codepoints: {:?}",
            xml_illformed_codepoints(&fcp)
        );
        assert!(
            fcp.contains("name=\"Sub 1 — AB\""),
            "the speaker label keeps its visible characters"
        );
        assert!(fcp.contains("a &amp; b"), "entity escaping is unchanged");
        assert!(fcp.contains("\ttail"), "legal control characters survive");

        let prem = export_premiere_xml(&hostile, &sample_media());
        assert!(
            xml_illformed_codepoints(&prem).is_empty(),
            "Premiere XMEML carries XML-illformed codepoints: {:?}",
            xml_illformed_codepoints(&prem)
        );
        assert!(
            prem.contains("AB: a &amp; b"),
            "the marker comment keeps label and escaped text"
        );
    }

    fn seg(start_ms: u64, end_ms: u64, text: &str) -> TranscriptSegment {
        TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms,
            end_ms,
            raw_asr: text.into(),
            llm_draft: None,
            text: text.into(),
            speaker: None,
            words: vec![],
        }
    }

    /// The mess a raw ASR pass or a hand-edited timeline can leave behind: cues
    /// out of order, a blank cue, and a zero-length cue.
    fn messy_transcript() -> Transcript {
        Transcript {
            locale: "en-US".into(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![
                seg(5_000, 5_000, "Zero-length cue"),
                seg(9_000, 9_500, "   \n \t "),
                seg(0, 1_000, "Intro line"),
                seg(1_250, 4_500, "Main line"),
            ],
        }
    }

    /// Reads every `<tag>value</tag>` frame number out of an XMEML export, in
    /// document order.
    fn xmeml_frame_values(xml: &str, tag: &str) -> Vec<u64> {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        xml.lines()
            .map(str::trim)
            .filter_map(|line| {
                let value = line.strip_prefix(&open)?.strip_suffix(&close)?;
                value.parse().ok()
            })
            .collect()
    }

    fn fcpxml_titles(xml: &str) -> Vec<String> {
        xml.lines()
            .map(str::trim)
            .filter(|line| line.starts_with("<title "))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn fcpxml_titles_are_chronological_skip_blanks_and_never_sub_frame() {
        let xml = export_fcpxml(&messy_transcript(), &sample_media());
        let titles = fcpxml_titles(&xml);
        // The blank cue is dropped and the survivors are numbered 1..3 in
        // chronological order, not the transcript's raw order.
        assert_eq!(titles.len(), 3);
        assert!(titles[0].contains("name=\"Sub 1\" offset=\"0/1000s\" duration=\"1000/1000s\""));
        assert!(titles[1].contains("name=\"Sub 2\" offset=\"1250/1000s\" duration=\"3250/1000s\""));
        // Zero-length cue held for one whole 60 fps frame (17 ms) instead of 1 ms,
        // so Final Cut actually renders the title.
        assert!(titles[2].contains("name=\"Sub 3\" offset=\"5000/1000s\" duration=\"17/1000s\""));
        assert!(!xml.contains("Sub 4"));
    }

    #[test]
    fn fcpxml_sequence_duration_covers_a_bumped_title_end() {
        let tr = Transcript {
            locale: "en-US".into(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![seg(9_990, 9_990, "Tail cue")],
        };
        let xml = export_fcpxml(&tr, &sample_media());
        // 9990 ms + one 60 fps frame lands past the 10 s media, so the subtitle
        // track grows to hold it rather than clipping the tail off.
        assert!(xml.contains("<sequence format=\"r1\" duration=\"10007/1000s\">"));
    }

    #[test]
    fn premiere_markers_are_chronological_and_out_always_passes_in() {
        let xml = export_premiere_xml(&messy_transcript(), &sample_media());
        let ins = xmeml_frame_values(&xml, "in");
        let outs = xmeml_frame_values(&xml, "out");
        assert_eq!(ins.len(), 3);
        assert_eq!(outs.len(), 3);
        // Chronological even though the transcript was not.
        let mut sorted = ins.clone();
        sorted.sort_unstable();
        assert_eq!(ins, sorted);
        // Premiere rejects a marker whose out does not pass its in: the
        // zero-length 5 s cue becomes 300 -> 301 at 60 fps, not 300 -> 300.
        assert_eq!(ins[2], 300);
        assert_eq!(outs[2], 301);
        assert!(outs.iter().zip(ins.iter()).all(|(o, i)| o > i));
        // Sequence duration still covers the whole media.
        assert!(xml.contains("<duration>600</duration>"));
    }

    #[test]
    fn edl_events_are_chronological_numbered_and_never_zero_length() {
        let edl = export_edl(&messy_transcript(), 30.0);
        let events: Vec<&str> = edl
            .lines()
            .filter(|l| l.starts_with(|c: char| c.is_ascii_digit()))
            .collect();
        assert_eq!(events.len(), 3);
        assert!(events[0].starts_with("001  AX       V     C        00:00:00:00 00:00:01:00"));
        assert!(events[1].starts_with("002  AX       V     C        00:00:01:08 00:00:04:15"));
        // Zero-length event held one frame (1/30 s) instead of repeating its IN.
        assert!(events[2].starts_with("003  AX       V     C        00:00:05:00 00:00:05:01"));
        assert!(edl.contains("* FROM CLIP NAME: Zero-length cue"));
        // The blank cue is gone entirely rather than exported as an empty clip.
        assert!(!edl.contains("004"));
    }

    /// A speaker label alone must never turn an empty cue into an exported
    /// event: the skip test is the segment's own text, matching
    /// `ordered_frame_cues` (FCPXML/Premiere) and ui-web's `orderedNleCues`,
    /// from which all three NLE formats are previewed. Otherwise a
    /// whitespace-only line with a speaker label emits a phantom zero-content
    /// EDL event the preview never showed, and renumbers every later event.
    #[test]
    fn edl_never_emits_a_speaker_only_phantom_event() {
        let mut speaker_only = seg(0, 1_000, "   ");
        speaker_only.speaker = Some("Alice".into());
        let real = seg(1_000, 2_000, "Hello there.");
        let tr = Transcript {
            locale: "en-US".into(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![speaker_only, real],
        };

        let edl = export_edl(&tr, 30.0);
        // No phantom zero-content event for the empty line: the only event is
        // the real one, still numbered 001.
        assert!(!edl.contains("Alice"));
        assert_eq!(edl.matches("  AX       V     C").count(), 1);
        assert!(edl.contains(
            "001  AX       V     C        00:00:01:00 00:00:02:00 00:00:01:00 00:00:02:00"
        ));
        assert!(edl.contains("* FROM CLIP NAME: Hello there."));

        // The same empty line is skipped by the other NLE formats, so the
        // desktop file and the web preview agree on the event count.
        assert!(!export_fcpxml(&tr, &sample_media()).contains("Alice"));
        assert!(!export_premiere_xml(&tr, &sample_media()).contains("Alice"));
    }

    /// A transcript exercising the three speaker shapes every NLE export must
    /// handle: a real (multi-word) speaker, no speaker, and a speaker that is
    /// blank after trimming.
    fn speakers_transcript() -> Transcript {
        let mut with_speaker = seg(1_000, 2_000, "Hello there.");
        with_speaker.speaker = Some("  Maria   Santos ".into());
        let blank_speaker = seg(3_000, 4_000, "Blank speaker line.");
        Transcript {
            locale: "en-US".into(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![
                seg(5_000, 6_000, "No speaker line."),
                blank_speaker,
                with_speaker,
            ],
        }
    }

    #[test]
    fn nle_subtitle_exports_keep_speaker_attribution() {
        let tr = speakers_transcript();

        // EDL: attribution rides the clip name, whitespace-collapsed, and a
        // blank or absent speaker exports without a label.
        let edl = export_edl(&tr, 30.0);
        assert!(edl.contains("* FROM CLIP NAME: Maria Santos: Hello there."));
        assert!(edl.contains("* FROM CLIP NAME: No speaker line."));
        assert!(edl.contains("* FROM CLIP NAME: Blank speaker line."));
        assert!(!edl.contains(": : Blank speaker line"));

        // Premiere XML: the marker comment carries the same label shape.
        let prem = export_premiere_xml(&tr, &sample_media());
        assert!(prem.contains("<comment>Maria Santos: Hello there.</comment>"));
        assert!(prem.contains("<comment>No speaker line.</comment>"));
        assert!(prem.contains("<comment>Blank speaker line.</comment>"));

        // FCPXML: attribution rides the title name, never the caption body.
        let fcp = export_fcpxml(&tr, &sample_media());
        assert!(fcp.contains("name=\"Sub 1 — Maria Santos\""));
        assert!(fcp.contains("name=\"Sub 2\""));
        assert!(fcp.contains("name=\"Sub 3\""));
        assert!(fcp.contains(">Hello there.<"));
        assert!(!fcp.contains(">Maria Santos: Hello there.<"));
    }

    #[test]
    fn nle_exports_escape_a_hostile_speaker_label() {
        let mut hostile = seg(1_000, 2_000, "Quoted line.");
        hostile.speaker = Some("A & <B> \"C\"".into());
        let tr = Transcript {
            locale: "en-US".into(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![hostile],
        };
        // EDL is plain text: the label passes through verbatim.
        assert!(export_edl(&tr, 30.0).contains("* FROM CLIP NAME: A & <B> \"C\": Quoted line."));
        // Premiere XML: escaped inside the comment element.
        let prem = export_premiere_xml(&tr, &sample_media());
        assert!(prem.contains("<comment>A &amp; &lt;B&gt; &quot;C&quot;: Quoted line.</comment>"));
        // FCPXML: escaped inside the title name attribute.
        let fcp = export_fcpxml(&tr, &sample_media());
        assert!(fcp.contains("name=\"Sub 1 — A &amp; &lt;B&gt; &quot;C&quot;\""));
    }

    #[test]
    fn nle_exports_fall_back_to_30fps_for_a_bogus_frame_rate() {
        let tr = messy_transcript();
        assert!(export_edl(&tr, 0.0).contains("00:00:01:00"));
        assert!(export_edl(&tr, f32::NAN).contains("00:00:01:00"));

        let mut media = sample_media();
        media.fps = 0.0;
        let fcp = export_fcpxml(&tr, &media);
        // 30 fps nominal base, and one frame is ~33 ms.
        assert!(fcp.contains("FFVideoFormat2160p30"));
        assert!(fcp.contains("offset=\"5000/1000s\" duration=\"33/1000s\""));

        let prem = export_premiere_xml(&tr, &media);
        assert!(prem.contains("<timebase>30</timebase>"));
        let ins = xmeml_frame_values(&prem, "in");
        let outs = xmeml_frame_values(&prem, "out");
        assert_eq!(ins[2], 150);
        assert_eq!(outs[2], 151);
    }

    /// A sub-1 fps VFR capture is a legal rate the safe-rate rule preserves (it is
    /// finite and positive, so `resolve_export_fps` keeps it and `frame_duration_ms`
    /// resolves it through `safe_fps` without clamping). One frame at 0.5 fps is
    /// therefore 2000 ms, so a zero-length cue must be held for a full 2 s.
    ///
    /// ui-web's `orderedNleCues` used to clamp the rate with `Math.max(1, fps)` while
    /// computing this minimum, reading 0.5 fps as a 1 fps grid and holding the cue for
    /// 1000 ms — so the web preview would import captions at half the length this
    /// Rust exporter writes. This pins the Rust side so the two cannot drift apart on
    /// sub-1 fps media; the TypeScript twin asserts the same 2000 ms in
    /// `apps/ui-web/tests/domainExt.test.ts`.
    #[test]
    fn nle_exports_hold_sub_one_fps_cues_for_their_true_frame() {
        let tr = Transcript {
            locale: "en-US".into(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![seg(5_000, 5_000, "Zero-length cue")],
        };
        let mut media = sample_media();
        media.fps = 0.5;
        let fcp = export_fcpxml(&tr, &media);
        // One true 0.5 fps frame is 2000 ms, not the 1000 ms a 1 fps clamp yields.
        assert!(fcp.contains(
            "name=\"Sub 1\" offset=\"5000/1000s\" duration=\"2000/1000s\""
        ));
    }

    fn cut(start_ms: u64, end_ms: u64) -> CutSpan {
        CutSpan {
            start_ms,
            end_ms,
            reason: CutReason::Manual,
            enabled: true,
        }
    }

    fn kf(frame_index: u64, confidence: f32) -> RedactionKeyframe {
        RedactionKeyframe {
            frame_index,
            bbox: NormalizedBox {
                x: 0.2,
                y: 0.3,
                w: 0.2,
                h: 0.1,
            },
            confidence,
        }
    }

    #[test]
    fn remap_redaction_tracks_shifts_projects_and_drops_across_cuts() {
        // 30 fps: frames 30/60/90 are 1000/2000/3000 ms; the cut removes 1500..2500 ms.
        let tracks = vec![
            RedactionTrack {
                track_id: 1,
                kind: RedactionKind::Face,
                enabled: true,
                whitelisted: false,
                keyframes: vec![kf(30, 0.9), kf(60, 0.8), kf(90, 0.7)],
            },
            // Entirely inside the removed span -> the track disappears from the cut timeline.
            RedactionTrack {
                track_id: 2,
                kind: RedactionKind::QrCode,
                enabled: true,
                whitelisted: false,
                keyframes: vec![kf(66, 0.9), kf(72, 0.9)], // 2200 ms and 2400 ms
            },
            // Spans the cut: the inside keyframe projects to the nearer surviving boundary.
            RedactionTrack {
                track_id: 3,
                kind: RedactionKind::LicensePlate,
                enabled: true,
                whitelisted: false,
                keyframes: vec![kf(33, 0.7), kf(45, 0.9)], // 1100 ms outside, 1500 ms inside
            },
        ];

        let remapped = remap_redaction_tracks_for_cuts(&tracks, &[cut(1500, 2500)], 30.0, 10_000);

        assert_eq!(remapped.len(), 2, "the fully-cut track must be dropped");

        let face = &remapped[0];
        let frames: Vec<u64> = face.keyframes.iter().map(|k| k.frame_index).collect();
        // 1000 ms survives unshifted (frame 30); 2000 ms sits inside [1500,2500) and projects
        // to the nearer boundary 2500 ms (500 ms away vs 501 ms to the left boundary) ->
        // post-cut 1500 ms (frame 45); 3000 ms shifts by the 1000 ms cut before it -> frame 60.
        assert_eq!(frames, vec![30, 45, 60]);

        let plate = &remapped[1];
        let plate_frames: Vec<u64> = plate.keyframes.iter().map(|k| k.frame_index).collect();
        // 1100 ms is before the cut (frame 33); 1500 ms projects to the nearer left boundary
        // 1499 ms -> frame 45.
        assert_eq!(plate_frames, vec![33, 45]);
    }

    #[test]
    fn head_cut_projects_keyframes_without_a_left_boundary() {
        // A cut reaching t=0 has no surviving left boundary: an inside keyframe projects right.
        let tracks = vec![RedactionTrack {
            track_id: 1,
            kind: RedactionKind::ScreenPii,
            enabled: true,
            whitelisted: false,
            keyframes: vec![kf(15, 0.9), kf(33, 0.8)], // 500 ms inside [0,1000), 1100 ms outside
        }];
        let remapped = remap_redaction_tracks_for_cuts(&tracks, &[cut(0, 1000)], 30.0, 10_000);
        assert_eq!(remapped.len(), 1);
        let frames: Vec<u64> = remapped[0]
            .keyframes
            .iter()
            .map(|k| k.frame_index)
            .collect();
        // 500 ms projects to 1000 ms post-cut -> frame 0 (the new timeline start);
        // 1100 ms shifts by the removed second -> 100 ms -> frame 3.
        assert_eq!(frames, vec![0, 3]);
    }

    #[test]
    fn remap_redaction_tracks_without_cuts_is_identity() {
        let tracks = vec![RedactionTrack {
            track_id: 1,
            kind: RedactionKind::LicensePlate,
            enabled: true,
            whitelisted: false,
            keyframes: vec![kf(30, 0.9), kf(60, 0.8)],
        }];
        let disabled = CutSpan {
            enabled: false,
            ..cut(1000, 2000)
        };
        for cuts in [vec![], vec![disabled], vec![cut(2000, 2000)]] {
            let remapped = remap_redaction_tracks_for_cuts(&tracks, &cuts, 30.0, 10_000);
            assert_eq!(remapped.len(), 1);
            assert_eq!(
                remapped[0]
                    .keyframes
                    .iter()
                    .map(|k| k.frame_index)
                    .collect::<Vec<_>>(),
                vec![30, 60]
            );
        }
    }

    #[test]
    fn remap_dedupes_keyframes_colliding_on_one_frame_keeps_higher_confidence() {
        let tracks = vec![RedactionTrack {
            track_id: 1,
            kind: RedactionKind::Face,
            enabled: true,
            whitelisted: false,
            // 1500 ms and 1533 ms both sit inside the cut [1500, 2500) and project to the
            // nearer left boundary 1499 ms -> the same frame 45; frame 33 keeps the track.
            keyframes: vec![kf(33, 0.8), kf(45, 0.6), kf(46, 0.95)],
        }];
        let remapped = remap_redaction_tracks_for_cuts(&tracks, &[cut(1500, 2500)], 30.0, 10_000);
        assert_eq!(remapped.len(), 1);
        assert_eq!(
            remapped[0]
                .keyframes
                .iter()
                .map(|k| k.frame_index)
                .collect::<Vec<_>>(),
            vec![33, 45],
            "colliding projections collapse to one keyframe"
        );
        assert_eq!(remapped[0].keyframes[1].confidence, 0.95);
    }

    #[test]
    fn redaction_xml_exports_are_cut_aware() {
        let media = MediaRef {
            id: Uuid::new_v4(),
            path: "/tmp/vlog.mp4".into(),
            duration_ms: 10_000,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        let cfg = ShieldConfig {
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
            // Frames 30..=90 = 1000..3000 ms; the cut removes 1500..2500 ms.
            keyframes: vec![kf(30, 0.9), kf(60, 0.8), kf(90, 0.7)],
        }];
        let cuts = [cut(1500, 2500)];

        // Without cuts the FCPXML carries the raw 1000/2000/3000 ms keyframe times.
        let plain = export_redaction_fcpxml(&tracks, &media, &cfg, &[]);
        assert!(plain.contains("<keyframe time=\"1000/1000s\""));
        assert!(plain.contains("<keyframe time=\"3000/1000s\""));

        // With the cut, the post-cut keyframe times shift (1000 stays, 2000 -> 1500,
        // 3000 -> 2000) and the sequence shrinks by the removed second (10 s -> 9 s).
        let cut_xml = export_redaction_fcpxml(&tracks, &media, &cfg, &cuts);
        assert!(cut_xml.contains("<keyframe time=\"1000/1000s\""));
        assert!(cut_xml.contains("<keyframe time=\"1500/1000s\""));
        assert!(cut_xml.contains("<keyframe time=\"2000/1000s\""));
        assert!(!cut_xml.contains("<keyframe time=\"3000/1000s\""));
        assert!(cut_xml.contains("duration=\"9000/1000s\""));

        // Premiere/Resolve XMEML shifts the <when> frame indices the same way.
        let plain_x = export_redaction_premiere_xml(&tracks, &media, &cfg, &[]);
        let cut_x = export_redaction_premiere_xml(&tracks, &media, &cfg, &cuts);
        assert!(plain_x.contains("<keyframe><when>30</when>"));
        assert!(plain_x.contains("<keyframe><when>90</when>"));
        // Post-cut frames: 30 stays, 60 -> 45, 90 -> 60.
        assert!(cut_x.contains("<keyframe><when>30</when>"));
        assert!(cut_x.contains("<keyframe><when>45</when>"));
        assert!(cut_x.contains("<keyframe><when>60</when>"));
        assert!(!cut_x.contains("<keyframe><when>90</when>"));
        assert!(cut_x.contains("<duration>270</duration>"));
    }

    fn sample_tracks() -> Vec<RedactionTrack> {
        vec![
            RedactionTrack {
                track_id: 1,
                kind: RedactionKind::LicensePlate,
                enabled: true,
                whitelisted: false,
                keyframes: vec![
                    RedactionKeyframe {
                        frame_index: 30,
                        bbox: NormalizedBox {
                            x: 0.20,
                            y: 0.30,
                            w: 0.20,
                            h: 0.10,
                        },
                        confidence: 0.95,
                    },
                    RedactionKeyframe {
                        frame_index: 60,
                        bbox: NormalizedBox {
                            x: 0.25,
                            y: 0.32,
                            w: 0.20,
                            h: 0.10,
                        },
                        confidence: 0.92,
                    },
                ],
            },
            // Whitelisted creator face -> excluded
            RedactionTrack {
                track_id: 2,
                kind: RedactionKind::Face,
                enabled: true,
                whitelisted: true,
                keyframes: vec![RedactionKeyframe {
                    frame_index: 10,
                    bbox: NormalizedBox {
                        x: 0.40,
                        y: 0.20,
                        w: 0.15,
                        h: 0.20,
                    },
                    confidence: 0.99,
                }],
            },
            // Disabled track -> excluded
            RedactionTrack {
                track_id: 3,
                kind: RedactionKind::QrCode,
                enabled: false,
                whitelisted: false,
                keyframes: vec![RedactionKeyframe {
                    frame_index: 15,
                    bbox: NormalizedBox {
                        x: 0.10,
                        y: 0.10,
                        w: 0.10,
                        h: 0.10,
                    },
                    confidence: 0.88,
                }],
            },
            // Empty keyframes -> excluded
            RedactionTrack {
                track_id: 4,
                kind: RedactionKind::ScreenPii,
                enabled: true,
                whitelisted: false,
                keyframes: vec![],
            },
        ]
    }

    #[test]
    fn exports_redaction_fcpxml_with_padding_and_filtering() {
        let media = MediaRef {
            id: Uuid::new_v4(),
            path: "/tmp/vlog & street.mp4".into(),
            duration_ms: 10_000,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        let cfg = ShieldConfig {
            blur_style: BlurStyle::Gaussian,
            spatial_padding_ratio: 0.10,
            temporal_padding_frames: 3,
            ..ShieldConfig::default()
        };

        let xml = export_redaction_fcpxml(&sample_tracks(), &media, &cfg, &[]);
        assert!(xml.contains("<fcpxml version=\"1.10\">"));
        assert!(xml.contains("vlog &amp; street.mp4"));
        assert!(xml.contains("Shield Track 1 (LicensePlate)"));
        assert!(!xml.contains("Shield Track 2"));
        assert!(!xml.contains("Shield Track 3"));
        assert!(!xml.contains("Shield Track 4"));
        assert!(xml.contains("<adjust-crop mode=\"trim\">"));
        assert!(xml.contains("<filter-video ref=\"r3\" name=\"Gaussian Blur\">"));

        // Temporal padding: inclusive frames 27..=63 -> exclusive [27, 64) @30fps = 900ms..2133ms (dur=1233ms)
        assert!(xml.contains("offset=\"900/1000s\" start=\"900/1000s\" duration=\"1233/1000s\""));
        assert!(xml.contains("<keyframe time=\"900/1000s\""));
        assert!(xml.contains("<keyframe time=\"2100/1000s\""));
        // FCPXML v1.10 DTD: <media-rep> nested under <asset> with percent-encoded URI, <param> under <trim-rect>
        assert!(xml.contains(
            "<media-rep kind=\"original-media\" src=\"file:///tmp/vlog%20%26%20street.mp4\"/>"
        ));
        assert!(xml.contains("</trim-rect>"));

        // Spatial padding (+10%): w=0.20 -> 0.22, h=0.10 -> 0.11, x=0.20 -> 0.19 (left=19.0000%)
        assert!(xml.contains("value=\"19.0000\""));
        assert!(xml.contains("value=\"0.2200 0.1100\""));

        // Verify SolidMask style maps to Shape Mask
        let mask_cfg = ShieldConfig {
            blur_style: BlurStyle::SolidMask,
            ..cfg
        };
        let mask_xml = export_redaction_fcpxml(&sample_tracks(), &media, &mask_cfg, &[]);
        assert!(mask_xml.contains("name=\"Shape Mask\""));
    }

    #[test]
    fn exports_redaction_premiere_xml_with_frame_keyframes() {
        let media = MediaRef {
            id: Uuid::new_v4(),
            path: "/tmp/demo.mp4".into(),
            duration_ms: 10_000,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        let cfg = ShieldConfig {
            blur_style: BlurStyle::Pixelate,
            spatial_padding_ratio: 0.10,
            temporal_padding_frames: 3,
            ..ShieldConfig::default()
        };

        let xml = export_redaction_premiere_xml(&sample_tracks(), &media, &cfg, &[]);
        assert!(xml.contains("<xmeml version=\"5\">"));
        assert!(xml.contains("<effect>"));
        assert!(xml.contains("<name>Mosaic</name>"));
        assert!(xml.contains("<clipitem id=\"shield-track-1\">"));
        assert!(!xml.contains("shield-track-2"));
        assert!(!xml.contains("shield-track-3"));
        assert!(!xml.contains("shield-track-4"));

        // Temporal padding: inclusive frames 27..=63 -> exclusive [27, 64) so frame 63 is never leaked
        assert!(xml.contains("<start>27</start>"));
        assert!(xml.contains("<end>64</end>"));
        assert!(xml.contains("<parameterid>x</parameterid>"));
        assert!(xml.contains("<parameterid>y</parameterid>"));
        assert!(xml.contains("<parameterid>w</parameterid>"));
        assert!(xml.contains("<parameterid>h</parameterid>"));
        // Spatial expansion (+10%): x=0.1900, w=0.2200, h=0.1100 at padded frame 27 and 63
        assert!(xml.contains("<keyframe><when>27</when><value>0.1900</value></keyframe>"));
        assert!(xml.contains("<keyframe><when>63</when><value>0.2200</value></keyframe>"));
        assert!(xml.contains("<keyframe><when>63</when><value>0.1100</value></keyframe>"));
    }

    #[test]
    fn renders_alpha_mask_frame_rgba_with_clamping() {
        assert!(render_alpha_mask_frame_rgba(0, 10, &[]).is_empty());

        let width = 10_u32;
        let height = 10_u32;
        let boxes = vec![
            // Covers x in [2, 5), y in [3, 6)
            NormalizedBox {
                x: 0.2,
                y: 0.3,
                w: 0.3,
                h: 0.3,
            },
            // Out-of-bounds box clamped to bottom-right corner x in [8, 10), y in [8, 10)
            NormalizedBox {
                x: 0.8,
                y: 0.8,
                w: 0.5,
                h: 0.5,
            },
        ];

        let buf = render_alpha_mask_frame_rgba(width, height, &boxes);
        assert_eq!(buf.len(), (width * height * 4) as usize);

        let pixel = |x: u32, y: u32| -> [u8; 4] {
            let idx = ((y * width + x) * 4) as usize;
            [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
        };

        // Outside all boxes -> transparent black
        assert_eq!(pixel(0, 0), [0, 0, 0, 0]);
        assert_eq!(pixel(1, 3), [0, 0, 0, 0]);
        assert_eq!(pixel(6, 5), [0, 0, 0, 0]);

        // Inside first box -> opaque white
        assert_eq!(pixel(2, 3), [255, 255, 255, 255]);
        assert_eq!(pixel(4, 5), [255, 255, 255, 255]);

        // Inside clamped second box -> opaque white
        assert_eq!(pixel(9, 9), [255, 255, 255, 255]);
    }

    #[test]
    fn exports_cut_edl_with_contiguous_record_timecodes() {
        let keep_ranges = vec![(0, 1_000), (2_500, 4_000), (4_000, 4_000), (6_000, 8_500)];
        let edl = export_cut_edl(&keep_ranges, 30.0);

        assert!(edl.contains("TITLE: TinyCut Auto-Cut"));
        assert!(edl.contains("FCM: NON-DROP FRAME"));
        // Segment 1: src 00:00:00:00 - 00:00:01:00 -> rec 00:00:00:00 - 00:00:01:00
        assert!(edl.contains(
            "001  AX       AA/V  C        00:00:00:00 00:00:01:00 00:00:00:00 00:00:01:00"
        ));
        // Segment 2: src 00:00:02:15 - 00:00:04:00 (1.5s) -> rec 00:00:01:00 - 00:00:02:15
        assert!(edl.contains(
            "002  AX       AA/V  C        00:00:02:15 00:00:04:00 00:00:01:00 00:00:02:15"
        ));
        // Degenerate (4000, 4000) skipped; Segment 3: src 00:00:06:00 - 00:00:08:15 (2.5s) -> rec 00:00:02:15 - 00:00:05:00
        assert!(edl.contains(
            "003  AX       AA/V  C        00:00:06:00 00:00:08:15 00:00:02:15 00:00:05:00"
        ));
        assert!(!edl.contains("004  AX"));
    }

    #[test]
    fn cut_exports_normalize_unsorted_and_overlapping_keep_ranges() {
        // An unsorted, overlapping plan must still export chronologically and
        // without duplicate record timecodes: (2000, 3500) and (3000, 5000)
        // overlap and merge into one (2000, 5000) event; the empty (9000, 9000)
        // and reversed (8000, 7000) ranges drop.
        let keep_ranges = vec![
            (6000, 8000),
            (2000, 3500),
            (9000, 9000),
            (3000, 5000),
            (8000, 7000),
        ];

        let edl = export_cut_edl(&keep_ranges, 30.0);
        // Merged plan: (0? no) -> [(2000, 5000), (6000, 8000)]
        // Segment 1: src 2000-5000ms (00:00:02:00 - 00:00:05:00), rec 00:00:00:00 - 00:00:03:00
        assert!(edl.contains(
            "001  AX       AA/V  C        00:00:02:00 00:00:05:00 00:00:00:00 00:00:03:00"
        ));
        // Segment 2: src 6000-8000ms, rec continues contiguously at 00:00:03:00
        assert!(edl.contains(
            "002  AX       AA/V  C        00:00:06:00 00:00:08:00 00:00:03:00 00:00:05:00"
        ));
        assert!(!edl.contains("003  AX"));

        let media = MediaRef {
            id: Uuid::new_v4(),
            path: "/tmp/talk.mp4".into(),
            duration_ms: 10_000,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        let xml = export_cut_fcpxml(&keep_ranges, &media);
        // Total kept duration = 3000 + 2000 = 5000ms across two clips.
        assert!(xml.contains("<sequence format=\"r1\" duration=\"5000/1000s\">"));
        assert!(xml.contains("offset=\"0/1000s\" start=\"2000/1000s\" duration=\"3000/1000s\""));
        assert!(xml.contains("offset=\"3000/1000s\" start=\"6000/1000s\" duration=\"2000/1000s\""));
        assert!(!xml.contains("#3"));
    }

    #[test]
    fn touching_keep_ranges_merge_into_one_exported_event() {
        // (0, 2000) and (2000, 4000) touch; the exported plan is one 4 s event,
        // so the EDL never splits one continuous keep across two events.
        let edl = export_cut_edl(&[(2000, 4000), (0, 2000)], 30.0);
        assert!(edl.contains(
            "001  AX       AA/V  C        00:00:00:00 00:00:04:00 00:00:00:00 00:00:04:00"
        ));
        assert!(!edl.contains("002  AX"));
    }

    #[test]
    fn fully_degenerate_keep_plan_exports_header_only() {
        let edl = export_cut_edl(&[(5000, 5000), (7000, 6000)], 30.0);
        assert_eq!(edl, "TITLE: TinyCut Auto-Cut\nFCM: NON-DROP FRAME\n\n");
    }

    #[test]
    fn cut_exports_drop_sub_frame_slivers_like_every_render_path() {
        // A keep range shorter than one frame at the resolved rate is a sliver the jump-cut
        // video, the burn-in/alpha-mask writers and the censor report all drop. The Cut EDL and
        // the cut FCPXML must drop it too: before they shared that floor, a 20 ms sliver was
        // inflated to a 1-frame EDL event (and kept at its exact ms in FCPXML) while the render
        // played without it — one project, two timelines.
        let media = MediaRef {
            id: Uuid::new_v4(),
            path: "/tmp/talk.mp4".into(),
            duration_ms: 5_000,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        // 20 ms sliver at 30 fps (one frame = ceil(1000/30) = 34 ms) wedged between two keeps.
        let with_sliver = vec![(0, 2_000), (2_020, 2_040), (2_060, 4_000)];
        let sliver_dropped = vec![(0, 2_000), (2_060, 4_000)];

        // Both NLE files must be byte-identical to the plan with the sliver already removed.
        assert_eq!(
            export_cut_edl(&with_sliver, 30.0),
            export_cut_edl(&sliver_dropped, 30.0)
        );
        assert_eq!(
            export_cut_fcpxml(&with_sliver, &media),
            export_cut_fcpxml(&sliver_dropped, &media)
        );

        // Pin the shape: two contiguous events, no third one from the sliver.
        let edl = export_cut_edl(&with_sliver, 30.0);
        assert!(edl.contains("001  AX"));
        assert!(edl.contains("002  AX"));
        assert!(!edl.contains("003  AX"));
        // FCPXML total = 2000 + (4000 - 2060) = 3940 ms; the 20 ms sliver is absent.
        let xml = export_cut_fcpxml(&with_sliver, &media);
        assert!(xml.contains("<sequence format=\"r1\" duration=\"3940/1000s\">"));
        assert!(xml.contains("offset=\"2000/1000s\" start=\"2060/1000s\" duration=\"1940/1000s\""));
        assert!(!xml.contains("#3"));
    }

    #[test]
    fn cut_edl_sliver_floor_is_one_whole_frame_at_the_resolved_rate() {
        // At 30 fps one frame is ceil(1000/30) = 34 ms: a 34 ms keep range is a real frame and
        // survives, a 33 ms one is a sub-frame sliver and drops — the exact threshold the
        // jump-cut video render applies, so the EDL and the render agree frame for frame.
        let at_floor = vec![(0, 1_000), (1_034, 1_068), (1_100, 2_000)]; // middle = 34 ms
        let edl = export_cut_edl(&at_floor, 30.0);
        assert!(edl.contains("001  AX"));
        assert!(edl.contains("002  AX"));
        assert!(edl.contains("003  AX"));

        let under_floor = vec![(0, 1_000), (1_034, 1_067), (1_100, 2_000)]; // middle = 33 ms
        let edl2 = export_cut_edl(&under_floor, 30.0);
        assert!(edl2.contains("001  AX"));
        assert!(edl2.contains("002  AX"));
        assert!(!edl2.contains("003  AX"));
    }

    #[test]
    fn ntsc_edl_timecodes_do_not_drift() {
        // One hour of real time at 29.97 fps is 107_892 frames, i.e. NDF 00:59:56:12.
        let mut tr = sample_transcript();
        tr.segments[0].start_ms = 3_600_000;
        tr.segments[0].end_ms = 3_601_000;
        let edl = export_edl(&tr, 29.97);
        assert!(edl.contains("00:59:56:12"), "{edl}");

        let cut = export_cut_edl(&[(3_600_000, 3_601_000)], 29.97);
        assert!(cut.contains("00:59:56:12"), "{cut}");
    }

    #[test]
    fn exports_cut_fcpxml_with_contiguous_asset_clips() {
        let media = MediaRef {
            id: Uuid::new_v4(),
            path: "/tmp/talk & review.mp4".into(),
            duration_ms: 10_000,
            width: 3840,
            height: 2160,
            fps: 60.0,
        };
        let keep_ranges = vec![(0, 2_000), (3_500, 6_000), (7_000, 7_000), (8_000, 9_500)];
        let xml = export_cut_fcpxml(&keep_ranges, &media);

        assert!(xml.contains("<fcpxml version=\"1.10\">"));
        assert!(xml.contains("talk &amp; review.mp4"));
        // Total kept duration = 2000 + 2500 + 1500 = 6000ms
        assert!(xml.contains("<sequence format=\"r1\" duration=\"6000/1000s\">"));
        assert!(xml.contains("offset=\"0/1000s\" start=\"0/1000s\" duration=\"2000/1000s\""));
        assert!(xml.contains("offset=\"2000/1000s\" start=\"3500/1000s\" duration=\"2500/1000s\""));
        assert!(xml.contains("offset=\"4500/1000s\" start=\"8000/1000s\" duration=\"1500/1000s\""));
        assert!(!xml.contains("#4"));
    }

    #[test]
    fn sanitizes_srt_ass_edl_and_handles_ntsc_timebase() {
        let tr = Transcript {
            locale: "vi-VN".into(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![
                TranscriptSegment {
                    id: Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 1_000,
                    raw_asr: "   ".into(),
                    llm_draft: None,
                    text: "   \n\n  ".into(),
                    speaker: None,
                    words: Vec::new(),
                },
                TranscriptSegment {
                    id: Uuid::new_v4(),
                    start_ms: 1_000,
                    end_ms: 2_500,
                    raw_asr: "line1\n\nline2 {tag}".into(),
                    llm_draft: None,
                    text: "line1\r\n\r\nline2 {tag}".into(),
                    speaker: Some("Host, Co-host\nX".into()),
                    words: Vec::new(),
                },
            ],
        };

        let srt = export_srt(&tr);
        assert!(srt.starts_with("1\n00:00:01,000 --> 00:00:02,500\nline1\nline2 {tag}\n\n"));

        let ass = export_ass(&tr);
        // The readability pass drops blank internal lines like the SRT export
        // does, so the dialogue holds one \N between the two caption lines.
        assert!(ass.contains("Default,Host  Co-host X,0,0,0,,line1\\Nline2 \\{tag\\}\n"));

        let edl = export_edl(&tr, 29.97);
        // A whitespace-collapsed speaker label prefixes the clip name, like
        // every other speaker-aware export.
        assert!(edl.contains("* FROM CLIP NAME: Host, Co-host X: line1 line2 {tag}\n"));

        let ntsc_media = MediaRef {
            id: Uuid::new_v4(),
            path: r"C:\Users\Creator\My Video.mp4".into(),
            duration_ms: 5_000,
            width: 1920,
            height: 1080,
            fps: 29.97,
        };
        let fcp = export_fcpxml(&tr, &ntsc_media);
        assert!(fcp.contains("frameDuration=\"1001/30000s\""));
        let prem = export_premiere_xml(&tr, &ntsc_media);
        assert!(prem.contains("<ntsc>TRUE</ntsc>"));
        let cut_fcp = export_cut_fcpxml(&[(0, 2_000)], &ntsc_media);
        assert!(cut_fcp.contains("src=\"file:///C:/Users/Creator/My%20Video.mp4\""));
    }

    #[test]
    fn whole_number_rates_are_not_mistaken_for_ntsc_pull_down() {
        // Regression: the ±0.05 tolerance window swallowed true 24.000/30.000 fps media
        // (0.024/0.03 from the pull-down spellings) and stamped a 0.1%-wrong 1001 frame
        // grid onto footage that has no pull-down.
        let media_at = |fps: f32| MediaRef {
            id: Uuid::new_v4(),
            path: "/tmp/rate.mov".into(),
            duration_ms: 5_000,
            width: 1920,
            height: 1080,
            fps,
        };
        let tr = sample_transcript();

        let fcp24 = export_fcpxml(&tr, &media_at(24.0));
        assert!(
            fcp24.contains("frameDuration=\"1/24s\""),
            "true 24p must keep the 1/24s grid: {fcp24}"
        );
        let prem24 = export_premiere_xml(&tr, &media_at(24.0));
        assert!(
            prem24.contains("<ntsc>FALSE</ntsc>"),
            "true 24p must not declare NTSC: {prem24}"
        );

        let fcp30 = export_fcpxml(&tr, &media_at(30.0));
        assert!(
            fcp30.contains("frameDuration=\"1/30s\""),
            "true 30p must keep the 1/30s grid: {fcp30}"
        );
        let prem30 = export_premiere_xml(&tr, &media_at(30.0));
        assert!(
            prem30.contains("<timebase>30</timebase><ntsc>FALSE</ntsc>"),
            "true 30p must not declare NTSC: {prem30}"
        );

        // The exact pull-down spellings probes report (24000/1001, 30000/1001) stay NTSC.
        let fcp_pd = export_fcpxml(&tr, &media_at(24000.0 / 1001.0));
        assert!(
            fcp_pd.contains("frameDuration=\"1001/24000s\""),
            "24000/1001 must keep the 1001 grid: {fcp_pd}"
        );
        let prem_pd = export_premiere_xml(&tr, &media_at(30000.0 / 1001.0));
        assert!(
            prem_pd.contains("<ntsc>TRUE</ntsc>"),
            "30000/1001 must declare NTSC: {prem_pd}"
        );
    }

    fn redact_range(start_ms: u64, end_ms: u64, mode: AudioRedactMode) -> AudioRedactRange {
        AudioRedactRange {
            start_ms,
            end_ms,
            mode,
        }
    }

    #[test]
    fn pii_censor_report_lists_padded_coalesced_windows_without_text() {
        // Two back-to-back mute cues coalesce into one padded window; a beep elsewhere stays separate.
        let report = export_pii_censor_report(&[
            redact_range(1_000, 1_500, AudioRedactMode::Mute),
            redact_range(1_500, 2_000, AudioRedactMode::Mute),
            redact_range(5_000, 5_400, AudioRedactMode::Beep),
        ]);

        assert!(report.starts_with("# Spoken PII Censor Report\n"));
        // Padded + coalesced: 1000..2000 grows to 850..2150 as one mute window.
        assert!(report.contains("- Censor windows: 2 (1 beep, 1 mute)"));
        assert!(report.contains("| 1 | 00:00:00.850 | 00:00:02.150 | 00:00:01.300 | mute |"));
        assert!(report.contains("| 2 | 00:00:04.850 | 00:00:05.550 | 00:00:00.700 | beep |"));
        // Total = 1300 + 700 = 2000 ms.
        assert!(report.contains("- Total censored audio: 2.000 s"));
        // Never leaks transcript text: the report is timings and modes only.
        assert!(!report.contains("raw_asr"));
    }

    #[test]
    fn pii_censor_report_handles_empty_and_degenerate_ranges() {
        let empty = export_pii_censor_report(&[]);
        assert!(empty.contains("No Spoken PII censor windows are armed."));
        assert!(!empty.contains("| # |"));

        // Inverted / empty-length windows are dropped by the shared padding pass.
        let degenerate = export_pii_censor_report(&[
            redact_range(700, 700, AudioRedactMode::Mute),
            redact_range(900, 800, AudioRedactMode::Beep),
        ]);
        assert!(degenerate.contains("No Spoken PII censor windows are armed."));
    }

    #[test]
    fn pii_censor_report_coalesced_beep_wins_over_mute() {
        // Overlapping windows merge and the beep constituent wins, matching the FFmpeg filtergraph.
        let report = export_pii_censor_report(&[
            redact_range(0, 1_000, AudioRedactMode::Mute),
            redact_range(900, 2_000, AudioRedactMode::Beep),
        ]);
        assert!(report.contains("- Censor windows: 1 (1 beep, 0 mute)"));
        assert!(report.contains("| 1 | 00:00:00.000 | 00:00:02.150 | 00:00:02.150 | beep |"));
    }

    #[test]
    fn censor_report_without_keep_ranges_matches_the_plain_report() {
        let ranges = [
            redact_range(1_000, 1_500, AudioRedactMode::Mute),
            redact_range(5_000, 5_400, AudioRedactMode::Beep),
        ];
        // Empty, degenerate, and inverted keep plans all mean "no cuts applied".
        for keeps in [
            vec![],
            vec![(500, 500)],
            vec![(900, 800)],
            vec![(200, 100), (300, 250)],
        ] {
            assert_eq!(
                export_pii_censor_report_with_cuts(&ranges, &keeps),
                export_pii_censor_report(&ranges),
                "keep plan {keeps:?} must not change the report"
            );
        }
    }

    #[test]
    fn censor_report_drops_windows_swallowed_by_cuts_and_clips_partial_ones() {
        // Padded windows: 850..2150 (mute) and 4850..5550 (beep). A cut removes 3000..6000,
        // so the beep window disappears entirely and the mute window survives untouched.
        let report = export_pii_censor_report_with_cuts(
            &[
                redact_range(1_000, 2_000, AudioRedactMode::Mute),
                redact_range(5_000, 5_400, AudioRedactMode::Beep),
            ],
            &[(0, 3_000), (6_000, 10_000)],
        );
        assert!(report.contains("- Censor windows: 1 (0 beep, 1 mute)"));
        assert!(report.contains("| 1 | 00:00:00.850 | 00:00:02.150 | 00:00:01.300 | mute |"));
        assert!(report.contains("- Total censored audio: 1.300 s"));
        let note = "Smart Auto-Cut is applied to this export: 1 window(s) fell entirely \
                    inside cut ranges and are not in the exported media";
        assert!(report.contains(note));
        // Removed audio = padded armed total (2.000 s) - surviving (1.300 s) = 0.700 s.
        assert!(report.contains("0.700 s of armed audio was removed with the cuts"));
    }

    #[test]
    fn censor_report_clips_a_window_straddling_a_cut_and_keeps_the_surviving_mode() {
        // Padded window 850..2150; a cut 1400..1800 splits it into 850..1400 and 1800..2150.
        // The second piece is printed on the exported media's post-cut timeline: the 400 ms
        // cut is already gone, so it plays at 1400..1750 — adjacent to its first piece —
        // not at the source times 1800..2150 the exported file no longer contains.
        let report = export_pii_censor_report_with_cuts(
            &[redact_range(1_000, 2_000, AudioRedactMode::Beep)],
            &[(0, 1_400), (1_800, 10_000)],
        );
        assert!(report.contains("- Censor windows: 2 (2 beep, 0 mute)"));
        assert!(report.contains("| 1 | 00:00:00.850 | 00:00:01.400 | 00:00:00.550 | beep |"));
        assert!(report.contains("| 2 | 00:00:01.400 | 00:00:01.750 | 00:00:00.350 | beep |"));
        assert!(report.contains("- Total censored audio: 0.900 s"));
        assert!(report.contains("1 window(s) were clipped at a cut boundary"));
        // No window was dropped entirely, so the report must not claim one was.
        assert!(report.contains("0 window(s) fell entirely inside cut ranges"));
        // The report states its coordinate system so the audit can be trusted.
        assert!(report.contains("post-cut timeline"));
    }

    #[test]
    fn censor_report_places_windows_after_a_cut_on_the_compacted_timeline() {
        // A beep armed at source 7000..7400 (padded to 6850..7550) sits in the second keep
        // range of a plan that removes 3000..6000. In the exported file the cut audio is
        // gone, so the beep plays 3000 ms earlier: the report must print 3850..4550, the
        // time it is actually audible.
        let report = export_pii_censor_report_with_cuts(
            &[redact_range(7_000, 7_400, AudioRedactMode::Beep)],
            &[(0, 3_000), (6_000, 10_000)],
        );
        assert!(report.contains("| 1 | 00:00:03.850 | 00:00:04.550 | 00:00:00.700 | beep |"));
        // No window was dropped or clipped, yet the timestamps still moved: the coordinate
        // note must appear even when the drop/clip note does not.
        assert!(report.contains("post-cut timeline"));
        assert!(!report.contains("fell entirely inside cut ranges"));
    }

    #[test]
    fn censor_report_post_cut_pieces_stay_ordered_inside_the_compacted_duration() {
        // Windows in both keep ranges, one straddling the cut: every printed piece must be
        // ordered and inside the post-cut duration (sum of keep lengths = 6000 ms).
        let keeps = [(0, 2_000), (5_000, 9_000)];
        let report = export_pii_censor_report_with_cuts(
            &[
                redact_range(200, 600, AudioRedactMode::Beep),
                redact_range(1_800, 5_600, AudioRedactMode::Mute),
                redact_range(8_000, 8_300, AudioRedactMode::Beep),
            ],
            &keeps,
        );
        // Padded windows: 50..750, 1650..5750, 7850..8450. The cut 2000..5000 removes
        // 3000 ms, so the second keep range starts at post-cut 2000:
        //   50..750 stays; the straddling mute splits into 1650..2000 + 5000..5750,
        //   printing as the adjacent 1650..2000 + 2000..2750; and 7850..8450 -> 4850..5450.
        assert!(report.contains("| 1 | 00:00:00.050 | 00:00:00.750 | 00:00:00.700 | beep |"));
        assert!(report.contains("| 2 | 00:00:01.650 | 00:00:02.000 | 00:00:00.350 | mute |"));
        assert!(report.contains("| 3 | 00:00:02.000 | 00:00:02.750 | 00:00:00.750 | mute |"));
        assert!(report.contains("| 4 | 00:00:04.850 | 00:00:05.450 | 00:00:00.600 | beep |"));
        // Totals are unchanged by the remap: 700 + 350 + 750 + 600 = 2400 ms.
        assert!(report.contains("- Total censored audio: 2.400 s"));
        // Every piece fits inside the compacted 6000 ms export and none reaches a source-only
        // time any longer: 00:00:08.x existed only on the source timeline.
        assert!(!report.contains("00:00:08."));
    }

    #[test]
    fn censor_report_with_cuts_still_never_prints_transcript_text() {
        let report = export_pii_censor_report_with_cuts(
            &[redact_range(1_000, 2_000, AudioRedactMode::Mute)],
            &[(0, 1_200)],
        );
        assert!(!report.contains("raw_asr"));
        // The cue is only 200 ms of its padded 1300 ms window kept.
        assert!(report.contains("| 1 | 00:00:00.850 | 00:00:01.200 | 00:00:00.350 | mute |"));
    }

    // ------------------------------------------------------------------
    // Randomized invariant sweep over redaction-track cut remapping.
    // ------------------------------------------------------------------

    /// Deterministic xorshift64* PRNG so every sweep is reproducible from its seed.
    struct SweepRng(u64);

    impl SweepRng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next_u64() % n.max(1)
        }

        fn chance(&mut self, percent: u64) -> bool {
            self.below(100) < percent
        }
    }

    #[test]
    fn randomized_redaction_remap_matches_the_post_cut_timeline_oracle() {
        for seed in 0..2_000_u64 {
            let mut rng = SweepRng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let fps = [24.0_f64, 29.97, 30.0, 60.0][rng.below(4) as usize] as f32;
            let duration_ms = 10_000 + rng.below(50_000);

            // Aggressive but realistic cut list: overlaps, disorder, spans past the
            // media end, disabled and inverted spans included.
            let mut cuts = Vec::new();
            let cut_count = rng.below(8);
            for _ in 0..cut_count {
                let start = rng.below(duration_ms + 2_000);
                let end = start + 50 + rng.below(4_000);
                cuts.push(CutSpan {
                    start_ms: start,
                    end_ms: if rng.chance(8) { start } else { end },
                    reason: CutReason::Silence,
                    enabled: !rng.chance(20),
                });
            }

            // Independent oracle: clamp + sort + merge the enabled cuts, then locate
            // every millisecond by its position in the KEEP plan (cumulative keep-range
            // offsets) instead of the implementation's removed-time prefix sums.
            let mut intervals: Vec<(u64, u64)> = cuts
                .iter()
                .filter(|c| c.enabled && c.end_ms > c.start_ms)
                .map(|c| (c.start_ms.min(duration_ms), c.end_ms.min(duration_ms)))
                .filter(|&(s, e)| e > s)
                .collect();
            intervals.sort_unstable();
            let mut removed: Vec<(u64, u64)> = Vec::new();
            for (s, e) in intervals {
                if let Some(last) = removed.last_mut()
                    && s <= last.1
                {
                    last.1 = last.1.max(e);
                } else {
                    removed.push((s, e));
                }
            }
            let mut keep: Vec<(u64, u64)> = Vec::new();
            let mut cursor = 0_u64;
            for &(cs, ce) in &removed {
                if cs > cursor {
                    keep.push((cursor, cs));
                }
                cursor = ce;
            }
            if cursor < duration_ms {
                keep.push((cursor, duration_ms));
            }

            // Post-cut millisecond position of a timeline instant, via keep ranges.
            // Inside a removed span the position is the right (post-cut) boundary;
            // instants past the media end keep shifting by the total removed time.
            let oracle_post_ms = |t: u64| -> u64 {
                let removed_total: u64 = removed.iter().map(|&(s, e)| e - s).sum();
                if t >= duration_ms {
                    return t - removed_total;
                }
                let mut offset = 0_u64;
                for &(s, e) in &keep {
                    if t < s {
                        // Inside the cut immediately before this keep range: the
                        // surviving right boundary sits at `offset`.
                        return offset;
                    }
                    if t < e {
                        return offset + (t - s);
                    }
                    offset += e - s;
                }
                offset
            };
            let inside_a_cut = |t: u64| removed.iter().any(|&(s, e)| t >= s && t < e);
            let oracle_frame = |t_ms: u64| ((t_ms as f64 / 1000.0) * fps as f64).round() as u64;

            // Random tracks: sorted keyframes with unique confidences (so boundary
            // dedup is deterministic), possibly reaching past the media end like the
            // zero-leak padding does.
            let max_frame = ((duration_ms as f64 / 1000.0) * fps as f64).ceil() as u64 + 2;
            let mut tracks = Vec::new();
            let track_count = 1 + rng.below(6);
            for t in 0..track_count {
                let kf_count = rng.below(8);
                let mut keyframes = Vec::new();
                let mut frame = rng.below(max_frame);
                for k in 0..kf_count {
                    keyframes.push(RedactionKeyframe {
                        frame_index: frame,
                        bbox: NormalizedBox {
                            x: ((t * 8 + k) % 17) as f32 / 17.0,
                            y: ((t + k * 3) % 13) as f32 / 13.0,
                            w: 0.05 + ((k % 5) as f32) / 100.0,
                            h: 0.05 + ((t % 5) as f32) / 100.0,
                        },
                        // Unique per keyframe: boundary-collapse dedup keeps the
                        // higher confidence, and ties would make the oracle ambiguous.
                        confidence: 0.5 + ((t * 8 + k) as f32) / 1000.0,
                    });
                    frame = (frame + rng.below(400)).min(max_frame);
                }
                tracks.push(RedactionTrack {
                    track_id: t,
                    kind: RedactionKind::Face,
                    enabled: true,
                    whitelisted: false,
                    keyframes,
                });
            }

            let out = remap_redaction_tracks_for_cuts(&tracks, &cuts, fps, duration_ms);

            // Oracle expectation per track: with no effective cut the implementation
            // documents "tracks are returned unchanged" (no sort, no dedup), so mirror
            // that early return; otherwise a track with no surviving keyframes — empty
            // to begin with, or every keyframe inside removed spans — is dropped, and
            // every surviving keyframe projects to its post-cut position (inside-cut
            // keyframes to the nearer surviving boundary), then sorts by frame and
            // dedups by confidence.
            let mut expected_tracks: Vec<Vec<RedactionKeyframe>> = Vec::new();
            if removed.is_empty() {
                for track in &tracks {
                    expected_tracks.push(track.keyframes.clone());
                }
                let out = remap_redaction_tracks_for_cuts(&tracks, &cuts, fps, duration_ms);
                assert_eq!(
                    out, tracks,
                    "seed {seed}: no effective cuts must return the tracks unchanged"
                );
                continue;
            }
            for track in &tracks {
                if track
                    .keyframes
                    .iter()
                    .all(|kf| inside_a_cut(frame_to_ms(kf.frame_index, fps)))
                {
                    continue;
                }
                let mut mapped: Vec<RedactionKeyframe> = Vec::new();
                for kf in &track.keyframes {
                    let kf_ms = frame_to_ms(kf.frame_index, fps);
                    let target_ms = if let Some(&(cs, ce)) =
                        removed.iter().find(|&&(s, e)| kf_ms >= s && kf_ms < e)
                    {
                        // `oracle_post_ms` already returns the post-cut RIGHT boundary
                        // position for an instant inside a removed span; no +1 needed.
                        let right = oracle_post_ms(ce.saturating_sub(1));
                        if cs == 0 {
                            right
                        } else {
                            let left = oracle_post_ms(cs - 1);
                            if kf_ms - (cs - 1) <= ce - kf_ms {
                                left
                            } else {
                                right
                            }
                        }
                    } else {
                        oracle_post_ms(kf_ms)
                    };
                    mapped.push(RedactionKeyframe {
                        frame_index: oracle_frame(target_ms),
                        bbox: kf.bbox,
                        confidence: kf.confidence,
                    });
                }
                mapped.sort_by(|a, b| {
                    a.frame_index
                        .cmp(&b.frame_index)
                        .then(b.confidence.total_cmp(&a.confidence))
                });
                mapped.dedup_by_key(|kf| kf.frame_index);
                if !mapped.is_empty() {
                    expected_tracks.push(mapped);
                }
            }

            let out_non_empty: Vec<&RedactionTrack> =
                out.iter().filter(|t| !t.keyframes.is_empty()).collect();
            assert_eq!(
                out_non_empty.len(),
                expected_tracks.iter().filter(|kfs| !kfs.is_empty()).count(),
                "seed {seed}: track count {} vs expected {}",
                out_non_empty.len(),
                expected_tracks.iter().filter(|k| !k.is_empty()).count()
            );
            let mut expected_idx = expected_tracks.iter();
            for track in &out {
                match expected_idx.next() {
                    Some(expected) => {
                        assert_eq!(
                            &track.keyframes, expected,
                            "seed {seed} track {}: remapped keyframes diverge from the post-cut oracle",
                            track.track_id
                        );
                    }
                    None => panic!("seed {seed}: unexpected extra output track"),
                }
            }
            assert_eq!(
                expected_idx.count(),
                0,
                "seed {seed}: expected tracks missing from the output"
            );

            // Geometry sanity that does not depend on the oracle: sorted, unique frames.
            for track in &out {
                for w in track.keyframes.windows(2) {
                    assert!(
                        w[0].frame_index < w[1].frame_index,
                        "seed {seed}: output keyframes not strictly increasing"
                    );
                }
            }
        }
    }

    /// Frame-timecode exports (redaction FCPXML/Premiere, subtitle FCPXML/Premiere, cut
    /// FCPXML) resolved a bare `safe_fps(media.fps)` while the CFR burn-in stream, the
    /// alpha-mask matte and the cut EDL resolved the shared rule — so an unprobed ref
    /// (`fps: 0`) wrote 30 fps timecodes beside video exported at the container's real rate.
    /// `media_dims_and_fps` now resolves through `FfmpegMediaExtractor::resolve_export_fps`.
    #[cfg(unix)]
    #[test]
    fn media_dims_resolve_an_unprobed_ref_through_the_container_probe() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tinycut_export_dims_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir for fake ffprobe");
        let script = dir.join("fake-ffprobe.sh");
        std::fs::write(&script, "#!/bin/sh\necho 'avg_frame_rate=25/1'\n").expect("write script");
        let mut perms = std::fs::metadata(&script).expect("stat").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).expect("chmod");
        let extractor = FfmpegMediaExtractor::new("ffmpeg", script.to_str().unwrap());

        let unprobed = MediaRef {
            id: Uuid::new_v4(),
            path: "/tmp/tinycut-unprobed-export.mp4".into(),
            duration_ms: 1_000,
            width: 1920,
            height: 1080,
            fps: 0.0,
        };
        let (_, _, fps_f, fps_int) = media_dims_and_fps_with(&extractor, &unprobed);
        assert_eq!(fps_f, 25.0, "the container's real rate drives the frame timecodes");
        assert_eq!(fps_int, 25);

        // A usable ref fps wins without any probe: a failing probe here would fall back to 30.
        let broken = FfmpegMediaExtractor::new("ffmpeg", "/nonexistent-ffprobe");
        let probed = MediaRef {
            id: Uuid::new_v4(),
            path: "/tmp/tinycut-probed-export.mp4".into(),
            duration_ms: 1_000,
            width: 1920,
            height: 1080,
            fps: 24.0,
        };
        let (_, _, fps_f2, _) = media_dims_and_fps_with(&broken, &probed);
        assert_eq!(fps_f2, 24.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
