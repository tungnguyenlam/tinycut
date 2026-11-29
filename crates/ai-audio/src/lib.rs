use std::collections::HashSet;
use std::path::{Path, PathBuf};
#[cfg(any(feature = "whisper", feature = "vad-onnx"))]
use tinycut_core_domain::DomainError;
use tinycut_core_domain::{
    CutReason, CutSpan, DomainResult, EditDiff, EditType, GlossaryEntry, MediaRef, ModelType,
    Transcript, TranscriptSegment, WordTiming,
};
use tinycut_media_engine::{FfmpegMediaExtractor, MediaExtractor};
use tinycut_model_hub::ModelManager;
use uuid::Uuid;

/// A detected speech or silence span in milliseconds (used by Smart Auto-Cut).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SilenceSpan {
    pub start_ms: u64,
    pub end_ms: u64,
}

/// Builds the ASR `initial_prompt` / hotword hint from the creator's local Personal Glossary.
pub fn build_glossary_prompt(glossary: &[String]) -> String {
    if glossary.is_empty() {
        return String::new();
    }
    format!("Glossary terms: {}.", glossary.join(", "))
}

/// Detects silence regions in 16kHz mono PCM using RMS energy thresholding (zero-download fallback
/// when Silero-VAD ONNX weights are not installed yet).
pub fn detect_silences_pcm16k(
    pcm: &[f32],
    rms_threshold: f32,
    min_silence_ms: u64,
) -> Vec<SilenceSpan> {
    const SAMPLE_RATE: usize = 16_000;
    const WINDOW_MS: u64 = 20;
    const WINDOW_SAMPLES: usize = (SAMPLE_RATE * WINDOW_MS as usize) / 1000;

    let mut spans = Vec::new();
    let mut silence_start: Option<u64> = None;

    for (idx, chunk) in pcm.chunks(WINDOW_SAMPLES).enumerate() {
        let ms = (idx as u64) * WINDOW_MS;
        let energy = (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len().max(1) as f32).sqrt();
        if energy < rms_threshold {
            if silence_start.is_none() {
                silence_start = Some(ms);
            }
        } else if let Some(start) = silence_start.take()
            && ms.saturating_sub(start) >= min_silence_ms
        {
            spans.push(SilenceSpan {
                start_ms: start,
                end_ms: ms,
            });
        }
    }

    if let Some(start) = silence_start {
        let end_ms = ((pcm.len() as u64) * 1000) / SAMPLE_RATE as u64;
        if end_ms.saturating_sub(start) >= min_silence_ms {
            spans.push(SilenceSpan { start_ms: start, end_ms });
        }
    }
    spans
}

/// Runs neural Voice Activity Detection using the default lightweight **Silero-VAD v5** ONNX model
/// (`silero_vad.onnx`, 16 kHz mono PCM, 512-sample windows with 64-sample rolling context).
#[cfg(feature = "vad-onnx")]
pub fn detect_silences_silero_vad(
    pcm_16k: &[f32],
    model_path: &Path,
    speech_threshold: f32,
    min_silence_ms: u64,
) -> DomainResult<Vec<SilenceSpan>> {
    use ort::session::Session;
    use ort::value::Tensor;

    const SAMPLE_RATE: i64 = 16_000;
    const WINDOW_SAMPLES: usize = 512;
    const CONTEXT_SAMPLES: usize = 64;
    const WINDOW_MS: u64 = 32; // 512 / 16000 = 32 ms

    let env = tinycut_model_hub::shared_ort_environment()?;

    let mut session = Session::builder(env)
        .map_err(|e| DomainError::Inference(format!("ort session builder failed: {e}")))?
        .with_intra_threads(2)
        .map_err(|e| DomainError::Inference(format!("ort threads config failed: {e}")))?
        .commit_from_file(model_path)
        .map_err(|e| {
            DomainError::Inference(format!(
                "failed to load silero-vad ONNX from {}: {e}",
                model_path.display()
            ))
        })?;

    let mut state = vec![0.0_f32; 2 * 128];
    let mut context = [0.0_f32; CONTEXT_SAMPLES];
    let mut spans = Vec::new();
    let mut silence_start: Option<u64> = None;

    for (idx, chunk) in pcm_16k.chunks(WINDOW_SAMPLES).enumerate() {
        let mut window = [0.0_f32; WINDOW_SAMPLES];
        window[..chunk.len()].copy_from_slice(chunk);

        let mut input_buf = Vec::with_capacity(CONTEXT_SAMPLES + WINDOW_SAMPLES);
        input_buf.extend_from_slice(&context);
        input_buf.extend_from_slice(&window);
        context.copy_from_slice(&window[WINDOW_SAMPLES - CONTEXT_SAMPLES..]);

        let input_tensor = Tensor::from_array(([1_usize, CONTEXT_SAMPLES + WINDOW_SAMPLES], input_buf))
            .map_err(|e| DomainError::Inference(format!("vad input tensor error: {e}")))?;
        let state_tensor = Tensor::from_array(([2_usize, 1, 128], state.clone()))
            .map_err(|e| DomainError::Inference(format!("vad state tensor error: {e}")))?;
        let sr_tensor = Tensor::from_array(([1_usize], vec![SAMPLE_RATE]))
            .map_err(|e| DomainError::Inference(format!("vad sr tensor error: {e}")))?;

        let outputs = session
            .run(ort::inputs![
                "input" => input_tensor,
                "state" => state_tensor,
                "sr" => sr_tensor
            ])
            .map_err(|e| DomainError::Inference(format!("silero-vad inference failed: {e}")))?;

        let (_, prob_slice) = outputs["output"]
            .try_extract_tensor::<f32>()
            .map_err(|e| DomainError::Inference(format!("vad output extract error: {e}")))?;
        let speech_prob = prob_slice.first().copied().unwrap_or(0.0);

        let (_, next_state) = outputs["stateN"]
            .try_extract_tensor::<f32>()
            .map_err(|e| DomainError::Inference(format!("vad stateN extract error: {e}")))?;
        if next_state.len() == state.len() {
            state.copy_from_slice(next_state);
        }

        let ms = (idx as u64) * WINDOW_MS;
        if speech_prob < speech_threshold {
            if silence_start.is_none() {
                silence_start = Some(ms);
            }
        } else if let Some(start) = silence_start.take()
            && ms.saturating_sub(start) >= min_silence_ms
        {
            spans.push(SilenceSpan {
                start_ms: start,
                end_ms: ms,
            });
        }
    }

    if let Some(start) = silence_start {
        let end_ms = ((pcm_16k.len() as u64) * 1000) / SAMPLE_RATE as u64;
        if end_ms.saturating_sub(start) >= min_silence_ms {
            spans.push(SilenceSpan { start_ms: start, end_ms });
        }
    }
    Ok(spans)
}

fn is_combining_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE20..=0xFE2F
    )
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || is_combining_mark(c)
}

/// Applies Personal Glossary substitutions (`spoken_variant -> preferred_term`) and basic
/// Vietnamese/English punctuation & filler cleanup.
pub fn apply_glossary_and_cleanup(
    text: &str,
    entries: &[GlossaryEntry],
    strip_fillers: bool,
) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    // Apply longer multi-word spoken variants before shorter substrings in a SINGLE span-locked
    // pass so e.g. `"mác búc e"` -> `"MacBook Air"` wins over `"mác búc"` -> `"MacBook"`, and
    // later entries can never rewrite words inside earlier substituted `preferred_term`s.
    let mut ordered_entries: Vec<&GlossaryEntry> = entries
        .iter()
        .filter(|e| !e.spoken_variant.trim().is_empty())
        .collect();
    ordered_entries.sort_by(|a, b| {
        b.spoken_variant
            .trim()
            .chars()
            .count()
            .cmp(&a.spoken_variant.trim().chars().count())
    });

    let (mut result, starts_with_glossary_term) =
        apply_glossary_single_pass(trimmed, &ordered_entries);

    if strip_fillers {
        for filler in ["ờ, ", "à, ", "ừm, ", "kiểu như ", "uh, ", "um, "] {
            result = replace_case_insensitive_unicode(&result, filler, "", true);
        }
    }

    // Normalize whitespace, tighten stray spaces before punctuation, and capitalize the first
    // character unless the sentence starts with a case-sensitive glossary term (e.g., "iPhone", "macOS").
    let collapsed = result.split_whitespace().collect::<Vec<_>>().join(" ");
    let punctuated = collapsed
        .replace(" ,", ",")
        .replace(" .", ".")
        .replace(" !", "!")
        .replace(" ?", "?");
    if starts_with_glossary_term {
        return punctuated;
    }
    let mut chars = punctuated.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

fn apply_glossary_single_pass(
    haystack: &str,
    ordered_entries: &[&GlossaryEntry],
) -> (String, bool) {
    if ordered_entries.is_empty() {
        return (haystack.to_string(), false);
    }

    let prepared: Vec<(Vec<char>, &str, bool, bool)> = ordered_entries
        .iter()
        .filter_map(|e| {
            let needle = e.spoken_variant.trim();
            let needle_lower: Vec<char> = needle.chars().flat_map(|c| c.to_lowercase()).collect();
            if needle_lower.is_empty() {
                return None;
            }
            let check_leading = needle.chars().next().is_some_and(is_word_char);
            let check_trailing = needle.chars().last().is_some_and(is_word_char);
            Some((
                needle_lower,
                e.preferred_term.as_str(),
                check_leading,
                check_trailing,
            ))
        })
        .collect();

    if prepared.is_empty() {
        return (haystack.to_string(), false);
    }

    let mut folded: Vec<(char, usize, usize)> = Vec::with_capacity(haystack.len());
    for (byte_start, ch) in haystack.char_indices() {
        let byte_end = byte_start + ch.len_utf8();
        for lc in ch.to_lowercase() {
            folded.push((lc, byte_start, byte_end));
        }
    }

    let mut out = String::with_capacity(haystack.len());
    let mut last_byte = 0_usize;
    let mut idx = 0_usize;
    let mut starts_with_glossary = false;

    while idx < folded.len() {
        let mut matched: Option<(usize, usize, usize, &str)> = None;
        for (needle_lower, replacement, check_leading, check_trailing) in &prepared {
            let nlen = needle_lower.len();
            if idx + nlen > folded.len() {
                continue;
            }
            if !(0..nlen).all(|k| folded[idx + k].0 == needle_lower[k]) {
                continue;
            }
            let match_start = folded[idx].1;
            let match_end = folded[idx + nlen - 1].2;
            let starts_at_char_boundary = idx == 0 || folded[idx - 1].2 <= match_start;
            let ends_at_char_boundary =
                idx + nlen == folded.len() || folded[idx + nlen].1 >= match_end;
            let leading_ok = !check_leading
                || haystack[..match_start]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !is_word_char(c));
            let trailing_ok = !check_trailing
                || haystack[match_end..]
                    .chars()
                    .next()
                    .is_none_or(|c| !is_word_char(c));

            if starts_at_char_boundary && ends_at_char_boundary && leading_ok && trailing_ok {
                matched = Some((nlen, match_start, match_end, *replacement));
                break;
            }
        }

        if let Some((nlen, match_start, match_end, replacement)) = matched {
            if match_start == 0 {
                starts_with_glossary = true;
            }
            out.push_str(&haystack[last_byte..match_start]);
            out.push_str(replacement);
            last_byte = match_end;
            idx += nlen;
        } else {
            idx += 1;
        }
    }

    if last_byte == 0 {
        return (haystack.to_string(), false);
    }
    out.push_str(&haystack[last_byte..]);
    (out, starts_with_glossary)
}

/// Unicode-safe case-insensitive replacement that preserves original byte spans even when
/// `char::to_lowercase()` expands to a different byte or char length, and optionally enforces
/// Unicode word boundaries (including NFD combining marks) when the needle starts or ends with a word char.
fn replace_case_insensitive_unicode(
    haystack: &str,
    needle: &str,
    replacement: &str,
    respect_word_boundaries: bool,
) -> String {
    let needle_lower: Vec<char> = needle.chars().flat_map(|c| c.to_lowercase()).collect();
    if needle_lower.is_empty() {
        return haystack.to_string();
    }

    // Map each lowercased character back to the original character's byte range in `haystack`.
    let mut folded: Vec<(char, usize, usize)> = Vec::with_capacity(haystack.len());
    for (byte_start, ch) in haystack.char_indices() {
        let byte_end = byte_start + ch.len_utf8();
        for lc in ch.to_lowercase() {
            folded.push((lc, byte_start, byte_end));
        }
    }

    let nlen = needle_lower.len();
    if folded.len() < nlen {
        return haystack.to_string();
    }

    let check_leading_boundary =
        respect_word_boundaries && needle.chars().next().is_some_and(is_word_char);
    let check_trailing_boundary =
        respect_word_boundaries && needle.chars().last().is_some_and(is_word_char);

    let mut out = String::with_capacity(haystack.len());
    let mut last_byte = 0_usize;
    let mut idx = 0_usize;

    while idx + nlen <= folded.len() {
        let matches = (0..nlen).all(|k| folded[idx + k].0 == needle_lower[k]);
        if !matches {
            idx += 1;
            continue;
        }

        let match_start = folded[idx].1;
        let match_end = folded[idx + nlen - 1].2;

        // Avoid splitting a multi-char lowercase expansion in the middle of a single source char.
        let starts_at_char_boundary = idx == 0 || folded[idx - 1].2 <= match_start;
        let ends_at_char_boundary =
            idx + nlen == folded.len() || folded[idx + nlen].1 >= match_end;

        let leading_ok = !check_leading_boundary
            || haystack[..match_start]
                .chars()
                .next_back()
                .is_none_or(|c| !is_word_char(c));
        let trailing_ok = !check_trailing_boundary
            || haystack[match_end..]
                .chars()
                .next()
                .is_none_or(|c| !is_word_char(c));

        if starts_at_char_boundary && ends_at_char_boundary && leading_ok && trailing_ok {
            out.push_str(&haystack[last_byte..match_start]);
            out.push_str(replacement);
            last_byte = match_end;
            idx += nlen;
        } else {
            idx += 1;
        }
    }

    if last_byte == 0 {
        return haystack.to_string();
    }
    out.push_str(&haystack[last_byte..]);
    out
}

/// Builds the Qwen2.5 ChatML prompt for bilingual Vietnamese/English subtitle cleanup.
pub fn build_subtitle_fixer_prompt(raw_text: &str, glossary_entries: &[GlossaryEntry]) -> String {
    let glossary_block = if glossary_entries.is_empty() {
        String::new()
    } else {
        let pairs: Vec<String> = glossary_entries
            .iter()
            .take(32)
            .map(|e| format!("\"{}\" -> \"{}\"", e.spoken_variant, e.preferred_term))
            .collect();
        format!("\nPersonal glossary replacements: {}", pairs.join("; "))
    };

    format!(
        "<|im_start|>system\n\
         You are a concise bilingual Vietnamese/English video subtitle editor. \
         Fix punctuation, capitalization, speech fillers (ờ, à, ừm, kiểu như), and English tech/brand loanwords while preserving the exact meaning. \
         Output ONLY the cleaned subtitle line with no commentary or quotes.{glossary_block}<|im_end|>\n\
         <|im_start|>user\n{raw_text}<|im_end|>\n\
         <|im_start|>assistant\n"
    )
}

/// Computes an `EditDiff` when a creator edits a subtitle segment (for opt-in telemetry).
pub fn compute_edit_diff(segment: &TranscriptSegment, user_final: &str) -> Option<EditDiff> {
    let final_trimmed = user_final.trim();
    if final_trimmed == segment.raw_asr.trim() {
        return None;
    }
    let edit_type = if final_trimmed.eq_ignore_ascii_case(segment.raw_asr.trim()) {
        EditType::Punctuation
    } else {
        EditType::WordFix
    };
    Some(EditDiff {
        raw_asr: segment.raw_asr.clone(),
        llm_draft: segment.llm_draft.clone(),
        user_final: final_trimmed.to_string(),
        edit_type,
        audio_clip_ref: None,
    })
}

/// Pluggable subtitle cleanup backend.
///
/// Ships with [`DeterministicGlossaryFixer`] out of the box (fast, zero-weight
/// Personal Glossary + Vietnamese/English filler/punctuation cleanup) while
/// keeping a clean extension point for future `llama.cpp`, ONNX, or Cloud Boost
/// subtitle fixers.
pub trait SubtitleFixer: Send + Sync {
    /// Model/backend version identifier recorded in `Transcript::llm_model_version`.
    fn model_version(&self) -> String;

    /// Cleans a single subtitle line using the creator's Personal Glossary.
    fn fix_line(&self, text: &str, glossary_entries: &[GlossaryEntry]) -> DomainResult<String>;

    /// Cleans every non-empty segment in `transcript` in place, updating `llm_draft`,
    /// `text`, and `llm_model_version`.
    fn fix_transcript(
        &self,
        transcript: &mut Transcript,
        glossary_entries: &[GlossaryEntry],
    ) -> DomainResult<()> {
        for seg in &mut transcript.segments {
            if seg.text.trim().is_empty() {
                continue;
            }
            let cleaned = self.fix_line(&seg.text, glossary_entries)?;
            seg.llm_draft = Some(cleaned.clone());
            seg.text = cleaned;
        }
        transcript.llm_model_version = Some(self.model_version());
        Ok(())
    }
}

/// Deterministic Personal Glossary + Vietnamese/English casing, punctuation, and
/// filler cleanup implementation of [`SubtitleFixer`].
#[derive(Debug, Clone)]
pub struct DeterministicGlossaryFixer {
    pub model_version: String,
    pub strip_fillers: bool,
}

impl Default for DeterministicGlossaryFixer {
    fn default() -> Self {
        Self {
            model_version: "deterministic-glossary-v1".into(),
            strip_fillers: true,
        }
    }
}

impl DeterministicGlossaryFixer {
    pub fn new(model_version: impl Into<String>) -> Self {
        Self {
            model_version: model_version.into(),
            strip_fillers: true,
        }
    }

    pub fn with_strip_fillers(mut self, strip_fillers: bool) -> Self {
        self.strip_fillers = strip_fillers;
        self
    }
}

impl SubtitleFixer for DeterministicGlossaryFixer {
    fn model_version(&self) -> String {
        self.model_version.clone()
    }

    fn fix_line(&self, text: &str, glossary_entries: &[GlossaryEntry]) -> DomainResult<String> {
        Ok(apply_glossary_and_cleanup(
            text,
            glossary_entries,
            self.strip_fillers,
        ))
    }
}

/// Local on-device audio & text inference engine plugged into TinyCut's consolidated ML stack:
/// - **ASR:** `Whisper Base (Q5_1)` via `whisper-rs` (GGML)
/// - **VAD:** `Silero-VAD v5` via `ort` (ONNX)
/// - **Subtitle Fixer:** pluggable [`SubtitleFixer`] (defaults to [`DeterministicGlossaryFixer`])
#[derive(Debug, Clone)]
pub struct LocalAudioEngine {
    pub asr_model_version: String,
    pub vad_model_version: String,
    pub llm_model_version: String,
    pub whisper_model_path: Option<PathBuf>,
    pub vad_model_path: Option<PathBuf>,
    pub llm_model_path: Option<PathBuf>,
    pub llm_tokenizer_path: Option<PathBuf>,
    pub locale: String,
}

impl Default for LocalAudioEngine {
    fn default() -> Self {
        Self::from_model_manager(&ModelManager::default())
    }
}

impl LocalAudioEngine {
    pub fn new(asr_model_version: impl Into<String>, llm_model_version: impl Into<String>) -> Self {
        Self {
            asr_model_version: asr_model_version.into(),
            vad_model_version: "silero-vad-v5".into(),
            llm_model_version: llm_model_version.into(),
            whisper_model_path: None,
            vad_model_path: None,
            llm_model_path: None,
            llm_tokenizer_path: None,
            locale: "vi-VN".into(),
        }
    }

    /// Creates a `LocalAudioEngine` wired automatically to any installed default lightweight models
    /// managed by `mgr` (`~/.tinycut/models` by default).
    pub fn from_model_manager(mgr: &ModelManager) -> Self {
        Self {
            asr_model_version: "whisper-base-q5_1".into(),
            vad_model_version: "silero-vad-v5".into(),
            llm_model_version: "qwen2.5-0.5b-instruct-q4_k_m".into(),
            whisper_model_path: mgr.resolve_if_installed(ModelType::Asr),
            vad_model_path: mgr.resolve_if_installed(ModelType::Vad),
            llm_model_path: mgr.resolve_if_installed(ModelType::TextFixer),
            llm_tokenizer_path: mgr.resolve_if_installed(ModelType::TextFixerTokenizer),
            locale: "vi-VN".into(),
        }
    }

    pub fn with_whisper_model(mut self, path: impl Into<PathBuf>) -> Self {
        self.whisper_model_path = Some(path.into());
        self
    }

    pub fn with_vad_model(mut self, path: impl Into<PathBuf>) -> Self {
        self.vad_model_path = Some(path.into());
        self
    }

    pub fn with_llm_model(
        mut self,
        gguf_path: impl Into<PathBuf>,
        tokenizer_path: impl Into<PathBuf>,
    ) -> Self {
        self.llm_model_path = Some(gguf_path.into());
        self.llm_tokenizer_path = Some(tokenizer_path.into());
        self
    }

    /// Detects silence regions in 16 kHz mono PCM using **Silero-VAD v5 ONNX** when installed,
    /// falling back gracefully to RMS energy thresholding.
    pub fn detect_silences(&self, pcm_16k: &[f32], min_silence_ms: u64) -> Vec<SilenceSpan> {
        #[cfg(feature = "vad-onnx")]
        if let Some(vad_path) = &self.vad_model_path
            && vad_path.exists()
        {
            match detect_silences_silero_vad(pcm_16k, vad_path, 0.5, min_silence_ms) {
                Ok(spans) => return spans,
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "Silero-VAD ONNX failed; falling back to RMS energy VAD"
                    );
                }
            }
        }
        detect_silences_pcm16k(pcm_16k, 0.015, min_silence_ms)
    }

    /// Detects silence spans directly from a `MediaRef` and maps them to enabled [`CutSpan`]s.
    ///
    /// When `media.path` exists on disk, extracts 16 kHz mono PCM via `FfmpegMediaExtractor`
    /// and runs [`Self::detect_silences`]. For virtual/demo `MediaRef`s not backed by a file
    /// on disk, returns deterministic synthetic silence spans within `media.duration_ms` when
    /// the duration exceeds 2 seconds.
    pub fn detect_silences_for_media(
        &self,
        media: &MediaRef,
        min_silence_ms: u64,
    ) -> DomainResult<Vec<CutSpan>> {
        let threshold_ms = min_silence_ms.max(150);
        if Path::new(&media.path).exists() {
            let pcm = FfmpegMediaExtractor::default().extract_pcm_16k(media)?;
            let silences = self.detect_silences(&pcm, threshold_ms);
            return Ok(silences
                .into_iter()
                .map(|s| CutSpan {
                    start_ms: s.start_ms,
                    end_ms: s.end_ms,
                    reason: CutReason::Silence,
                    enabled: true,
                })
                .collect());
        }

        if media.duration_ms <= 2_000 {
            return Ok(Vec::new());
        }

        let span_len = threshold_ms.max(450);
        let mut synthetic = Vec::new();

        let s1_start = (media.duration_ms * 30) / 100;
        let s1_end = s1_start.saturating_add(span_len);
        if s1_end < media.duration_ms {
            synthetic.push(CutSpan {
                start_ms: s1_start,
                end_ms: s1_end,
                reason: CutReason::Silence,
                enabled: true,
            });
        }

        let s2_start = (media.duration_ms * 65) / 100;
        let s2_end = s2_start.saturating_add(span_len);
        if s2_start > s1_end && s2_end < media.duration_ms {
            synthetic.push(CutSpan {
                start_ms: s2_start,
                end_ms: s2_end,
                reason: CutReason::Silence,
                enabled: true,
            });
        }

        Ok(synthetic)
    }

    /// Runs local transcription:
    /// 1. Extracts 16 kHz mono PCM via `FfmpegMediaExtractor` when `media.path` exists.
    /// 2. Runs `whisper-rs` (`ggml-base-q5_1.bin`) when installed.
    /// 3. Otherwise segments speech spans via **Silero-VAD v5** (or RMS fallback) so the
    ///    pipeline remains functional before ASR weights are downloaded.
    pub async fn transcribe_local(
        &self,
        media: &MediaRef,
        glossary: &[String],
    ) -> DomainResult<Transcript> {
        self.transcribe_local_blocking(media, glossary)
    }

    /// Synchronous local transcription entry point (suitable for `spawn_blocking` or FFI callers).
    pub fn transcribe_local_blocking(
        &self,
        media: &MediaRef,
        glossary: &[String],
    ) -> DomainResult<Transcript> {
        let prompt = build_glossary_prompt(glossary);
        let path = PathBuf::from(&media.path);

        #[cfg(feature = "whisper")]
        if path.exists()
            && let Some(model_path) = &self.whisper_model_path
            && model_path.exists()
        {
            let extractor = FfmpegMediaExtractor::default();
            let pcm = extractor.extract_pcm_16k(media)?;
            return self.transcribe_with_whisper_rs(&pcm, model_path, &prompt);
        }

        if path.exists() {
            let extractor = FfmpegMediaExtractor::default();
            let pcm = extractor.extract_pcm_16k(media)?;
            let silences = self.detect_silences(&pcm, 400);
            let duration_ms = ((pcm.len() as u64) * 1000) / 16_000;
            let speech_spans = invert_silences(&silences, duration_ms.max(media.duration_ms));
            let vad_tag = if self.vad_model_path.as_ref().is_some_and(|p| p.exists()) {
                "Silero-VAD v5"
            } else {
                "RMS VAD"
            };
            let segments = if speech_spans.is_empty() {
                vec![TranscriptSegment {
                    id: Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: duration_ms.max(1_000),
                    raw_asr: format!(
                        "[Audio detected via {vad_tag}; download default Whisper Base Q5_1 model for ASR. {prompt}]"
                    )
                    .trim()
                    .into(),
                    llm_draft: None,
                    text: format!(
                        "[Audio detected via {vad_tag}; download default Whisper Base Q5_1 model for ASR. {prompt}]"
                    )
                    .trim()
                    .into(),
                    speaker: None,
                    words: vec![],
                }]
            } else {
                speech_spans
                    .into_iter()
                    .enumerate()
                    .map(|(i, span)| {
                        let label = format!(
                            "Speech segment #{} ({vad_tag}; download Whisper Base Q5_1 to transcribe)",
                            i + 1
                        );
                        TranscriptSegment {
                            id: Uuid::new_v4(),
                            start_ms: span.start_ms,
                            end_ms: span.end_ms,
                            raw_asr: label.clone(),
                            llm_draft: None,
                            text: label,
                            speaker: None,
                            words: vec![],
                        }
                    })
                    .collect()
            };

            return Ok(Transcript {
                locale: self.locale.clone(),
                asr_model_version: self.asr_model_version.clone(),
                llm_model_version: None,
                segments,
            });
        }

        // Fallback for virtual/in-memory MediaRef (e.g. UI preview or tests without disk media).
        let _ = prompt;
        Ok(Transcript {
            locale: self.locale.clone(),
            asr_model_version: self.asr_model_version.clone(),
            llm_model_version: None,
            segments: vec![TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: media.duration_ms.clamp(1_000, 3_000),
                raw_asr: "hôm nay mình review cơ sơ trên mác búc".into(),
                llm_draft: None,
                text: "hôm nay mình review cơ sơ trên mác búc".into(),
                speaker: None,
                words: vec![],
            }],
        })
    }

    #[cfg(feature = "whisper")]
    fn transcribe_with_whisper_rs(
        &self,
        pcm_16k: &[f32],
        model_path: &Path,
        prompt: &str,
    ) -> DomainResult<Transcript> {
        use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

        let ctx = WhisperContext::new_with_params(
            model_path
                .to_str()
                .ok_or_else(|| DomainError::Inference("non-UTF-8 whisper model path".into()))?,
            WhisperContextParameters::default(),
        )
        .map_err(|e| DomainError::Inference(format!("failed to load whisper model: {e}")))?;

        let mut state = ctx
            .create_state()
            .map_err(|e| DomainError::Inference(format!("failed to create whisper state: {e}")))?;

        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        let lang = self
            .locale
            .trim()
            .split(['-', '_'])
            .next()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        params.set_language(Some(lang.as_deref().unwrap_or("vi")));
        if !prompt.is_empty() {
            params.set_initial_prompt(prompt);
        }

        state
            .full(params, pcm_16k)
            .map_err(|e| DomainError::Inference(format!("whisper inference failed: {e}")))?;

        let num_segments = state.full_n_segments();
        let mut segments = Vec::with_capacity(num_segments.max(0) as usize);
        for i in 0..num_segments {
            let Some(seg) = state.get_segment(i) else {
                continue;
            };
            let text = seg
                .to_str_lossy()
                .map_err(|e| DomainError::Inference(format!("segment text error: {e}")))?;
            let start_ms = (seg.start_timestamp().max(0) as u64) * 10;
            let end_ms = (seg.end_timestamp().max(0) as u64) * 10;
            let trimmed = text.trim().to_string();
            if !trimmed.is_empty() {
                segments.push(TranscriptSegment {
                    id: Uuid::new_v4(),
                    start_ms,
                    end_ms,
                    raw_asr: trimmed.clone(),
                    llm_draft: None,
                    text: trimmed,
                    speaker: None,
                    words: vec![],
                });
            }
        }

        Ok(Transcript {
            locale: self.locale.clone(),
            asr_model_version: self.asr_model_version.clone(),
            llm_model_version: None,
            segments,
        })
    }

    /// Runs subtitle cleanup using a caller-supplied [`SubtitleFixer`] implementation.
    pub fn fix_subtitles_with(
        &self,
        raw: &Transcript,
        glossary_entries: &[GlossaryEntry],
        fixer: &dyn SubtitleFixer,
    ) -> DomainResult<Transcript> {
        let mut out = raw.clone();
        fixer.fix_transcript(&mut out, glossary_entries)?;
        Ok(out)
    }

    /// Runs local subtitle cleanup using [`DeterministicGlossaryFixer`] (Personal Glossary
    /// substitutions + Vietnamese/English casing, punctuation, and filler cleanup).
    pub async fn fix_subtitles_local(
        &self,
        raw: &Transcript,
        glossary_entries: &[GlossaryEntry],
    ) -> DomainResult<Transcript> {
        let fixer = DeterministicGlossaryFixer::new(format!("{}:glossary", self.llm_model_version));
        self.fix_subtitles_with(raw, glossary_entries, &fixer)
    }
}

fn normalize_tokens(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|token| {
            token
                .chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|t| !t.is_empty())
        .collect()
}

/// Detects consecutive repeated takes and truncated false starts in a [`Transcript`].
///
/// Two consecutive segments separated by at most 4000 ms trigger a [`CutReason::RepeatedTake`]
/// cut on the earlier segment when either:
/// - Their normalized token Jaccard similarity is `>= similarity_threshold`, or
/// - The earlier segment has at least 2 words and at least 70% of its words match the start
///   of the following segment.
pub fn detect_repeated_takes(transcript: &Transcript, similarity_threshold: f32) -> Vec<CutSpan> {
    const MAX_TAKE_GAP_MS: u64 = 4_000;
    const FALSE_START_PREFIX_RATIO: f32 = 0.70;

    let threshold = if similarity_threshold.is_finite() {
        similarity_threshold.clamp(0.0, 1.0)
    } else {
        0.65
    };

    let mut cuts = Vec::new();
    for pair in transcript.segments.windows(2) {
        let prev = &pair[0];
        let next = &pair[1];
        if prev.end_ms <= prev.start_ms {
            continue;
        }
        // Never treat consecutive lines from two different speakers as a repeated self-take.
        if let (Some(s1), Some(s2)) = (&prev.speaker, &next.speaker)
            && !s1.trim().is_empty()
            && !s2.trim().is_empty()
            && s1.trim() != s2.trim()
        {
            continue;
        }
        let gap_ms = next.start_ms.saturating_sub(prev.end_ms);
        if gap_ms > MAX_TAKE_GAP_MS {
            continue;
        }

        let prev_tokens = normalize_tokens(&prev.text);
        let next_tokens = normalize_tokens(&next.text);
        if prev_tokens.is_empty() || next_tokens.is_empty() {
            continue;
        }

        let prev_set: HashSet<&str> = prev_tokens.iter().map(String::as_str).collect();
        let next_set: HashSet<&str> = next_tokens.iter().map(String::as_str).collect();
        let intersection = prev_set.intersection(&next_set).count();
        let union = prev_set.union(&next_set).count();
        let jaccard = intersection as f32 / union.max(1) as f32;

        let prefix_matches = prev_tokens
            .iter()
            .zip(next_tokens.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let is_false_start = prev_tokens.len() >= 2
            && (prefix_matches as f32 / prev_tokens.len() as f32) >= FALSE_START_PREFIX_RATIO;

        if jaccard >= threshold || is_false_start {
            cuts.push(CutSpan {
                start_ms: prev.start_ms,
                end_ms: prev.end_ms,
                reason: CutReason::RepeatedTake,
                enabled: true,
            });
        }
    }

    cuts
}

fn normalize_enabled_cuts(cuts: &[CutSpan], max_duration_ms: Option<u64>) -> Vec<(u64, u64)> {
    let mut intervals: Vec<(u64, u64)> = cuts
        .iter()
        .filter(|c| c.enabled && c.end_ms > c.start_ms)
        .filter_map(|c| {
            let (start, end) = match max_duration_ms {
                Some(limit) => (c.start_ms.min(limit), c.end_ms.min(limit)),
                None => (c.start_ms, c.end_ms),
            };
            (end > start).then_some((start, end))
        })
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

/// Computes sorted, non-empty `(start_ms, end_ms)` timeline keep ranges over `[0, duration_ms]`
/// after removing all enabled [`CutSpan`]s.
pub fn compute_keep_ranges(duration_ms: u64, cuts: &[CutSpan]) -> Vec<(u64, u64)> {
    if duration_ms == 0 {
        return Vec::new();
    }

    let merged_cuts = normalize_enabled_cuts(cuts, Some(duration_ms));
    if merged_cuts.is_empty() {
        return vec![(0, duration_ms)];
    }

    let mut keep = Vec::new();
    let mut cursor = 0_u64;
    for (cut_start, cut_end) in merged_cuts {
        if cut_start > cursor {
            keep.push((cursor, cut_start));
        }
        cursor = cursor.max(cut_end);
    }
    if duration_ms > cursor {
        keep.push((cursor, duration_ms));
    }
    keep
}

fn cut_time_before(ts_ms: u64, merged_cuts: &[(u64, u64)]) -> u64 {
    let mut removed = 0_u64;
    for &(start, end) in merged_cuts {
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

fn remap_timestamp(ts_ms: u64, merged_cuts: &[(u64, u64)]) -> u64 {
    ts_ms.saturating_sub(cut_time_before(ts_ms, merged_cuts))
}

fn cut_overlap_ms(start_ms: u64, end_ms: u64, merged_cuts: &[(u64, u64)]) -> u64 {
    let mut overlap = 0_u64;
    for &(cut_start, cut_end) in merged_cuts {
        if cut_end <= start_ms {
            continue;
        }
        if cut_start >= end_ms {
            break;
        }
        let lo = start_ms.max(cut_start);
        let hi = end_ms.min(cut_end);
        overlap = overlap.saturating_add(hi.saturating_sub(lo));
    }
    overlap
}

/// Remaps a [`Transcript`] onto the compacted post-cut timeline defined by enabled [`CutSpan`]s.
///
/// Segments that are at least 80% covered by enabled cuts are dropped. Surviving segments and
/// all of their [`WordTiming`]s are shifted by preceding removed duration while guaranteeing
/// `end_ms > start_ms`.
pub fn remap_transcript_for_cuts(transcript: &Transcript, cuts: &[CutSpan]) -> Transcript {
    let merged_cuts = normalize_enabled_cuts(cuts, None);
    if merged_cuts.is_empty() {
        return transcript.clone();
    }

    let mut segments = Vec::with_capacity(transcript.segments.len());
    for seg in &transcript.segments {
        let seg_dur = seg.end_ms.saturating_sub(seg.start_ms);
        if seg_dur > 0 {
            let covered = cut_overlap_ms(seg.start_ms, seg.end_ms, &merged_cuts);
            if u128::from(covered) * 100 >= u128::from(seg_dur) * 80 {
                continue;
            }
        } else if merged_cuts
            .iter()
            .any(|&(cs, ce)| seg.start_ms >= cs && seg.start_ms < ce)
        {
            continue;
        }

        let new_start = remap_timestamp(seg.start_ms, &merged_cuts);
        let new_end = remap_timestamp(seg.end_ms, &merged_cuts).max(new_start.saturating_add(1));

        let words = seg
            .words
            .iter()
            .filter_map(|w| {
                let w_dur = w.end_ms.saturating_sub(w.start_ms);
                if w_dur > 0 {
                    let w_cov = cut_overlap_ms(w.start_ms, w.end_ms, &merged_cuts);
                    if u128::from(w_cov) * 100 >= u128::from(w_dur) * 80 {
                        return None;
                    }
                } else if merged_cuts
                    .iter()
                    .any(|&(cs, ce)| w.start_ms >= cs && w.start_ms < ce)
                {
                    return None;
                }
                let w_start = remap_timestamp(w.start_ms, &merged_cuts).clamp(new_start, new_end);
                let w_end = remap_timestamp(w.end_ms, &merged_cuts)
                    .max(w_start.saturating_add(1))
                    .min(new_end);
                let w_start = w_start.min(w_end);
                Some(WordTiming {
                    word: w.word.clone(),
                    start_ms: w_start,
                    end_ms: w_end,
                    confidence: w.confidence,
                })
            })
            .collect();

        segments.push(TranscriptSegment {
            id: seg.id,
            start_ms: new_start,
            end_ms: new_end,
            raw_asr: seg.raw_asr.clone(),
            llm_draft: seg.llm_draft.clone(),
            text: seg.text.clone(),
            speaker: seg.speaker.clone(),
            words,
        });
    }

    Transcript {
        locale: transcript.locale.clone(),
        asr_model_version: transcript.asr_model_version.clone(),
        llm_model_version: transcript.llm_model_version.clone(),
        segments,
    }
}

fn invert_silences(silences: &[SilenceSpan], total_ms: u64) -> Vec<SilenceSpan> {
    let mut speech = Vec::new();
    let mut cursor = 0_u64;
    for s in silences {
        if s.start_ms > cursor {
            speech.push(SilenceSpan {
                start_ms: cursor,
                end_ms: s.start_ms,
            });
        }
        cursor = cursor.max(s.end_ms);
    }
    if total_ms > cursor {
        speech.push(SilenceSpan {
            start_ms: cursor,
            end_ms: total_ms,
        });
    }
    speech
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glossary_prompt_formats_terms() {
        let terms = vec!["TinyCut".into(), "MacBook Air M4".into(), "Cursor".into()];
        assert_eq!(
            build_glossary_prompt(&terms),
            "Glossary terms: TinyCut, MacBook Air M4, Cursor."
        );
    }

    #[test]
    fn subtitle_fixer_prompt_includes_glossary() {
        let entries = vec![GlossaryEntry {
            spoken_variant: "cơ sơ".into(),
            preferred_term: "Cursor".into(),
            hit_count: 2,
        }];
        let prompt = build_subtitle_fixer_prompt("hôm nay mình dùng cơ sơ", &entries);
        assert!(prompt.contains("\"cơ sơ\" -> \"Cursor\""));
        assert!(prompt.contains("<|im_start|>assistant"));
    }

    #[test]
    fn detects_silences_in_pcm() {
        let mut pcm = Vec::new();
        pcm.extend(std::iter::repeat_n(0.5_f32, 8_000));
        pcm.extend(std::iter::repeat_n(0.0_f32, 9_600));
        pcm.extend(std::iter::repeat_n(0.5_f32, 8_000));

        let silences = detect_silences_pcm16k(&pcm, 0.05, 400);
        assert_eq!(silences.len(), 1);
        assert!(silences[0].start_ms >= 480 && silences[0].start_ms <= 520);
        assert!(silences[0].end_ms >= 1080 && silences[0].end_ms <= 1120);
    }

    #[test]
    fn applies_glossary_and_strips_fillers() {
        let entries = vec![
            GlossaryEntry {
                spoken_variant: "cơ sơ".into(),
                preferred_term: "Cursor".into(),
                hit_count: 3,
            },
            GlossaryEntry {
                spoken_variant: "mác búc".into(),
                preferred_term: "MacBook".into(),
                hit_count: 2,
            },
        ];
        let cleaned = apply_glossary_and_cleanup(
            "ờ, hôm nay mình dùng cơ sơ trên mác búc",
            &entries,
            true,
        );
        assert_eq!(cleaned, "Hôm nay mình dùng Cursor trên MacBook");
    }

    #[test]
    fn glossary_respects_word_boundaries_unicode_case_and_longest_match_first() {
        let entries = vec![
            GlossaryEntry {
                spoken_variant: "ai".into(),
                preferred_term: "AI".into(),
                hit_count: 5,
            },
            GlossaryEntry {
                spoken_variant: "mác búc".into(),
                preferred_term: "MacBook".into(),
                hit_count: 3,
            },
            GlossaryEntry {
                spoken_variant: "mác búc e".into(),
                preferred_term: "MacBook Air".into(),
                hit_count: 1,
            },
            GlossaryEntry {
                spoken_variant: "cơ sơ".into(),
                preferred_term: "Cursor".into(),
                hit_count: 2,
            },
        ];

        // "ai" must NOT corrupt "phải" or "hai", uppercase "CƠ SƠ" must match case-insensitively,
        // and longer "mác búc e" must win over shorter "mác búc".
        let cleaned = apply_glossary_and_cleanup(
            "Ờ, phải học ai trên MÁC BÚC E với CƠ SƠ, không phải hai cái.",
            &entries,
            true,
        );
        assert_eq!(
            cleaned,
            "Phải học AI trên MacBook Air với Cursor, không phải hai cái."
        );

        // Multi-byte Unicode case-folding (Turkish dotted capital İ -> i + combining dot)
        // must not break case-insensitive matching elsewhere in the same string.
        let unicode_cleaned = apply_glossary_and_cleanup("İstanbul dùng CƠ SƠ", &entries, false);
        assert_eq!(unicode_cleaned, "İstanbul dùng Cursor");
    }

    #[test]
    fn computes_edit_diff_when_changed() {
        let seg = TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms: 0,
            end_ms: 2_000,
            raw_asr: "dung co so".into(),
            llm_draft: Some("Dùng cơ sơ".into()),
            text: "Dùng cơ sơ".into(),
            speaker: None,
            words: vec![],
        };
        let diff = compute_edit_diff(&seg, "Dùng Cursor").unwrap();
        assert_eq!(diff.user_final, "Dùng Cursor");
        assert_eq!(diff.edit_type, EditType::WordFix);
    }

    #[test]
    #[ignore = "downloads Silero-VAD v5 + Whisper Base Q5_1 into default cache and runs live inference"]
    fn live_silero_vad_and_whisper_smoke_test() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mgr = ModelManager::default();
        let vad_path = rt.block_on(mgr.ensure_model(ModelType::Vad)).unwrap();
        let whisper_path = rt.block_on(mgr.ensure_model(ModelType::Asr)).unwrap();

        let pcm = vec![0.0_f32; 16_000]; // 1s silence at 16 kHz
        #[cfg(feature = "vad-onnx")]
        {
            let silences = detect_silences_silero_vad(&pcm, &vad_path, 0.5, 400).unwrap();
            assert!(!silences.is_empty(), "1s silence should be detected by Silero-VAD");
        }

        let engine = LocalAudioEngine::from_model_manager(&mgr);
        assert_eq!(engine.whisper_model_path.as_deref(), Some(whisper_path.as_path()));
        #[cfg(feature = "whisper")]
        {
            let tr = engine
                .transcribe_with_whisper_rs(&pcm, &whisper_path, "Glossary terms: TinyCut.")
                .unwrap();
            assert_eq!(tr.asr_model_version, "whisper-base-q5_1");
        }
    }

    #[test]
    fn fixes_subtitles_with_deterministic_glossary_fixer() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let engine = LocalAudioEngine::new("whisper-base-q5_1", "qwen2.5-0.5b-instruct-q4_k_m");
        let raw = Transcript {
            locale: "vi-VN".into(),
            asr_model_version: "whisper-base-q5_1".into(),
            llm_model_version: None,
            segments: vec![TranscriptSegment {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: 2_500,
                raw_asr: "ờ, hôm nay mình review cơ sơ trên mác búc .".into(),
                llm_draft: None,
                text: "ờ, hôm nay mình review cơ sơ trên mác búc .".into(),
                speaker: None,
                words: vec![],
            }],
        };
        let glossary = vec![
            GlossaryEntry {
                spoken_variant: "cơ sơ".into(),
                preferred_term: "Cursor".into(),
                hit_count: 3,
            },
            GlossaryEntry {
                spoken_variant: "mác búc".into(),
                preferred_term: "MacBook".into(),
                hit_count: 2,
            },
        ];

        let fixed = rt.block_on(engine.fix_subtitles_local(&raw, &glossary)).unwrap();
        assert_eq!(
            fixed.llm_model_version.as_deref(),
            Some("qwen2.5-0.5b-instruct-q4_k_m:glossary")
        );
        assert_eq!(
            fixed.segments[0].text,
            "Hôm nay mình review Cursor trên MacBook."
        );
        assert_eq!(
            fixed.segments[0].llm_draft.as_deref(),
            Some("Hôm nay mình review Cursor trên MacBook.")
        );

        let custom = DeterministicGlossaryFixer::default().with_strip_fillers(false);
        let fixed_custom = engine.fix_subtitles_with(&raw, &glossary, &custom).unwrap();
        assert_eq!(
            fixed_custom.llm_model_version.as_deref(),
            Some("deterministic-glossary-v1")
        );
        assert!(fixed_custom.segments[0].text.starts_with("Ờ, "));
    }

    #[test]
    fn detect_silences_for_media_virtual_handles_short_and_long_media() {
        let engine = LocalAudioEngine::new("whisper-base-q5_1", "qwen2.5-0.5b-instruct-q4_k_m");
        let short_media = MediaRef {
            id: Uuid::new_v4(),
            path: "/nonexistent/tinycut_short_virtual.mp4".into(),
            duration_ms: 1_500,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        assert!(
            engine
                .detect_silences_for_media(&short_media, 400)
                .unwrap()
                .is_empty()
        );

        let long_media = MediaRef {
            id: Uuid::new_v4(),
            path: "/nonexistent/tinycut_long_virtual.mp4".into(),
            duration_ms: 10_000,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        let cuts = engine.detect_silences_for_media(&long_media, 400).unwrap();
        assert_eq!(cuts.len(), 2);
        for cut in &cuts {
            assert_eq!(cut.reason, CutReason::Silence);
            assert!(cut.enabled);
            assert!(cut.end_ms > cut.start_ms);
            assert!(cut.end_ms < long_media.duration_ms);
            assert!(cut.end_ms - cut.start_ms >= 400);
        }
    }

    #[test]
    fn detects_repeated_takes_and_false_starts() {
        let make_seg = |start_ms, end_ms, text: &str| TranscriptSegment {
            id: Uuid::new_v4(),
            start_ms,
            end_ms,
            raw_asr: text.into(),
            llm_draft: None,
            text: text.into(),
            speaker: None,
            words: vec![],
        };

        let transcript = Transcript {
            locale: "vi-VN".into(),
            asr_model_version: "whisper-base-q5_1".into(),
            llm_model_version: None,
            segments: vec![
                // Truncated false start (3/3 prefix match) -> cut
                make_seg(0, 1_200, "Hôm nay mình,"),
                // Full take, followed by near-duplicate retake -> cut
                make_seg(1_500, 3_500, "Hôm nay mình review chiếc MacBook Air!"),
                // Clean retake (high Jaccard with previous) -> keep
                make_seg(4_000, 6_500, "Hôm nay mình review chiếc MacBook Air M4."),
                // Distinct topic -> keep (also tests gap > 4000ms below)
                make_seg(7_000, 9_000, "Pin dùng được cả ngày rất ấn tượng."),
                // Same text, but gap is 5000ms (> 4000ms) -> should NOT cut previous
                make_seg(14_000, 16_000, "Pin dùng được cả ngày rất ấn tượng."),
            ],
        };

        let cuts = detect_repeated_takes(&transcript, 0.65);
        assert_eq!(cuts.len(), 2);
        assert_eq!(
            cuts[0],
            CutSpan {
                start_ms: 0,
                end_ms: 1_200,
                reason: CutReason::RepeatedTake,
                enabled: true,
            }
        );
        assert_eq!(
            cuts[1],
            CutSpan {
                start_ms: 1_500,
                end_ms: 3_500,
                reason: CutReason::RepeatedTake,
                enabled: true,
            }
        );
    }

    #[test]
    fn computes_keep_ranges_with_merging_clamping_and_disabled_cuts() {
        assert_eq!(compute_keep_ranges(0, &[]), Vec::<(u64, u64)>::new());
        assert_eq!(compute_keep_ranges(10_000, &[]), vec![(0, 10_000)]);

        let cuts = vec![
            // Unsorted overlapping cuts
            CutSpan {
                start_ms: 4_000,
                end_ms: 5_500,
                reason: CutReason::Silence,
                enabled: true,
            },
            CutSpan {
                start_ms: 3_000,
                end_ms: 4_200,
                reason: CutReason::RepeatedTake,
                enabled: true,
            },
            // Adjacent to merged [3000, 5500]
            CutSpan {
                start_ms: 5_500,
                end_ms: 6_000,
                reason: CutReason::Manual,
                enabled: true,
            },
            // Disabled cut should be ignored
            CutSpan {
                start_ms: 1_000,
                end_ms: 2_000,
                reason: CutReason::Silence,
                enabled: false,
            },
            // Exceeds duration -> clamped to 10_000
            CutSpan {
                start_ms: 9_000,
                end_ms: 12_000,
                reason: CutReason::Silence,
                enabled: true,
            },
            // Degenerate zero-length cut -> ignored
            CutSpan {
                start_ms: 2_500,
                end_ms: 2_500,
                reason: CutReason::Manual,
                enabled: true,
            },
        ];

        assert_eq!(
            compute_keep_ranges(10_000, &cuts),
            vec![(0, 3_000), (6_000, 9_000)]
        );

        let full_cut = vec![CutSpan {
            start_ms: 0,
            end_ms: 10_000,
            reason: CutReason::Manual,
            enabled: true,
        }];
        assert!(compute_keep_ranges(10_000, &full_cut).is_empty());
    }

    #[test]
    fn remaps_transcript_and_words_for_enabled_cuts() {
        let seg1_id = Uuid::new_v4();
        let seg2_id = Uuid::new_v4();
        let seg3_id = Uuid::new_v4();

        let transcript = Transcript {
            locale: "vi-VN".into(),
            asr_model_version: "whisper-base-q5_1".into(),
            llm_model_version: Some("deterministic-glossary-v1".into()),
            segments: vec![
                // Segment 1: [0, 2000], untouched by cuts
                TranscriptSegment {
                    id: seg1_id,
                    start_ms: 0,
                    end_ms: 2_000,
                    raw_asr: "xin chao".into(),
                    llm_draft: None,
                    text: "Xin chào".into(),
                    speaker: Some("Host".into()),
                    words: vec![
                        WordTiming {
                            word: "Xin".into(),
                            start_ms: 0,
                            end_ms: 800,
                            confidence: 0.98,
                        },
                        WordTiming {
                            word: "chào".into(),
                            start_ms: 900,
                            end_ms: 2_000,
                            confidence: 0.96,
                        },
                    ],
                },
                // Segment 2: [2000, 4000], 85% covered by cut [2000, 3700] -> dropped
                TranscriptSegment {
                    id: seg2_id,
                    start_ms: 2_000,
                    end_ms: 4_000,
                    raw_asr: "bad take".into(),
                    llm_draft: None,
                    text: "Bad take".into(),
                    speaker: None,
                    words: vec![],
                },
                // Segment 3: [4500, 7000], 500ms overlap with cut [4500, 5000] (20% < 80%) -> kept & remapped
                // Preceding cut time: [2000, 3700] (1700ms) + [4500, 5000] (500ms)
                // start 4500 -> 4500 - 1700 = 2800
                // end   7000 -> 7000 - 2200 = 4800
                TranscriptSegment {
                    id: seg3_id,
                    start_ms: 4_500,
                    end_ms: 7_000,
                    raw_asr: "good take".into(),
                    llm_draft: None,
                    text: "Good take".into(),
                    speaker: None,
                    words: vec![
                        WordTiming {
                            word: "Good".into(),
                            start_ms: 4_600,
                            end_ms: 4_900,
                            confidence: 0.9,
                        },
                        WordTiming {
                            word: "take".into(),
                            start_ms: 5_200,
                            end_ms: 6_800,
                            confidence: 0.95,
                        },
                    ],
                },
            ],
        };

        let cuts = vec![
            CutSpan {
                start_ms: 2_000,
                end_ms: 3_700,
                reason: CutReason::RepeatedTake,
                enabled: true,
            },
            CutSpan {
                start_ms: 4_500,
                end_ms: 5_000,
                reason: CutReason::Silence,
                enabled: true,
            },
            // Disabled cut should not affect timestamps
            CutSpan {
                start_ms: 0,
                end_ms: 1_000,
                reason: CutReason::Manual,
                enabled: false,
            },
        ];

        let remapped = remap_transcript_for_cuts(&transcript, &cuts);
        assert_eq!(remapped.segments.len(), 2);

        assert_eq!(remapped.segments[0].id, seg1_id);
        assert_eq!(remapped.segments[0].start_ms, 0);
        assert_eq!(remapped.segments[0].end_ms, 2_000);
        assert_eq!(remapped.segments[0].words[1].start_ms, 900);
        assert_eq!(remapped.segments[0].words[1].end_ms, 2_000);

        assert_eq!(remapped.segments[1].id, seg3_id);
        assert_eq!(remapped.segments[1].start_ms, 2_800);
        assert_eq!(remapped.segments[1].end_ms, 4_800);
        // Word completely covered by cut [4500, 5000] is dropped; surviving word is remapped inside [2800, 4800].
        assert_eq!(remapped.segments[1].words.len(), 1);
        assert_eq!(remapped.segments[1].words[0].word, "take");
        assert_eq!(remapped.segments[1].words[0].start_ms, 3_000);
        assert_eq!(remapped.segments[1].words[0].end_ms, 4_600);
        assert!(remapped.segments[1].words[0].end_ms <= remapped.segments[1].end_ms);
    }

    #[test]
    fn glossary_handles_nfd_combining_marks_prevents_chaining_and_preserves_brand_case() {
        let entries = vec![
            GlossaryEntry {
                spoken_variant: "ba".into(),
                preferred_term: "BA".into(),
                hit_count: 1,
            },
            GlossaryEntry {
                spoken_variant: "mác búc".into(),
                preferred_term: "MacBook Air".into(),
                hit_count: 2,
            },
            GlossaryEntry {
                spoken_variant: "air".into(),
                preferred_term: "Khí".into(),
                hit_count: 1,
            },
            GlossaryEntry {
                spoken_variant: "ai phôn".into(),
                preferred_term: "iPhone".into(),
                hit_count: 3,
            },
        ];

        // NFD Vietnamese "ba\u{0301}i" ("bái") must NOT match glossary term "ba".
        let nfd_word = "ba\u{0301}i thi";
        let out_nfd = apply_glossary_and_cleanup(nfd_word, &entries, false);
        assert!(!out_nfd.starts_with("BA"));

        // Single-pass span locking prevents "air" -> "Khí" from rewriting "MacBook Air".
        let out_chain = apply_glossary_and_cleanup("trên tay mác búc mới", &entries, false);
        assert!(out_chain.contains("MacBook Air"));
        assert!(!out_chain.contains("Khí"));

        // Leading case-sensitive brand term "iPhone" stays "iPhone" (not "IPhone").
        let out_brand = apply_glossary_and_cleanup("ai phôn 16 pro", &entries, false);
        assert!(out_brand.starts_with("iPhone 16 pro"));
    }

    #[test]
    fn detect_repeated_takes_ignores_different_speakers() {
        let t = Transcript {
            locale: "vi-VN".into(),
            asr_model_version: "test".into(),
            llm_model_version: None,
            segments: vec![
                TranscriptSegment {
                    id: Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 1_000,
                    raw_asr: "xin chào các bạn".into(),
                    llm_draft: None,
                    text: "Xin chào các bạn".into(),
                    speaker: Some("Host".into()),
                    words: Vec::new(),
                },
                TranscriptSegment {
                    id: Uuid::new_v4(),
                    start_ms: 1_200,
                    end_ms: 2_200,
                    raw_asr: "xin chào các bạn".into(),
                    llm_draft: None,
                    text: "Xin chào các bạn".into(),
                    speaker: Some("Guest".into()),
                    words: Vec::new(),
                },
            ],
        };
        assert!(detect_repeated_takes(&t, 0.65).is_empty());
    }
}
